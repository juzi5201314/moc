//! workflow driver：把引擎派发映射到真实副作用。
//!
//! - `Ask` → run 专属子会话：guest 声明的 `persona.system` 与 `persona.tools`
//!   冻结为动态角色契约；首个 ask 以 `task` 发起，后续 ask 走 run 专属消息入口。
//!   `output_schema` 约束结构化交付；不符合 schema 时修复重试有上限
//!   （`[workflow].ask_max_repairs`）。上下文续接按 [`ActorContext`]：Fresh 新
//!   会话；Existing 续本会话；SeedFrom 真 fork——把前驱 actor 子会话的
//!   transcript 逐字截到第 user_turns 个 user 消息之前，复制成新子会话，
//!   前驱文件保持不动（那是前驱 run 的审计记录）。
//! - `world.run` → 固定 argv 直跑（不经 shell），由会话沙箱以 argv 包裹（审批命令集即授权）；
//! - `world.read` → files.* / git.* 只读实现（git 固定白名单子命令）；
//! - `artifact.file/markdown` → 版本化写 `<run>/artifacts/`。

use std::sync::Arc;

use serde_json::{Value, json};

use crate::service::CoreInner;
use crate::session::entries::Entry;
use crate::workflow::engine::{ActorContext, DriverOutcome, DriverRequest};
use crate::workflow::facade;
use moc_llm::Role;

use super::RunHandle;

/// wire 枚举 → serde 名（`files_glob`/`git_diff` 等；`{kind:?}` 小写化会把
/// `FilesGlob` 错拼成 `filesglob`，这里统一走 serde 序列化）。
pub(crate) fn serde_op_name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// actor 模型解析链（facade 顺序）：运行中/审批窗覆盖（role_models，
/// `site#ord` 优先）> persona.model（字面量直接用；{model_id, ref_id}
/// 先查 model_ref_map 重映射）> plan.roles 的 model_source（literal 直接；
/// routed 取首 ref 经 model_ref_map 或 plan.model_refs）> subagent_model >
/// 审批时快照的 session_model。
pub(crate) fn resolve_actor_model(
    meta: &super::RunMeta,
    actor_site_id: &str,
    actor_ordinal: u32,
    persona: &Value,
) -> String {
    if actor_ordinal > 0
        && let Some(m) = meta
            .role_models
            .get(&format!("{actor_site_id}#{actor_ordinal}"))
    {
        return m.clone();
    }
    if let Some(m) = meta.role_models.get(actor_site_id) {
        return m.clone();
    }
    match persona.get("model") {
        Some(Value::String(m)) if !m.is_empty() => return m.clone(),
        Some(model @ Value::Object(_)) => {
            if let Some(m) = model
                .get("ref_id")
                .and_then(|v| v.as_str())
                .and_then(|r| meta.model_ref_map.get(r))
            {
                return m.clone();
            }
            if let Some(m) = model
                .get("model_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return m.to_string();
            }
        }
        _ => {}
    }
    if let Some(source) = meta
        .plan
        .get("roles")
        .and_then(|r| r.as_array())
        .and_then(|roles| {
            roles.iter().find_map(|r| {
                (r.get("role_id").and_then(|v| v.as_str()) == Some(actor_site_id))
                    .then(|| r.get("model_source").cloned())
                    .flatten()
            })
        })
    {
        match source.get("kind").and_then(|k| k.as_str()) {
            Some("literal") => {
                if let Some(m) = source
                    .get("model")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    return m.to_string();
                }
            }
            Some("routed") => {
                if let Some(first) = source
                    .get("refs")
                    .and_then(|r| r.as_array())
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str())
                {
                    if let Some(m) = meta.model_ref_map.get(first) {
                        return m.clone();
                    }
                    if let Some(m) = meta
                        .plan
                        .get("model_refs")
                        .and_then(|r| r.as_array())
                        .and_then(|refs| {
                            refs.iter().find_map(|r| {
                                (r.get("ref_id").and_then(|v| v.as_str()) == Some(first))
                                    .then(|| r.get("model_id").and_then(|v| v.as_str()))
                                    .flatten()
                            })
                        })
                        .filter(|s| !s.is_empty())
                    {
                        return m.to_string();
                    }
                }
            }
            _ => {}
        }
    }
    meta.subagent_model
        .clone()
        .or_else(|| meta.session_model.clone())
        .unwrap_or_else(|| "default".into())
}

/// 运行期命令闸：不在已批准命令集（含 hole 增量批准）内的 `world.run` 拒绝执行。
pub(crate) fn unapproved_command(meta: &super::RunMeta, command: &str) -> Option<DriverOutcome> {
    if meta.commands.iter().any(|approved| approved == command) {
        return None;
    }
    tracing::warn!(run_id = %meta.run_id, command, "workflow 请求未批准的 world.run 命令");
    Some(DriverOutcome::Failed {
        code: "E_UNAPPROVED_COMMAND".into(),
        message: format!(
            "world.run command `{command}` was not approved for this run (approved: [{}])",
            meta.commands.join(", ")
        ),
    })
}

/// 引擎派发的执行者；每次派发 `tokio::spawn` 一份。
pub(crate) struct WorkflowDriver {
    pub inner: Arc<CoreInner>,
    pub session_id: String,
    pub run: Arc<RunHandle>,
}

impl WorkflowDriver {
    pub async fn execute(&self, request: &DriverRequest) -> DriverOutcome {
        match request {
            DriverRequest::Ask { .. } => self.ask(request).await,
            DriverRequest::WorldRead { op, args, .. } => self.world_read(op, args).await,
            DriverRequest::WorldRun { .. } => self.world_run(request).await,
            DriverRequest::PublishArtifact { member, spec, .. } => {
                self.publish_artifact(member, spec).await
            }
            DriverRequest::CancelAsk {
                actor_site_id,
                actor_ordinal,
                ..
            } => self.cancel_ask(actor_site_id, *actor_ordinal).await,
        }
    }

    /// ask：会话内首次 → spawn（task=指令），之后 → message+wait；schema 校验带修复重试。
    async fn ask(&self, request: &DriverRequest) -> DriverOutcome {
        let DriverRequest::Ask {
            actor_site_id,
            actor_ordinal,
            actor_seq,
            instructions,
            schema,
            context,
            persona,
            ..
        } = request
        else {
            unreachable!()
        };
        let actor_key = (actor_site_id.clone(), *actor_ordinal);
        let role_id = if *actor_ordinal == 0 {
            actor_site_id.clone()
        } else {
            format!("{actor_site_id}#{actor_ordinal}")
        };
        let existing = self.run.view.lock().actor_sessions.get(&actor_key).cloned();
        let model = {
            let meta = self.run.meta.lock();
            resolve_actor_model(&meta, actor_site_id, *actor_ordinal, persona)
        };
        let effective_schema = structured_schema(schema);
        let (child_id, spawned_now, reused_from_journal) = match existing {
            Some(id) => (id, false, false),
            None => match context {
                // Resume 时复用 journal 已记录的子会话，不重复 spawn 孤儿会话。
                ActorContext::Existing { child_session_id }
                    if self.inner.sessions.get(child_session_id).await.is_ok() =>
                {
                    self.run
                        .view
                        .lock()
                        .actor_sessions
                        .insert(actor_key.clone(), child_session_id.clone());
                    (child_session_id.clone(), false, true)
                }
                _ => {
                    let spawn_ctx = match context {
                        ActorContext::Existing { .. } => &ActorContext::Fresh,
                        other => other,
                    };
                    match self
                        .spawn_actor(spawn_ctx, instructions, &effective_schema, &model, persona)
                        .await
                    {
                        Ok(id) => {
                            self.run.engine.lock().actor_session_created(
                                actor_site_id,
                                *actor_ordinal,
                                &id,
                            );
                            self.run
                                .view
                                .lock()
                                .actor_sessions
                                .insert(actor_key.clone(), id.clone());
                            (id, true, false)
                        }
                        Err(outcome) => return outcome,
                    }
                }
            },
        };
        let max_repairs = self.inner.config.read().workflow.ask_max_repairs;
        // 用量差分：本 ask（含 schema 修复重试）在子会话累计用量上的增量；费用按
        // actor 解析模型的 per-million 定价折算。
        let pricing = self
            .resolve_model_for_child(&model)
            .await
            .and_then(|m| m.pricing);
        let usage_before = self.child_usage(&child_id).await;

        // Resume 时检查已有 actor 会话是否正处于未完成回合或刚完成首个 yield 但尚未写入 journal：
        // - 未完成回合：直接走回合内 `retry_wakeup_with_cancel`，保留工具进展且不重复投递指令；
        // - 首个 ask 已 yield 落盘：直接消费持久化的 `last_yield`，避免重复消耗模型调用。
        let mut resume_in_turn = false;
        let mut precomputed_entry: Option<moc_protocol::methods::AgentWaitEntry> = None;
        if reused_from_journal
            && let Ok(entries) = self.inner.sessions.read_entries(&child_id).await
        {
            if !crate::service::prompt::turn_completed(&entries) {
                resume_in_turn = true;
            } else if *actor_seq == 0
                && let Ok(record) = self.inner.sessions.get(&child_id).await
            {
                let state = record.state.lock().await;
                if let Some(yielded) = state.last_yield.clone() {
                    precomputed_entry = Some(moc_protocol::methods::AgentWaitEntry {
                        id: child_id.clone(),
                        title: state.session.title.clone(),
                        status: moc_protocol::methods::AgentStatus::Completed,
                        message: Some(moc_llm::Message::assistant_text(yielded.report)),
                        finish_reason: state.last_finish_reason.clone(),
                        structured_result: yielded.result,
                        current_activity: Vec::new(),
                        last_progress: None,
                    });
                }
            }
        }

        let mut text = if spawned_now || resume_in_turn || precomputed_entry.is_some() {
            None
        } else {
            Some(instructions.clone())
        };
        for attempt in 0..=max_repairs {
            let entry = if let Some(entry) = precomputed_entry.take() {
                entry
            } else {
                if attempt == 0 && resume_in_turn {
                    let latest_model = {
                        let meta = self.run.meta.lock();
                        resolve_actor_model(&meta, actor_site_id, *actor_ordinal, persona)
                    };
                    self.sync_actor_before_message(&child_id, &latest_model, &effective_schema)
                        .await;
                    if let Err(outcome) = self.resume_actor_in_turn(&child_id).await {
                        return outcome;
                    }
                } else {
                    let send_text = text.take().or_else(|| {
                        (attempt > 0 || (!spawned_now && !resume_in_turn))
                            .then(|| instructions.clone())
                    });
                    if let Some(msg) = send_text {
                        let latest_model = {
                            let meta = self.run.meta.lock();
                            resolve_actor_model(&meta, actor_site_id, *actor_ordinal, persona)
                        };
                        self.sync_actor_before_message(
                            &child_id,
                            &latest_model,
                            &effective_schema,
                        )
                        .await;
                        if let Err(outcome) = self.deliver_workflow_message(&child_id, msg).await {
                            return outcome;
                        }
                    }
                }
                let run_for_status = Arc::clone(&self.run);
                let role_for_status = role_id.clone();
                match crate::agents::wait_workflow_actor(
                    &self.inner,
                    &self.session_id,
                    &child_id,
                    &self.run.cancel,
                    move |throttled| {
                        let update = {
                            let mut view = run_for_status.view.lock();
                            if let Some(role) = view
                                .roles
                                .iter_mut()
                                .find(|r| r.role_id == role_for_status)
                            {
                                let next = if throttled { "throttled" } else { "running" };
                                if role.status != next {
                                    role.status = next.into();
                                    super::node_update(&view)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(event) = update
                            && let Some(sender) = run_for_status.workflow_events.lock().as_ref()
                        {
                            let _ = sender.send(event);
                        }
                    },
                )
                .await
                {
                    Ok(entry) => entry,
                    Err(e) => {
                        return DriverOutcome::Failed {
                            code: "E_ACTOR".into(),
                            message: format!("failed while waiting for actor: {e}"),
                        };
                    }
                }
            };
            if self.run.cancel.is_cancelled() {
                if self.inner.is_hibernating(&self.session_id)
                    || self.inner.is_hibernating(&child_id)
                {
                    return DriverOutcome::Suspended {
                        reason: crate::workflow::engine::StopReason::Interrupted,
                        message: "workflow actor hibernated".into(),
                    };
                }
                return DriverOutcome::Failed {
                    code: "E_CANCELLED".into(),
                    message: "workflow actor cancelled".into(),
                };
            }
            if entry.status == moc_protocol::methods::AgentStatus::Stopped {
                return DriverOutcome::Failed {
                    code: "E_CANCELLED".into(),
                    message: "workflow actor cancelled".into(),
                };
            }
            if entry.status == moc_protocol::methods::AgentStatus::Suspended {
                let detail = entry
                    .message
                    .as_ref()
                    .map(|m| m.text())
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| {
                        "actor suspended after transient upstream failures".into()
                    });
                let reason = if self.inner.is_hibernating(&self.session_id)
                    || self.inner.is_hibernating(&child_id)
                {
                    crate::workflow::engine::StopReason::Interrupted
                } else {
                    crate::workflow::engine::StopReason::Provider
                };
                return DriverOutcome::Suspended {
                    reason,
                    message: detail,
                };
            }
            if entry.status == moc_protocol::methods::AgentStatus::Failed {
                let detail = entry
                    .message
                    .as_ref()
                    .map(|m| m.text())
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| entry.finish_reason.map(|r| format!("{r:?}")))
                    .unwrap_or_else(|| "actor turn failed".into());
                let provider_failure = self
                    .inner
                    .agents
                    .lock()
                    .await
                    .items
                    .get(&child_id)
                    .is_some_and(|rt| rt.provider_failure);
                if provider_failure {
                    return DriverOutcome::Suspended {
                        reason: crate::workflow::engine::StopReason::Provider,
                        message: detail,
                    };
                }
                return DriverOutcome::Failed {
                    code: "E_ACTOR".into(),
                    message: detail,
                };
            }
            // 交付值：schema 化的优先取 structured_result，兼容模型把 JSON 放进报告文本；
            // 纯文本 ask 取 yield 报告。
            let value = if effective_schema.is_some() {
                entry
                    .structured_result
                    .clone()
                    .filter(|v| !v.is_null())
                    .or_else(|| {
                        entry
                            .message
                            .as_ref()
                            .and_then(|m| serde_json::from_str::<Value>(m.text().trim()).ok())
                    })
            } else {
                entry
                    .structured_result
                    .clone()
                    .filter(|v| !v.is_null())
                    .or_else(|| entry.message.as_ref().map(|m| Value::String(m.text())))
            };
            let usage = usage_diff(
                &self.child_usage(&child_id).await,
                &usage_before,
                pricing.as_ref(),
            );
            // 交付统计子会话 transcript 的 User 消息数（SeedFrom 截断点；
            // schema 修复重试也占 user 位）。
            let user_turns = self.child_user_turns(&child_id).await;
            match (&effective_schema, &value) {
                (Some(target_schema), Some(v)) if schema_ok(target_schema, v) => {
                    return DriverOutcome::Completed(
                        json!({"value": v, "usage": usage, "user_turns": user_turns}),
                    );
                }
                (Some(target_schema), _) => {
                    if attempt == max_repairs {
                        return DriverOutcome::Failed {
                            code: "E_SCHEMA".into(),
                            message: "ask output did not match output_schema after repair retries"
                                .into(),
                        };
                    }
                    text = Some(format!(
                        "Your previous reply did not satisfy output_schema. Call `yield` with a `result` JSON value strictly matching:\n{}",
                        serde_json::to_string_pretty(target_schema).unwrap_or_default()
                    ));
                }
                (None, _) => {
                    let final_val = if schema.is_some() {
                        match value {
                            Some(Value::String(s)) => Value::String(s),
                            Some(other) => Value::String(other.to_string()),
                            None => Value::String(String::new()),
                        }
                    } else {
                        value.unwrap_or(Value::Null)
                    };
                    return DriverOutcome::Completed(json!({
                        "value": final_val,
                        "usage": usage,
                        "user_turns": user_turns,
                    }));
                }
            }
        }
        unreachable!()
    }

    async fn resolve_model_for_child(&self, model: &str) -> Option<crate::ResolvedModel> {
        let config = self
            .inner
            .project_config(std::path::Path::new(&self.run.cwd))
            .ok()?;
        let selector = if model == "inherit" {
            let parent = self.inner.sessions.get(&self.session_id).await.ok()?;
            let m = parent.state.lock().await.model.clone();
            m
        } else {
            model.to_owned()
        };
        config.resolve_model(&selector).ok()
    }

    /// 续问/修复前同步子会话的 `output_schema` 与最新角色模型，避免同一 actor 混用
    /// 纯文本与结构化 ask 或中途改模型不生效。
    async fn sync_actor_before_message(
        &self,
        child_id: &str,
        model: &str,
        effective_schema: &Option<Value>,
    ) {
        self.inner.runtime(child_id).await.wait_agent_finish().await;
        if let Ok(record) = self.inner.sessions.get(child_id).await {
            let current_model = {
                let mut state = record.state.lock().await;
                if let Some(meta) = state.agent.as_mut() {
                    meta.output_schema = effective_schema.clone();
                }
                state.model.clone()
            };
            if let Some(resolved) = self.resolve_model_for_child(model).await {
                let target = resolved.actual_selector().to_owned();
                if target != current_model {
                    let _ = self.inner.sessions.set_model(child_id, target).await;
                }
            }
        }
    }

    /// 对中断于回合内的既有 actor 执行回合内续跑（剪尾重放未完成调用，不重复发送用户指令）。
    async fn resume_actor_in_turn(&self, child_id: &str) -> Result<(), DriverOutcome> {
        self.inner.runtime(child_id).await.wait_agent_finish().await;
        self.inner.supervisor.remove(child_id);
        let record = self
            .inner
            .sessions
            .get(child_id)
            .await
            .map_err(|e| DriverOutcome::Failed {
                code: "E_ACTOR".into(),
                message: format!("failed to load actor session: {e}"),
            })?;
        let session = record.state.lock().await.session.clone();
        if let Some((provider_id, _)) = session.model.split_once('/') {
            self.inner.provider_gate(provider_id).clear_quota_block();
        }
        let prompt_lock = record.try_prompt_lock().map_err(|e| DriverOutcome::Failed {
            code: "E_ACTOR".into(),
            message: format!("actor session is busy: {e}"),
        })?;
        crate::agents::retry_wakeup_with_cancel(
            Arc::clone(&self.inner),
            self.run.capabilities.clone(),
            self.session_id.clone(),
            &session,
            prompt_lock,
            self.run.cancel.child_token(),
        )
        .await
        .map_err(|e| DriverOutcome::Failed {
            code: "E_ACTOR".into(),
            message: format!("failed to resume actor in-turn: {e}"),
        })
    }

    /// 向已有子 actor 投递消息并检查回执；若命中上一轮「正在收尾」窗口则待落定后重试一次。
    async fn deliver_workflow_message(
        &self,
        child_id: &str,
        msg: String,
    ) -> Result<(), DriverOutcome> {
        self.inner.runtime(child_id).await.wait_agent_finish().await;
        for retry in 0..2 {
            let res = crate::agents::message_workflow(
                Arc::clone(&self.inner),
                self.run.capabilities.clone(),
                self.session_id.clone(),
                &self.run.id,
                child_id.to_owned(),
                msg.clone(),
            )
            .await
            .map_err(|e| DriverOutcome::Failed {
                code: "E_ACTOR".into(),
                message: format!("failed to deliver message to actor: {e}"),
            })?;
            let failed = res
                .receipts
                .first()
                .filter(|r| r.outcome == moc_protocol::methods::AgentMessageOutcome::Failed);
            let Some(receipt) = failed else {
                return Ok(());
            };
            if retry == 0
                && !self.run.cancel.is_cancelled()
                && self
                    .inner
                    .agents
                    .lock()
                    .await
                    .items
                    .get(child_id)
                    .is_some_and(|rt| crate::agents::live(rt.info.status))
            {
                let _ = crate::agents::wait_workflow_actor(
                    &self.inner,
                    &self.session_id,
                    child_id,
                    &self.run.cancel,
                    |_| {},
                )
                .await;
                self.inner.runtime(child_id).await.wait_agent_finish().await;
                continue;
            }
            return Err(DriverOutcome::Failed {
                code: "E_ACTOR".into(),
                message: receipt
                    .error
                    .clone()
                    .unwrap_or_else(|| "failed to deliver message to actor".into()),
            });
        }
        unreachable!()
    }

    /// 仅当前 run 的 driver 可创建动态 actor；提示、工具与所属 run 一并冻结。
    async fn spawn_actor(
        &self,
        context: &ActorContext,
        instructions: &str,
        schema: &Option<Value>,
        model: &str,
        persona: &Value,
    ) -> Result<String, DriverOutcome> {
        let meta = self.run.meta.lock().clone();
        // SeedFrom：前驱 actor 子会话 transcript 截到第 user_turns 个 user 消息之前，
        // 逐字 fork 进新子会话（不碰前驱文件——那是前驱 run 的审计记录）。
        let seed_entries = match context {
            ActorContext::SeedFrom {
                child_session_id,
                user_turns,
                ..
            } => {
                let source = match self.inner.sessions.get(child_session_id).await {
                    Ok(record) => record,
                    Err(e) => {
                        return Err(DriverOutcome::Failed {
                            code: "E_ACTOR".into(),
                            message: format!("failed to read predecessor actor session: {e}"),
                        });
                    }
                };
                let st = source.state.lock().await;
                transcript_prefix(&st.log_entries(), *user_turns)
            }
            _ => Vec::new(),
        };
        // 角色提示使用 guest 声明全文，不使用 plan 中截断的展示摘要。
        let context_text: Option<String> = persona
            .get("system")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let tools = match persona.get("tools") {
            None => None,
            Some(value) => match serde_json::from_value::<Vec<String>>(value.clone()) {
                Ok(names) if names.iter().all(|name| !name.trim().is_empty()) => Some(
                    crate::agents::ToolPolicy::Allow(names.into_iter().collect()),
                ),
                _ => {
                    return Err(DriverOutcome::Failed {
                        code: "E_ARGS".into(),
                        message: "persona.tools must be an array of non-empty tool names".into(),
                    });
                }
            },
        };
        let spec = crate::agents::SpawnSpec {
            task: instructions.to_string(),
            title: persona
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| Some("workflow actor".into())),
            profile: crate::agents::SpawnProfile::Workflow {
                run_id: self.run.id.clone(),
                model: model.to_owned(),
                system: context_text,
                tools,
                output_schema: schema.clone(),
            },
            seed_entries,
        };
        drop(meta);
        match crate::agents::spawn(
            Arc::clone(&self.inner),
            self.run.capabilities.clone(),
            self.session_id.clone(),
            spec,
        )
        .await
        {
            Ok(result) => Ok(result.agent.id),
            Err(e) => Err(DriverOutcome::Failed {
                code: "E_ACTOR".into(),
                message: format!("failed to spawn actor: {e}"),
            }),
        }
    }

    /// `world.run`：固定 argv 经 sandbox wrap 直跑（不经 shell）。命令名必须在本 run 已批准的
    /// 命令集内：guest 请求来自脚本运行时，编译期分析不能当作唯一保证。
    async fn world_run(&self, request: &DriverRequest) -> DriverOutcome {
        let DriverRequest::WorldRun {
            command,
            args,
            timeout_ms,
            output,
            ..
        } = request
        else {
            unreachable!()
        };
        if let Some(outcome) = unapproved_command(&self.run.meta.lock(), command) {
            return outcome;
        }
        let policy = self.run.policy.lock().clone();
        let Some(policy) = policy else {
            return DriverOutcome::Failed {
                code: "E_SANDBOX".into(),
                message: "world.run missing sandbox policy snapshot".into(),
            };
        };
        world_run_impl(
            &policy,
            command,
            args,
            *timeout_ms,
            output,
            &self.run.cancel,
        )
        .await
    }

    /// files.* / git.* 只读实现。
    async fn world_read(&self, op: &str, args: &Value) -> DriverOutcome {
        let cap = self.inner.config.read().workflow.file_read_bytes;
        world_read_impl(&self.run.cwd, cap, op, args).await
    }

    /// artifact.file/markdown → 版本化写 `<run>/artifacts/`。
    /// wire 参数 `[id, path|content, opts]`；meta.artifacts 条目与
    /// `WorkflowEvent::Artifact` 载荷同形。
    async fn publish_artifact(&self, member: &str, spec: &Value) -> DriverOutcome {
        // 版本号分配 → 写文件 → push 条目串行化（函数体内无 await，
        // 并发同 id publish 不会算出同一版本）。
        let _publish_guard = self.run.publish_lock.lock();
        let args = spec.as_array().cloned().unwrap_or_default();
        let Some(id) = args.first().and_then(|a| a.as_str()).map(str::to_string) else {
            return DriverOutcome::Failed {
                code: "E_ARTIFACT".into(),
                message: format!("artifact.{member} requires an id"),
            };
        };
        // id 参与拼路径：运行期也按编译期字符集校验。
        if !crate::workflow::compile::valid_artifact_id(&id) {
            return DriverOutcome::Failed {
                code: "E_ARTIFACT".into(),
                message: format!("artifact id \"{id}\" must match [A-Za-z0-9_.-]{{1,64}}"),
            };
        }
        let opts = args.get(2).cloned().unwrap_or(Value::Null);
        let opt_str = |key: &str| opts.get(key).and_then(|v| v.as_str()).map(String::from);
        let title = opt_str("title");
        let description = opt_str("description");
        if title
            .as_deref()
            .is_some_and(|t| t.chars().count() > facade::ARTIFACT_MAX_TITLE_LEN)
            || description
                .as_deref()
                .is_some_and(|d| d.chars().count() > facade::ARTIFACT_MAX_DESCRIPTION_LEN)
        {
            return DriverOutcome::Failed {
                code: "E_ARTIFACT".into(),
                message: "artifact title/description exceeds the cap".into(),
            };
        }
        // primary：本 run 已有其他 id 为 primary → 拒；同 id 一旦 primary 后续版本保持。
        let (primary, version) = {
            let meta = self.run.meta.lock();
            let prior: Vec<&Value> = meta
                .artifacts
                .iter()
                .filter(|a| a.get("artifact_id").and_then(|v| v.as_str()) == Some(id.as_str()))
                .collect();
            let was_primary = prior
                .iter()
                .any(|a| a.get("primary").and_then(|v| v.as_bool()).unwrap_or(false));
            let requested = opts
                .get("primary")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if requested
                && !was_primary
                && meta.artifacts.iter().any(|a| {
                    a.get("artifact_id").and_then(|v| v.as_str()) != Some(id.as_str())
                        && a.get("primary").and_then(|v| v.as_bool()).unwrap_or(false)
                })
            {
                return DriverOutcome::Failed {
                    code: "E_ARTIFACT".into(),
                    message: "another artifact is already primary in this run".into(),
                };
            }
            (
                was_primary || requested,
                prior.iter().filter(|a| a.get("version").is_some()).count() as u32 + 1,
            )
        };
        if version as usize > facade::ARTIFACT_MAX_VERSIONS {
            return DriverOutcome::Failed {
                code: "E_ARTIFACT".into(),
                message: format!(
                    "artifact \"{id}\" exceeds {} versions",
                    facade::ARTIFACT_MAX_VERSIONS
                ),
            };
        }
        let dir = self.run.dir.join("artifacts").join(&id);
        let (stored, content_type) = match member {
            "file" => {
                let Some(path_arg) = args.get(1).and_then(|a| a.as_str()) else {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: "artifact.file requires path".into(),
                    };
                };
                let source = match workspace_file(&self.run.cwd, path_arg) {
                    Ok(p) => p,
                    Err(o) => return o,
                };
                let meta_fs = match std::fs::metadata(&source) {
                    Ok(m) if m.is_file() => m,
                    _ => {
                        return DriverOutcome::Failed {
                            code: "E_ARTIFACT".into(),
                            message: format!("{path_arg} is not a regular file"),
                        };
                    }
                };
                if meta_fs.len() > facade::ARTIFACT_MAX_FILE_BYTES {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: format!("file exceeds {} bytes", facade::ARTIFACT_MAX_FILE_BYTES),
                    };
                }
                let basename = source
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".into());
                let stored = format!("v{version}_{basename}");
                if let Err(e) = std::fs::create_dir_all(&dir)
                    .and_then(|_| std::fs::copy(&source, dir.join(&stored)).map(|_| ()))
                {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: e.to_string(),
                    };
                }
                let content_type =
                    opt_str("contentType").unwrap_or_else(|| content_type_of(&source).to_string());
                (stored, Some(content_type))
            }
            _ => {
                let Some(content) = args.get(1).and_then(|a| a.as_str()) else {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: "artifact.markdown requires content string".into(),
                    };
                };
                if content.len() > facade::ARTIFACT_MAX_MARKDOWN_BYTES {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: format!(
                            "markdown exceeds {} bytes",
                            facade::ARTIFACT_MAX_MARKDOWN_BYTES
                        ),
                    };
                }
                let stored = format!("v{version}_content.md");
                if let Err(e) = std::fs::create_dir_all(&dir)
                    .and_then(|_| std::fs::write(dir.join(&stored), content))
                {
                    return DriverOutcome::Failed {
                        code: "E_ARTIFACT".into(),
                        message: e.to_string(),
                    };
                }
                (
                    stored,
                    opt_str("contentType").or_else(|| Some("text/markdown".into())),
                )
            }
        };
        let mut meta = self.run.meta.lock();
        let mut entry = json!({
            "artifact_id": id,
            "member": member,
            "version": version,
            "file": stored,
        });
        if let Some(ct) = content_type {
            entry["content_type"] = json!(ct);
        }
        if let Some(t) = title {
            entry["title"] = json!(t);
        }
        if let Some(d) = description {
            entry["description"] = json!(d);
        }
        if primary {
            entry["primary"] = json!(true);
        }
        meta.artifacts.push(entry);
        DriverOutcome::Completed(json!({"id": id, "version": version}))
    }

    /// 子会话 transcript 的 User 消息数（ask 交付的 user_turns）。
    async fn child_user_turns(&self, child_id: &str) -> u32 {
        match self.inner.sessions.get(child_id).await {
            Ok(record) => {
                let state = record.state.lock().await;
                state
                    .entries
                    .iter()
                    .filter(|e| {
                        e.message_entry()
                            .is_some_and(|entry| entry.message.role == Role::User)
                    })
                    .count() as u32
            }
            Err(_) => 0,
        }
    }

    /// 子会话累计用量快照（模型无关合计；会话读不到时回零）。
    /// 子会话的累计用量：`state.usage` 只是最后一次响应，记账要按 model_usage
    /// 累计表求和（与 `session/usage` 同口径）。
    async fn child_usage(&self, child_id: &str) -> moc_llm::Usage {
        match self.inner.sessions.get(child_id).await {
            Ok(record) => {
                let state = record.state.lock().await;
                let mut total = moc_llm::Usage::default();
                for usage in state.model_usage.values() {
                    crate::session::state::add_usage(&mut total, usage.usage);
                }
                total
            }
            Err(_) => moc_llm::Usage::default(),
        }
    }

    /// 取消 actor 上的在飞 ask（停子会话当前轮）。
    async fn cancel_ask(&self, actor_site_id: &str, actor_ordinal: u32) -> DriverOutcome {
        let key = (actor_site_id.to_string(), actor_ordinal);
        let child = self.run.view.lock().actor_sessions.get(&key).cloned();
        if let Some(child) = child {
            let _ = crate::agents::stop(&self.inner, self.session_id.clone(), child, None).await;
        }
        DriverOutcome::Completed(json!({"cancelled": true}))
    }
}

mod world;
use world::workspace_file;
pub(crate) use world::world_read_impl;
pub(crate) use world::world_run_impl;

/// 纯文本 `ask()` 的默认 `{"type": "string"}` 不开启子会话结构化 `output_schema`，
/// 避免子代理以普通 `yield({ report })` 交付时被拒绝。
fn structured_schema(schema: &Option<Value>) -> Option<Value> {
    let s = schema.as_ref()?;
    if s.as_object()
        .is_some_and(|m| m.len() == 1 && m.get("type").and_then(|v| v.as_str()) == Some("string"))
    {
        return None;
    }
    Some(s.clone())
}

fn schema_ok(schema: &Value, value: &Value) -> bool {
    jsonschema::validator_for(schema)
        .map(|v| v.is_valid(value))
        .unwrap_or(false)
}

/// 会话累计用量差分：引擎按 `spent_tokens` 记账，分项与费用进 run 快照。
fn usage_diff(
    after: &moc_llm::Usage,
    before: &moc_llm::Usage,
    pricing: Option<&moc_protocol::methods::ModelPricing>,
) -> Value {
    let input = after.input_tokens.saturating_sub(before.input_tokens);
    let output = after.output_tokens.saturating_sub(before.output_tokens);
    let cached = after
        .cached_input_tokens
        .unwrap_or(0)
        .saturating_sub(before.cached_input_tokens.unwrap_or(0));
    let mut usage = json!({
        "spent_tokens": after.total_tokens().saturating_sub(before.total_tokens()),
        "input_tokens": input,
        "output_tokens": output,
        "cached_input_tokens": cached,
        "reasoning_tokens": after
            .reasoning_tokens
            .unwrap_or(0)
            .saturating_sub(before.reasoning_tokens.unwrap_or(0)),
    });
    if let Some(p) = pricing {
        // input_tokens 已折入缓存命中部分：未命中按 input 价，命中按 cache_read 价
        //（未配置 cache_read 时按 input 价估算）。
        let uncached = input.saturating_sub(cached);
        let cost = (uncached as f64) * p.input / 1e6
            + (cached as f64) * p.cache_read.unwrap_or(p.input) / 1e6
            + (output as f64) * p.output / 1e6;
        usage["cost_usd"] = json!(cost);
    }
    usage
}

/// world.run 输出模式（facade opts.output）。
#[derive(Debug, Clone, Copy)]
enum OutputMode {
    /// 默认：全量捕获，单流超 WORLD_RUN_STREAM_MAX_BYTES 拒绝。
    Full,
    /// stdout/stderr 丢弃。
    Discard,
    /// 每流只保留尾 n 字节。
    Tail(usize),
}

impl OutputMode {
    fn of(output: &Value) -> Self {
        match output {
            Value::String(s) if s == "discard" => Self::Discard,
            Value::Object(_) => output
                .get("tail")
                .and_then(|v| v.as_u64())
                .map(|n| Self::Tail(n as usize))
                .unwrap_or(Self::Full),
            _ => Self::Full,
        }
    }
}

/// artifact.file 的扩展名 → content_type 兜底表（无 mime_guess 依赖）。
fn content_type_of(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "ts" | "tsx" | "mts" | "cts" => "text/typescript",
        "json" | "jsonl" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// SeedFrom 截断点：跳过 header，保留到第 `user_turns` 个 user 消息所属回合结束
///（即第 user_turns+1 个 user 消息之前；不足则取全部）。
fn transcript_prefix(entries: &[Entry], asks: u32) -> Vec<Entry> {
    if asks == 0 || entries.len() <= 1 {
        return Vec::new();
    }
    let mut seen = 0u32;
    let mut end = entries.len();
    for (i, entry) in entries.iter().enumerate().skip(1) {
        if let Entry::Message { message, .. } = entry
            && message.role == Role::User
        {
            seen += 1;
            if seen > asks {
                end = i;
                break;
            }
        }
    }
    entries[1..end].to_vec()
}

#[cfg(test)]
mod tests;
