use super::RunHandle;
use super::WorkflowManager;
use super::apply_terminal;
use super::driver;
use super::node_update;
use crate::workflow::engine::DriverOutcome;
use crate::workflow::engine::DriverRequest;
use crate::workflow::engine::SessionEvent;
use crate::workflow::engine::Terminal;
use crate::workflow::engine::TerminalStatus;
use moc_protocol::WorkflowEvent;
use moc_protocol::WorkflowPhaseState;
use moc_protocol::WorkflowRoleState;
use moc_protocol::WorkflowRunStatus;
use moc_protocol::WorkflowStopReason;
use serde_json::Value;
use serde_json::json;
use std::io::Write;
use std::sync::Arc;

fn role_id_for(actor_site_id: &str, actor_ordinal: u32) -> String {
    if actor_ordinal == 0 {
        actor_site_id.to_string()
    } else {
        format!("{actor_site_id}#{actor_ordinal}")
    }
}

/// 从 plan.sites 查找调用点所属 phase 名。
fn site_phase_name(plan: &Value, site_id: &str) -> Option<String> {
    plan.get("sites")?
        .as_array()?
        .iter()
        .find(|s| s.get("site_id").and_then(|v| v.as_str()) == Some(site_id))
        .and_then(|s| s.get("phase").and_then(|v| v.as_str()))
        .map(str::to_string)
}

/// 从 plan.roles 查询某 actor 站点是否属于 fan-out 角色。
fn plan_role_fan_out(plan: &Value, site_id: &str) -> bool {
    plan.get("roles")
        .and_then(|r| r.as_array())
        .and_then(|roles| {
            roles
                .iter()
                .find(|r| r.get("role_id").and_then(|v| v.as_str()) == Some(site_id))
        })
        .and_then(|r| r.get("fan_out").and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 把单次 ask 的用量差分累加进 run 级汇总 usage（含 input/output/cached/reasoning/cost_usd）。
fn accumulate_usage(total: &mut Value, delta: &Value) {
    if !total.is_object() {
        *total = json!({});
    }
    for key in [
        "spent_tokens",
        "input_tokens",
        "output_tokens",
        "cached_input_tokens",
        "reasoning_tokens",
    ] {
        let add = delta.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        if add > 0 || total.get(key).is_some() {
            let prev = total.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
            total[key] = json!(prev + add);
        }
    }
    if let Some(cost) = delta.get("cost_usd").and_then(|v| v.as_f64()) {
        let prev = total
            .get("cost_usd")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        total["cost_usd"] = json!(prev + cost);
    }
}

impl WorkflowManager {
    /// 将 workflow 事件放入此 run 的 FIFO 派发队列。
    pub(super) fn emit(&self, handle: &Arc<RunHandle>, event: WorkflowEvent) {
        if let Some(sender) = handle.workflow_events.lock().as_ref() {
            let _ = sender.send(event);
        }
    }

    /// 运行任务收尾后关闭队列；drain 会先发送完已入队事件再退出。
    pub(super) fn close_event_dispatch(&self, handle: &Arc<RunHandle>) {
        handle.workflow_events.lock().take();
    }

    /// ask 派发：对应 role 的在飞计数 + 最新解析模型写入 view 并广播 NodeUpdated。
    pub(super) fn record_dispatch(&self, handle: &Arc<RunHandle>, request: &DriverRequest) {
        let DriverRequest::Ask {
            actor_site_id,
            actor_ordinal,
            persona,
            ..
        } = request
        else {
            return;
        };
        let model = {
            let meta = handle.meta.lock();
            driver::resolve_actor_model(&meta, actor_site_id, *actor_ordinal, persona)
        };
        let target_id = role_id_for(actor_site_id, *actor_ordinal);
        let update = {
            let mut view = handle.view.lock();
            if let Some(role) = view.roles.iter_mut().find(|r| r.role_id == target_id) {
                role.asks_in_flight += 1;
                role.status = "running".into();
                role.model = Some(model);
            }
            node_update(&view)
        };
        if let Some(event) = update {
            self.emit(handle, event);
        }
    }

    /// ask/world/artifact 请求结算：role/phase 计数与完整 token/费用记账，发 NodeUpdated + Usage；
    /// artifact 发布成功补发 Artifact 事件（与 preset 声明同形）。
    pub(super) fn record_settle(
        &self,
        handle: &Arc<RunHandle>,
        request: &DriverRequest,
        outcome: &DriverOutcome,
    ) {
        if let DriverRequest::PublishArtifact { .. } = request
            && let DriverOutcome::Completed(v) = outcome
        {
            let (id, version) = (
                v.get("id").and_then(|x| x.as_str()),
                v.get("version").and_then(|x| x.as_u64()),
            );
            let entry = handle
                .meta
                .lock()
                .artifacts
                .iter()
                .rev()
                .find(|a| {
                    a.get("artifact_id").and_then(|x| x.as_str()) == id
                        && a.get("version").and_then(|x| x.as_u64()) == version
                })
                .cloned();
            if let Some(artifact) = entry {
                self.emit(handle, WorkflowEvent::Artifact { artifact });
            }
            return;
        }
        if let DriverRequest::WorldRun { site_id, .. } = request {
            let phase_name = site_phase_name(&handle.meta.lock().plan, site_id);
            let update = {
                let mut view = handle.view.lock();
                if let Some(name) = phase_name
                    && let Some(phase) = view.phases.iter_mut().find(|p| p.id == name)
                {
                    phase.world_done += 1;
                }
                node_update(&view)
            };
            if let Some(event) = update {
                self.emit(handle, event);
            }
            return;
        }
        let DriverRequest::Ask {
            site_id,
            actor_site_id,
            actor_ordinal,
            ..
        } = request
        else {
            return;
        };
        if matches!(outcome, DriverOutcome::Suspended { .. }) {
            let target_id = role_id_for(actor_site_id, *actor_ordinal);
            let update = {
                let mut view = handle.view.lock();
                if let Some(role) = view.roles.iter_mut().find(|r| r.role_id == target_id) {
                    role.asks_in_flight = role.asks_in_flight.saturating_sub(1);
                    if role.asks_in_flight == 0 {
                        role.status = "cancelled".into();
                    }
                }
                node_update(&view)
            };
            if let Some(event) = update {
                self.emit(handle, event);
            }
            return;
        }
        let (failed, usage_delta) = match outcome {
            DriverOutcome::Completed(v) => (false, v.get("usage").cloned()),
            DriverOutcome::Failed { .. } | DriverOutcome::Suspended { .. } => (true, None),
        };
        let tokens = usage_delta
            .as_ref()
            .and_then(|u| u.get("spent_tokens"))
            .and_then(|t| t.as_u64())
            .unwrap_or(0);
        let phase_name = site_phase_name(&handle.meta.lock().plan, site_id);
        let target_id = role_id_for(actor_site_id, *actor_ordinal);
        let (updates, usage) = {
            let mut view = handle.view.lock();
            if let Some(role) = view.roles.iter_mut().find(|r| r.role_id == target_id) {
                role.asks_in_flight = role.asks_in_flight.saturating_sub(1);
                role.asks_done += 1;
                role.spent_tokens += tokens;
                role.status = if failed {
                    "failed".into()
                } else if role.asks_in_flight > 0 {
                    "running".into()
                } else {
                    "done".into()
                };
            }
            if let Some(name) = phase_name
                && let Some(phase) = view.phases.iter_mut().find(|p| p.id == name)
            {
                phase.asks_done += 1;
            }
            if let Some(delta) = &usage_delta {
                accumulate_usage(&mut view.usage, delta);
            }
            (
                (view.phases.clone(), view.roles.clone()),
                view.usage.clone(),
            )
        };
        self.emit(
            handle,
            WorkflowEvent::NodeUpdated {
                phases: updates.0,
                roles: updates.1,
            },
        );
        self.emit(handle, WorkflowEvent::Usage { usage });
    }

    /// Session 事件 → SessionUpdate::Workflow + run view 更新。
    pub(super) fn on_session_event(&self, handle: &Arc<RunHandle>, event: SessionEvent) {
        match event {
            SessionEvent::ActorCreated {
                site_id,
                ordinal,
                name,
            } => {
                let (fan_out, initial_model) = {
                    let meta = handle.meta.lock();
                    let fan = ordinal > 0 || plan_role_fan_out(&meta.plan, &site_id);
                    let model = driver::resolve_actor_model(&meta, &site_id, ordinal, &Value::Null);
                    (
                        fan,
                        (!model.is_empty() && model != "default").then_some(model),
                    )
                };
                let role_id = role_id_for(&site_id, ordinal);
                let update = {
                    let mut view = handle.view.lock();
                    if !view.roles.iter().any(|r| r.role_id == role_id) {
                        view.roles.push(WorkflowRoleState {
                            role_id,
                            name,
                            status: "pending".into(),
                            model: initial_model,
                            asks_done: 0,
                            asks_in_flight: 0,
                            spent_tokens: 0,
                            fan_out,
                        });
                    }
                    node_update(&view)
                };
                if let Some(ev) = update {
                    self.emit(handle, ev);
                }
            }
            SessionEvent::Phase { name } => {
                let update = {
                    let mut view = handle.view.lock();
                    // 切入新 phase 时把先前仍在 running 的其他 phase 推进为 done。
                    for p in &mut view.phases {
                        if p.id != name && p.status == "running" {
                            p.status = "done".into();
                        }
                    }
                    if let Some(existing) = view.phases.iter_mut().find(|p| p.id == name) {
                        existing.status = "running".into();
                    } else {
                        // id 与编译器 PhaseNode.id（即 phase 名）保持一致，图节点可直接按 id 匹配。
                        view.phases.push(WorkflowPhaseState {
                            id: name.clone(),
                            name: name.clone(),
                            status: "running".into(),
                            entered_at_ms: Some(crate::session::store::now_ms()),
                            asks_done: 0,
                            world_done: 0,
                        });
                    }
                    node_update(&view)
                };
                self.emit(handle, WorkflowEvent::PhaseEntered { phase: name });
                if let Some(ev) = update {
                    self.emit(handle, ev);
                }
            }
            SessionEvent::Log { level, message } => {
                self.emit(handle, WorkflowEvent::Log { level, message });
            }
            SessionEvent::Report { item, artifact_id } => {
                // Resume 确定性重放期间跳过前一次运行已落盘的 report（facade：不重复显示）。
                {
                    let mut view = handle.view.lock();
                    if view.report_cursor < view.prior_reports_count {
                        view.report_cursor += 1;
                        return;
                    }
                }
                // 存 {item, artifact_id}：table/metrics/board/chart 的数据源靠
                // artifact_id 把 report 项路由到声明的 artifact。
                handle
                    .meta
                    .lock()
                    .reports
                    .push(if let Some(artifact_id) = &artifact_id {
                        json!({"item": item, "artifact_id": artifact_id})
                    } else {
                        json!({"item": item})
                    });
                self.emit(handle, WorkflowEvent::Report { item, artifact_id });
            }
            SessionEvent::DeclareArtifact {
                member,
                spec,
                artifact_id,
            } => {
                let entry = json!({
                    "member": member,
                    "artifact_id": artifact_id,
                    "spec": spec,
                });
                let inserted = {
                    let mut meta = handle.meta.lock();
                    let exists = meta.artifacts.iter().any(|a| {
                        a.get("artifact_id") == entry.get("artifact_id")
                            && a.get("member") == entry.get("member")
                            && a.get("version").is_none()
                    });
                    if !exists {
                        meta.artifacts.push(entry.clone());
                        true
                    } else {
                        false
                    }
                };
                if inserted {
                    self.emit(handle, WorkflowEvent::Artifact { artifact: entry });
                }
            }
            SessionEvent::HoleOpened {
                site_id,
                ordinal,
                name,
                prompt,
                schema,
            } => {
                // 按 (site, ordinal) 跟踪：同名 hole 可能并发打开多次（并发调用同一函数），
                // 每次都要能被填充；对外（通知与 UI）按名字只宣告一次。
                let first_of_name = {
                    let mut meta = handle.meta.lock();
                    let first = !meta
                        .holes
                        .iter()
                        .any(|h| h["name"].as_str() == Some(name.as_str()));
                    let tracked = meta.holes.iter().any(|h| {
                        h["site_id"].as_str() == Some(site_id.as_str())
                            && h["ordinal"].as_u64() == Some(u64::from(ordinal))
                    });
                    if !tracked {
                        meta.holes.push(json!({
                            "site_id": site_id,
                            "ordinal": ordinal,
                            "name": name,
                            "prompt": prompt,
                            "schema": schema,
                        }));
                    }
                    first && !tracked
                };
                // hole 只能由主模型填：投递通知并唤醒空闲的主会话，否则 run 无限期挂起。
                if first_of_name {
                    let mut text = format!(
                        "Workflow run {} paused at hole \"{name}\". Call `fill_workflow_hole` with run_id \"{}\", hole \"{name}\" and a TypeScript function body.",
                        handle.id, handle.id
                    );
                    if !prompt.is_empty() {
                        text.push_str(&format!("\nHole prompt: {prompt}"));
                    }
                    if let Some(schema) = schema.as_ref().filter(|s| !s.is_null()) {
                        text.push_str(&format!("\nThe body must return a value matching: {schema}"));
                    }
                    self.notify_main(handle, text, true);
                    self.emit(
                        handle,
                        WorkflowEvent::HoleOpened {
                            site_id,
                            ordinal,
                            name,
                            prompt,
                            schema,
                        },
                    );
                }
            }
            SessionEvent::HoleCancelled {
                site_id,
                ordinal,
                name,
            } => {
                let last_of_name = {
                    let mut meta = handle.meta.lock();
                    meta.holes.retain(|h| {
                        !(h["site_id"].as_str() == Some(site_id.as_str())
                            && h["ordinal"].as_u64() == Some(u64::from(ordinal)))
                    });
                    !meta
                        .holes
                        .iter()
                        .any(|h| h["name"].as_str() == Some(name.as_str()))
                };
                if last_of_name {
                    self.emit(handle, WorkflowEvent::HoleFilled { name });
                }
            }
            SessionEvent::ActorDiverged { name } => {
                self.emit(
                    handle,
                    WorkflowEvent::Log {
                        level: "warn".into(),
                        message: format!(
                            "actor \"{name}\" diverged from its predecessor's transcript"
                        ),
                    },
                );
            }
        }
    }

    /// 终态：收敛活跃 phase/role 状态、更新 meta、写 run.json、向主会话投递完成通知（幂等）。
    pub(super) fn persist_terminal(&self, handle: &Arc<RunHandle>) {
        let (terminal, final_node_update) = {
            let mut view = handle.view.lock();
            let Some(terminal) = view.terminal.clone() else {
                return;
            };
            if view.terminal_persisted {
                return;
            }
            view.terminal_persisted = true;
            let final_node_status = match terminal.status {
                TerminalStatus::Completed => "done",
                TerminalStatus::Errored => "failed",
                TerminalStatus::Stopped { .. } => "cancelled",
            };
            for phase in &mut view.phases {
                if phase.status == "running" {
                    phase.status = final_node_status.into();
                }
            }
            for role in &mut view.roles {
                role.asks_in_flight = 0;
                if role.status == "running"
                    || role.status == "throttled"
                    || (role.status == "pending" && role.asks_done > 0)
                {
                    role.status = final_node_status.into();
                }
            }
            (terminal, node_update(&view))
        };
        if let Some(ev) = final_node_update {
            self.emit(handle, ev);
        }
        let mut meta = handle.meta.lock();
        apply_terminal(&mut meta, &terminal);
        let (status, notice_body) = match &meta.status {
            s if s == "completed" => (
                WorkflowRunStatus::Completed,
                format!(
                    "Workflow run \"{}\" ({}) completed. Result:\n{}",
                    meta.title,
                    handle.id,
                    serde_json::to_string_pretty(&meta.result.clone().unwrap_or(Value::Null))
                        .unwrap_or_default()
                ),
            ),
            s if s == "errored" => (
                WorkflowRunStatus::Errored,
                format!(
                    "Workflow run \"{}\" ({}) errored: {}",
                    meta.title,
                    handle.id,
                    meta.error.clone().unwrap_or_default()
                ),
            ),
            _ => (
                WorkflowRunStatus::Stopped {
                    reason: match meta.stop_reason.as_deref() {
                        Some("interrupted") => WorkflowStopReason::Interrupted,
                        Some("provider") => WorkflowStopReason::Provider,
                        _ => WorkflowStopReason::User,
                    },
                },
                format!(
                    "Workflow run \"{}\" ({}) stopped ({}).",
                    meta.title,
                    handle.id,
                    meta.stop_reason.clone().unwrap_or_else(|| "user".into())
                ),
            ),
        };
        // 终态投影写进 meta：view 随后释放，快照/列表从 meta 还原。
        {
            let view = handle.view.lock();
            meta.roles = view.roles.clone();
            meta.phases = view.phases.clone();
            meta.usage = view.usage.clone();
        }
        // 终态通知进主会话 notice 队列，父模型下一轮能看到（与子代理收尾同款）。
        let mut notice = notice_body;
        if !meta.reports.is_empty() {
            notice.push_str(&format!(
                "\nReports: {}",
                serde_json::to_string(&meta.reports).unwrap_or_default()
            ));
        }
        let dir = handle.dir.clone();
        let meta_json = serde_json::to_vec_pretty(&*meta).unwrap_or_default();
        drop(meta);
        // shutdown 等待此任务结束；返回前须同步终态，避免释放租约后仍有旧写入。
        if let Err(error) = std::fs::File::create(dir.join("run.json")).and_then(|mut file| {
            file.write_all(&meta_json)?;
            file.sync_all()
        }) {
            tracing::warn!(run_id = %handle.id, %error, "workflow 终态落盘失败");
        }
        // 完成/报错需要主模型接手汇报或处理；停止类（用户停止、中断、上游挂起）只留通知不唤醒。
        let wake = matches!(
            status,
            WorkflowRunStatus::Completed | WorkflowRunStatus::Errored
        );
        self.notify_main(handle, notice, wake);
        self.emit(handle, WorkflowEvent::RunStatus { status });
    }

    /// 向主会话投递一条模型可见的通知；`wake` 时置位并唤醒空闲主会话
    /// （前台提示仍在跑时由其收尾路径接力）。
    pub(super) fn notify_main(&self, handle: &Arc<RunHandle>, text: String, wake: bool) {
        let inner = Arc::clone(&self.inner);
        let session_id = self.session_id.clone();
        let capabilities = handle.capabilities.clone();
        tokio::spawn(async move {
            let Ok(parent) = inner.sessions.get(&session_id).await else {
                return;
            };
            let runtime = inner.runtime(&session_id).await;
            {
                // 与 notice drain 同锁置位：不会出现有位无通知的空唤醒。
                let mut state = parent.state.lock().await;
                state
                    .notices
                    .push(crate::session::state::SessionNotice::new(text));
                if wake {
                    runtime
                        .workflow_wake
                        .store(true, std::sync::atomic::Ordering::Release);
                }
            }
            if wake && !inner.shutdown.is_cancelled() {
                crate::service::prompt::wake_for_jobs(inner, capabilities, session_id).await;
            }
        });
    }

    pub(super) fn fail_run(&self, handle: &Arc<RunHandle>, message: &str) {
        handle.cancel.cancel();
        let mut view = handle.view.lock();
        if view.terminal.is_none() {
            view.terminal = Some(Terminal {
                status: TerminalStatus::Stopped {
                    reason: crate::workflow::engine::StopReason::Interrupted,
                },
                result: None,
                error_code: Some("E_HOST".into()),
                error_message: Some(message.to_string()),
            });
        }
        drop(view);
        self.persist_terminal(handle);
    }
}
