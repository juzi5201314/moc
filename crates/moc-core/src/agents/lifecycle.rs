use super::AgentProgressState;
use super::AgentToolActivity;
use super::Wakeup;
use super::info_from_session;
use super::parent_snapshot;
use super::preview_text;
use super::prune_terminal_agents;
use super::result::{prepare_result, recorded_changes};
use super::roster::current_info;
use super::spawn::prepare_agent;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::SessionRuntime;
use crate::service::export::redact;
use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
use crate::service::prompt::PromptRun;
use crate::session::SessionRecord;
use crate::session::store::now_ms;
use moc_llm::FinishReason;
use moc_llm::Message;
use moc_protocol::RpcError;
use moc_protocol::methods::{
    AgentProgressEvent, AgentStatus, InputPart, PromptParams, SessionInfo, SessionUpdate,
};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// 提示锁会在 finish 之前释放；屏障必须保留到收尾结束，防止 prepare 替换仍在写的条目。
/// 用守卫清位，让 finish 早退、任务 panic 或 abort 也能放行下一轮。
struct AgentFinishGuard(Arc<SessionRuntime>);

impl Drop for AgentFinishGuard {
    fn drop(&mut self) {
        self.0.agent_finishing.store(false, Ordering::Release);
        self.0.agent_finish_notify.notify_waiters();
    }
}

/// 子代理工具开始时，同时维护现有进度行和独立的模型检查点。
pub(crate) async fn note_activity(inner: &CoreInner, session_id: &str, call: &moc_llm::ToolCall) {
    const ARG_KEYS: [&str; 7] = [
        "command",
        "path",
        "file_path",
        "pattern",
        "query",
        "url",
        "target",
    ];
    let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
    let mut activity = call.name.clone();
    if let Some(args) = &args
        && let Some(arg) = ARG_KEYS
            .iter()
            .find_map(|key| args.get(*key).and_then(serde_json::Value::as_str))
        && let Some(line) = arg.lines().next()
    {
        activity.push(' ');
        activity.push_str(line);
    }
    let (activity, _) = preview_text(&activity, 80);
    // 只向父模型透传白名单字段，不回传命令、搜索表达式或任意工具参数。
    let tool = checkpoint_preview(&call.name);
    let summary_key = match call.name.as_str() {
        "bash" | "execute" => Some("description"),
        "read" | "edit" | "write" | "find" | "grep" => Some("path"),
        _ => None,
    };
    let summary = match summary_key
        .and_then(|key| args.as_ref()?.get(key)?.as_str())
        .map(checkpoint_preview)
    {
        Some(target) if !target.is_empty() => format!("{tool} {target}"),
        _ => tool.clone(),
    };
    let swarm = if let Some(runtime) = inner.agents.lock().await.items.get_mut(session_id) {
        let at = Instant::now();
        runtime.activity = Some(activity);
        runtime.active_tools.insert(
            call.id.clone(),
            AgentToolActivity {
                tool,
                summary: summary.clone(),
                started_at: at,
            },
        );
        runtime.last_progress = Some(AgentProgressState {
            event: AgentProgressEvent::ToolStarted,
            summary,
            at,
        });
        crate::swarm::is_member_preset(runtime.info.preset.as_deref())
    } else {
        false
    };
    if swarm {
        crate::swarm::activity_changed(inner, session_id).await;
    }
}

fn checkpoint_preview(value: &str) -> String {
    let line: String = value
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    preview_text(&redact(line.trim()), 80).0
}

/// 只结束已登记的调用；批次补交的未执行调用不算进展。
pub(crate) async fn note_activity_finished(inner: &CoreInner, session_id: &str, call_id: &str) {
    let swarm = if let Some(runtime) = inner.agents.lock().await.items.get_mut(session_id)
        && let Some(activity) = runtime.active_tools.remove(call_id)
    {
        runtime.last_progress = Some(AgentProgressState {
            event: AgentProgressEvent::ToolFinished,
            summary: activity.summary,
            at: Instant::now(),
        });
        crate::swarm::is_member_preset(runtime.info.preset.as_deref())
    } else {
        false
    };
    if swarm {
        crate::swarm::activity_changed(inner, session_id).await;
    }
}

/// 子代理的取消令牌挂在「父代理的运行令牌」下：父是注册过的子代理时挂它的
/// `runtime.cancel`，`stop_agent` 停父代理后代级联终止；父是顶层会话（不在
/// 注册表）时挂进程 shutdown。
///
/// 不能挂父的 prompt guard：`guard.cancel` 是请求级 token，父的那次 prompt 一
/// 返回即取消，会把还活着的子代理误杀（经 `spawn_agent` 工具 spawn 必踩）。
pub(crate) async fn child_cancel(inner: &CoreInner, parent_id: &str) -> CancellationToken {
    let registry = inner.agents.lock().await;
    match registry.items.get(parent_id) {
        Some(runtime) => runtime.cancel.child_token(),
        None => inner.shutdown.child_token(),
    }
}

/// 启动一次子代理提示。
///
pub(super) async fn record_fusion_anchor(
    inner: &CoreInner,
    parent_id: &str,
    agent_id: &str,
) -> Result<(), CoreError> {
    let parent = inner.sessions.get(parent_id).await?;
    // 只记录委派所在的消息 ID。搭档复用时，撤回其中一轮不会让旧操作串入新分支。
    let lead_entry_id = parent
        .state
        .lock()
        .await
        .transcript
        .iter()
        .rev()
        .find(|entry| entry.message.role == moc_llm::Role::Assistant)
        .map(|entry| entry.id.clone());
    if let Some(lead_entry_id) = lead_entry_id {
        inner
            .sessions
            .append(
                agent_id,
                crate::session::entries::EntryPayload::FusionAnchor { lead_entry_id },
            )
            .await?;
    }
    Ok(())
}

/// `wakeup` 只对「代理消息唤醒」给出。
/// 返回显式 `+ Send` 的 `BoxFuture`，切断 `activate -> run_prompt_with_lock -> retry_wakeup -> activate`
/// 之间的异步自递归 `Send` 推断环（与 `spawn_detached_prompt` 同理）。
pub(super) fn activate(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    agent_id: String,
    task: String,
    cancel: CancellationToken,
    wakeup: Wakeup,
) -> futures_util::future::BoxFuture<'static, Result<(), CoreError>> {
    Box::pin(async move {
        let Wakeup {
            agent,
            swarm_wake,
            prompt_lock,
            retry,
            emit_user,
            awaited,
            anchored,
            review,
        } = wakeup;
        let record = inner.sessions.get(&agent_id).await?;
        let op_guard = inner
            .operations
            .try_admit_main_with_cancel(agent_id.clone(), cancel.clone(), &inner.shutdown)
            .map_err(|_| CoreError::Session(moc_i18n::t!("core.err.session_busy").into_owned()))?;
        // 锁被占说明该会话还有提示没结束，唤醒只能放弃（调用方据此改走收件箱）。
        let prompt_lock = match prompt_lock {
            Some(lock) => lock,
            None => record.try_prompt_lock()?,
        };
        let swarm = record.state.lock().await.swarm_member().is_some();
        let partner =
            super::roles::is_sidekick(record.state.lock().await.session.agent_preset.as_deref());
        let tool_display = if partner {
            let hub = inner.session_hub(&parent_id);
            hub.register_partner(&agent_id);
            // 先写回退锚点再起任务，保证回退 Lead 时能一并裁掉本轮搭档变更。
            if !retry && !anchored {
                record_fusion_anchor(&inner, &parent_id, &agent_id).await?;
            }
            Some(hub)
        } else {
            None
        };
        if partner {
            if !inner.agents.lock().await.items.contains_key(&agent_id) {
                return Err(CoreError::Session(format!("SESSION_NOT_FOUND: {agent_id}")));
            }
            // 在任务启动前登记交接，避免快速失败或快速完成绕过屏障/丢失挂起状态。
            super::sidekick::collection::register(&inner, &parent_id, &agent_id).await?;
        }
        {
            let mut registry = inner.agents.lock().await;
            let runtime = registry
                .items
                .get_mut(&agent_id)
                .ok_or_else(|| CoreError::Session(format!("SESSION_NOT_FOUND: {agent_id}")))?;
            runtime.info.status = AgentStatus::Running;
            runtime.info.suspend_reason = None;
            runtime.info.auto_recovering = false;
            runtime.info.retry_at_ms = None;
            runtime.info.updated_at_ms = now_ms();
            if awaited {
                runtime.awaited = true;
            }
            // 通知正在等待状态切换的监听者。
            runtime.notify.notify_waiters();
        }
        inner.publish_session_update(
            &parent_id,
            None,
            SessionUpdate::AgentStatusChanged {
                agent_id: agent_id.clone(),
                status: AgentStatus::Running,
                last_message: None,
                suspend_reason: None,
                auto_recovering: false,
                retry_at_ms: None,
            },
        );
        let child_hub = inner.session_hub(&agent_id);
        let mut child_op = OperationContext::new(
            op_guard.operation_id.clone(),
            agent_id.clone(),
            cancel.clone(),
            capabilities.clone(),
            child_hub,
        );
        child_op.tool_display = tool_display;
        child_op.review = review.as_ref().map(|turn| Arc::clone(&turn.progress));
        let task_inner = Arc::clone(&inner);
        let mut tasks = inner.agent_tasks.lock().await;
        // 回收已完成的任务和输出，免得 JoinSet 随会话时间无限增长。
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                tracing::error!(%error, "子代理任务失败");
            }
        }
        tasks.spawn(async move {
            let runtime = task_inner.runtime(&agent_id).await;
            runtime.agent_finishing.store(true, Ordering::Release);
            let finishing = AgentFinishGuard(runtime);
            let result = crate::service::prompt::run_prompt_with_lock(
                Arc::clone(&task_inner),
                child_op,
                op_guard,
                PromptParams {
                    session_id: agent_id.clone(),
                    // retry 与无新输入的蜂群后台唤醒不带输入；剪尾重放或 JobNotice 由提示管线负责。
                    input: if retry || task.is_empty() {
                        Vec::new()
                    } else {
                        vec![InputPart::Text { text: task }]
                    },
                    mode: None,
                    enter_plan: false,
                    enter_goal: false,
                    grill: None,
                    agent_message: agent,
                    goal_round: None,
                    max_turns: None,
                },
                Arc::clone(&record),
                prompt_lock,
                if retry {
                    PromptRun::Retry
                } else if swarm {
                    PromptRun::SwarmWake(swarm_wake)
                } else if emit_user {
                    PromptRun::AgentUserWake
                } else {
                    PromptRun::Normal
                },
            )
            .await;
            let completion = review.map(|turn| {
                (
                    turn.finished,
                    result.as_ref().map(|_| ()).map_err(Clone::clone),
                )
            });
            let terminal = finish(
                Arc::clone(&task_inner),
                capabilities,
                parent_id.clone(),
                agent_id.clone(),
                record.clone(),
                cancel,
                result,
            )
            .await;
            if swarm
                && let Err(error) =
                    crate::swarm::after_child(&task_inner, &parent_id, &agent_id, &record).await
            {
                tracing::warn!(%agent_id, %error, "蜂群成员收尾失败");
            }
            drop(finishing);
            if let Some((finished, result)) = completion {
                // 终态与结构化交付物均已落库，才允许父操作开始下一轮。
                let _ = finished.send(result);
            }
            if terminal {
                task_inner.evict_excess_terminal_subagents(&agent_id).await;
            }
        });
        Ok(())
    })
}

async fn finish(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    agent_id: String,
    record: Arc<SessionRecord>,
    cancel: CancellationToken,
    result: Result<moc_protocol::methods::PromptResult, RpcError>,
) -> bool {
    // 测试在提示锁已释放、注册表尚未写入时暂停，确定性复现旧收尾与消息唤醒的交错。
    #[cfg(test)]
    if let Some(gate) = inner
        .runtime(&agent_id)
        .await
        .agent_finish_gate
        .lock()
        .await
        .take()
    {
        gate.wait().await;
        gate.wait().await;
    }
    let suspend_meta = inner.runtime(&agent_id).await.pending_suspend.lock().take();
    let reviewing = agent_id.starts_with(crate::ids::REVIEW_PREFIX);
    let swarm = record.state.lock().await.swarm_member().is_some();
    let user_cancelled = {
        let registry = inner.agents.lock().await;
        registry
            .items
            .get(&agent_id)
            .is_some_and(|runtime| runtime.user_cancelled)
    };
    let hibernating = !user_cancelled && inner.is_hibernating(&agent_id);
    let (mut status, message, mut finish_reason) = match result {
        Ok(result) => {
            if crate::service::prompt::is_suspended_reason(Some(&result.finish_reason)) {
                (
                    AgentStatus::Suspended,
                    Some(result.message),
                    Some(result.finish_reason),
                )
            } else if hibernating
                && (cancel.is_cancelled() || result.finish_reason == FinishReason::Cancelled)
            {
                (
                    AgentStatus::Suspended,
                    Some(result.message),
                    Some(FinishReason::Other(
                        crate::service::prompt::FINISH_SUSPENDED.into(),
                    )),
                )
            } else {
                let status = if cancel.is_cancelled()
                    || result.finish_reason == FinishReason::Cancelled
                    || result.finish_reason.is_guard_stop()
                {
                    AgentStatus::Stopped
                } else {
                    AgentStatus::Completed
                };
                (status, Some(result.message), Some(result.finish_reason))
            }
        }
        Err(error) if cancel.is_cancelled() => {
            if hibernating {
                tracing::debug!(agent_id = %agent_id, %error, "子代理已休眠保存");
                (
                    AgentStatus::Suspended,
                    None,
                    Some(FinishReason::Other(
                        crate::service::prompt::FINISH_SUSPENDED.into(),
                    )),
                )
            } else {
                tracing::debug!(agent_id = %agent_id, %error, "子代理已取消");
                (AgentStatus::Stopped, None, Some(FinishReason::Cancelled))
            }
        }
        Err(error) => {
            // 父会话只看到 failed 状态时看不出原因，所以失败消息和日志都要留下。
            tracing::warn!(agent_id = %agent_id, %error, "子代理提示失败");
            (
                AgentStatus::Failed,
                Some(Message::assistant_text(format!(
                    "Subagent prompt failed: {error}"
                ))),
                None,
            )
        }
    };
    // 上游挂起或休眠不交付失败报告；显式用户取消优先，否则按需托管给自动恢复监督器。
    if status == AgentStatus::Suspended {
        let should_keep_suspended = !user_cancelled && (!cancel.is_cancelled() || hibernating);
        if should_keep_suspended {
            let text = message.as_ref().map(Message::text).unwrap_or_default();
            let trimmed = text.trim();
            let last_message = (!trimmed.is_empty()).then(|| preview_text(trimmed, 240).0);

            let mut final_suspend_reason = inner
                .hibernate_reason(&agent_id)
                .or_else(|| suspend_meta.as_ref().map(|meta| meta.reason));
            let mut auto_recovering = false;
            let mut retry_at_ms = None;
            // 审查的恢复单位是父计划检查点，不能由子代理监督器单独续跑。
            if reviewing {
                *inner.runtime(&parent_id).await.pending_suspend.lock() = suspend_meta.clone();
            }

            if !reviewing
                && !hibernating
                && !cancel.is_cancelled()
                && let Some(meta) = suspend_meta.as_ref()
                && matches!(
                    meta.reason,
                    moc_protocol::methods::SuspendReasonKind::RateLimited
                        | moc_protocol::methods::SuspendReasonKind::TransientUpstream
                )
                && meta.max_attempts > 1
                && meta.auto_resume_window_secs > 0
            {
                let enqueued = inner.supervisor.maybe_enqueue(
                    &inner,
                    super::supervisor::EnqueueRecovery {
                        agent_id: agent_id.clone(),
                        parent_id: parent_id.clone(),
                        rate_key: meta.rate_key.clone(),
                        capabilities: capabilities.clone(),
                        suspend_reason: meta.reason,
                        detail: meta.detail.clone(),
                        retry_after: meta.retry_after,
                        max_backoff_secs: meta.max_backoff_secs,
                        max_concurrency: meta.max_concurrency,
                        auto_resume_window_secs: meta.auto_resume_window_secs,
                    },
                );
                if let Some(next_at) = enqueued {
                    auto_recovering = true;
                    retry_at_ms = Some(next_at);
                } else {
                    // 安全阀已触发（超过恢复窗口或配额/鉴权熔断）：立即升级为人工挂起。
                    final_suspend_reason =
                        Some(moc_protocol::methods::SuspendReasonKind::Escalated);
                    let _ = inner
                        .sessions
                        .append(
                            &agent_id,
                            crate::session::entries::EntryPayload::SessionSuspend {
                                reason: moc_protocol::methods::SuspendReasonKind::Escalated,
                                detail: meta.detail.clone(),
                                terminated_jobs: Vec::new(),
                            },
                        )
                        .await;
                }
            }

            let notify = {
                let mut registry = inner.agents.lock().await;
                let Some(runtime) = registry.items.get_mut(&agent_id) else {
                    return false;
                };
                if runtime.user_cancelled {
                    None
                } else {
                    runtime.info.status = AgentStatus::Suspended;
                    runtime.info.suspend_reason = final_suspend_reason;
                    runtime.info.auto_recovering = auto_recovering;
                    runtime.info.retry_at_ms = retry_at_ms;
                    runtime.info.updated_at_ms = now_ms();
                    runtime.info.last_message = last_message.clone();
                    runtime.message = message.clone();
                    runtime.finish_reason = finish_reason.clone();
                    runtime.active_tools.clear();
                    Some(Arc::clone(&runtime.notify))
                }
            };
            if let Some(notify) = notify {
                // `wait_agent` 在 `auto_recovering == true` 时映射为 `Queued`，继续等待。
                notify.notify_waiters();
                inner.publish_session_update(
                    &parent_id,
                    None,
                    SessionUpdate::AgentStatusChanged {
                        agent_id,
                        status: AgentStatus::Suspended,
                        last_message,
                        suspend_reason: final_suspend_reason,
                        auto_recovering,
                        retry_at_ms,
                    },
                );
                return false;
            }
        }
        inner.supervisor.remove(&agent_id);
        status = AgentStatus::Stopped;
        finish_reason = Some(FinishReason::Cancelled);
        // 提示层可能已经写入 Suspended，用户取消在收尾间隙到达时必须覆盖，否则重启会误恢复。
        if let Err(error) = inner
            .sessions
            .append_message(
                &agent_id,
                Message {
                    role: moc_llm::Role::Custom,
                    content: Vec::new().into(),
                },
                None,
                Some(FinishReason::Cancelled),
            )
            .await
        {
            tracing::warn!(%agent_id, %error, "持久化子代理取消终态失败");
        }
    }
    inner.supervisor.clear_episode(&agent_id);
    let finish_for_event = finish_reason.clone();
    let changes = recorded_changes(&record).await;
    let (message, last_message, meta, notify, notice, persisted_yield) = {
        let mut registry = inner.agents.lock().await;
        let Some(runtime) = registry.items.get_mut(&agent_id) else {
            return false;
        };
        // `yield` 报告是子代理自己交付的最终结果，会覆盖模型最后一条正文；
        // 结构化结果留在 runtime 里给 wait 查询，并同步持久化至子会话日志以跨重启保真。
        let yielded = runtime.yielded.take();
        if let Some(yielded) = &yielded {
            runtime.structured = yielded.result.clone();
        }
        let persisted_yield = yielded
            .as_ref()
            .map(|y| (y.report.clone(), y.result.clone()));
        let mut message = yielded
            .map(|yielded| Message::assistant_text(yielded.report))
            .or(message);
        let (last_message, notice) =
            prepare_result(&mut message, &changes, runtime.awaited || swarm);
        runtime.info.last_message = last_message.clone();
        runtime.message = message.clone();
        runtime.finish_reason = finish_reason;
        let meta = moc_protocol::methods::AgentResultMeta {
            agent_id: agent_id.clone(),
            title: runtime.info.title.clone(),
            status,
            sidekick_status: runtime
                .structured
                .as_ref()
                .filter(|_| super::roles::is_sidekick(runtime.info.preset.as_deref()))
                .and_then(|value| value.get("status")?.as_str())
                .map(str::to_owned),
        };
        let notify = Arc::clone(&runtime.notify);
        (message, last_message, meta, notify, notice, persisted_yield)
    };
    if let Some((report, structured)) = persisted_yield
        && let Err(error) = inner
            .sessions
            .append(
                &agent_id,
                crate::session::entries::EntryPayload::AgentYield {
                    report,
                    result: structured,
                    changes: changes.lines().skip(1).map(str::to_owned).collect(),
                },
            )
            .await
    {
        tracing::warn!(%agent_id, %error, "持久化子代理 yield 交付物失败");
    }
    // 阻塞中的 `sidekick` 调用已把报告放在工具结果里，完成通知不再重复投递。
    if !swarm
        && let Some(notice) = notice
        && let Err(error) =
            deliver_result(&inner, &parent_id, meta, message.as_ref(), &notice).await
    {
        tracing::error!(agent_id, %error, "子代理结果投递失败");
    }
    // 先提交报告与模型提醒，再公开终态；wait_agent 返回时结果已经可读取。
    // 已被蜂群淘汰的成员在收尾窗口内保持 `Archived`，不再被覆盖为 `Stopped`/`Failed`。
    let final_status = {
        let mut registry = inner.agents.lock().await;
        let mut final_status = status;
        if let Some(runtime) = registry.items.get_mut(&agent_id) {
            if runtime.retired {
                final_status = AgentStatus::Archived;
            }
            runtime.info.status = final_status;
            runtime.info.suspend_reason = None;
            runtime.info.auto_recovering = false;
            runtime.info.retry_at_ms = None;
            runtime.info.updated_at_ms = now_ms();
            runtime.active_tools.clear();
        }
        prune_terminal_agents(&mut registry);
        final_status
    };
    notify.notify_waiters();
    inner.publish_session_update(
        &parent_id,
        None,
        SessionUpdate::AgentStatusChanged {
            agent_id: agent_id.clone(),
            status: final_status,
            last_message,
            suspend_reason: None,
            auto_recovering: false,
            retry_at_ms: None,
        },
    );
    if !reviewing
        && let Ok(parent) = parent_snapshot(&inner, &parent_id).await
        && let Some(host) =
            crate::service::plugin_events::host_for(&inner, Path::new(&parent.session.cwd)).await
    {
        let context = crate::service::plugin_events::context(
            &parent_id,
            &parent.session.cwd,
            parent.engine,
            crate::service::mode::Mode::effective(parent.plan_active, None),
            parent.permission,
            &parent.model,
            parent.session.is_subagent(),
        );
        if let Ok(agent) = current_info(&inner, &agent_id).await {
            crate::service::plugin_events::agent_finished(
                &host,
                &context,
                &agent,
                finish_for_event.as_ref(),
            )
            .await;
        }
    }
    true
}

/// 原始协议保留完整结果，统一对话视图只展示真实操作。
async fn deliver_result(
    inner: &CoreInner,
    parent_id: &str,
    meta: moc_protocol::methods::AgentResultMeta,
    message: Option<&Message>,
    notice_suffix: &str,
) -> Result<(), CoreError> {
    let agent_id = meta.agent_id.as_str();
    let label = match meta.status {
        AgentStatus::Completed => "completed",
        AgentStatus::Stopped => "stopped",
        AgentStatus::Failed => "failed",
        _ => return Ok(()),
    };
    // 回退孤儿的收尾通知不进父会话 notice 队列：它在 transcript 里的痕迹已被
    // 截断，"已停止"通知只会成为指向死时间线的噪音。
    if inner
        .sessions
        .orphan_marks(parent_id)
        .await
        .contains(agent_id)
    {
        return Ok(());
    }
    let parent = inner.sessions.get(parent_id).await?;
    let notice = format!(
        "Subagent \"{}\" ({agent_id}) {label}{notice_suffix}",
        meta.title
    );
    let body = message.map_or_else(String::new, Message::text);
    let entry = inner
        .sessions
        .append(
            parent_id,
            crate::session::entries::EntryPayload::AgentResult {
                meta: meta.clone(),
                report: body,
            },
        )
        .await?;
    // 异步 Fusion 交付走专用收回路径，不再给模型塞一份截断预览。
    {
        let mut state = parent.state.lock().await;
        if state.pending_sidekick.as_deref() != Some(agent_id) {
            state
                .notices
                .push(crate::session::state::SessionNotice::agent(
                    agent_id, notice,
                ));
        }
    }
    inner.publish_session_update(
        parent_id,
        None,
        SessionUpdate::AgentResult {
            entry_id: entry.id().to_owned(),
            at_ms: entry.at_ms(),
            meta,
            body: match entry {
                crate::session::entries::Entry::Message { message, .. } => message.text(),
                _ => unreachable!("结果载荷只生成消息条目"),
            },
        },
    );
    Ok(())
}

/// 群邮箱已持有预留和提示锁；统一走原生代理注册、用量、供应商门禁与终态持久化。
pub(crate) async fn activate_swarm(
    inner: Arc<CoreInner>,
    caps: ClientCapabilitySnapshot,
    session: &SessionInfo,
    text: String,
    swarm_wake: Option<moc_protocol::methods::SwarmWakeMeta>,
    retry: bool,
    lock: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), CoreError> {
    let cancel = inner.shutdown.child_token();
    activate_managed(
        inner,
        caps,
        session,
        text,
        cancel,
        Wakeup {
            swarm_wake,
            prompt_lock: Some(lock),
            retry,
            ..Default::default()
        },
    )
    .await
}

/// 内核托管的子代理仍走普通的任务队列、流式事件、提示锁与交付流程。
pub(super) async fn activate_managed(
    inner: Arc<CoreInner>,
    caps: ClientCapabilitySnapshot,
    session: &SessionInfo,
    text: String,
    cancel: CancellationToken,
    wakeup: Wakeup,
) -> Result<(), CoreError> {
    let parent = session
        .parent_session_id
        .clone()
        .ok_or_else(|| super::invalid("Missing agent parent"))?;
    let info = info_from_session(session, AgentStatus::Queued, None);
    prepare_agent(&inner, &info, cancel.clone()).await;
    inner.publish_session_update(&parent, None, SessionUpdate::AgentStarted { agent: info });
    activate(
        inner,
        caps,
        parent,
        session.id.clone(),
        text,
        cancel,
        wakeup,
    )
    .await
}

/// 失败/停止/挂起态的子代理不带新消息重跑一轮，重新绑定父会话的取消令牌。
pub(crate) async fn retry_wakeup(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    target: &SessionInfo,
    prompt_lock: tokio::sync::OwnedMutexGuard<()>,
    awaited: bool,
) -> Result<(), CoreError> {
    let cancel = child_cancel(&inner, &parent_id).await;
    inner.runtime(&target.id).await.wait_agent_finish().await;
    let info = info_from_session(target, AgentStatus::Queued, None);
    prepare_agent(&inner, &info, cancel.clone()).await;
    activate(
        inner,
        capabilities,
        parent_id,
        target.id.clone(),
        String::new(),
        cancel,
        Wakeup {
            agent: None,
            swarm_wake: None,
            prompt_lock: Some(prompt_lock),
            retry: true,
            emit_user: false,
            awaited,
            anchored: false,
            review: None,
        },
    )
    .await
}

/// 原地重试指定的直接子代理（`retry_agent` 工具与 `agent/retry` RPC 共用）。
///
/// 保留目标子代理的完整上下文与已完成工具结果；提示入口会在恢复模型或等待调用前，
/// 继续唤醒它的挂起后代。先登记父令牌，再启动后代，保证停止操作仍可级联。
pub(crate) async fn retry_agent(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    agent_id: String,
    from_tool: bool,
) -> Result<moc_protocol::methods::AgentInfo, CoreError> {
    let agent_id = super::validate_text(&agent_id, "agent_id")?;
    let peers = super::roster::peers(&inner, &parent_id).await?;
    let child = peers
        .children
        .iter()
        .find(|entry| entry.session.id == agent_id)
        .ok_or_else(|| super::invalid(format!("target `{agent_id}` is not a direct child")))?;
    if crate::swarm::is_member(&child.session) {
        return Err(super::invalid("Use swarm/control to manage swarm members."));
    }
    if super::roles::is_sidekick(child.session.agent_preset.as_deref()) {
        return Err(super::invalid(if from_tool {
            "Address the sidekick through the sidekick tool with mode=\"retry\".".to_owned()
        } else {
            moc_i18n::t!("core.err.fusion_control").into_owned()
        }));
    }
    let is_auto_recovering = {
        let registry = inner.agents.lock().await;
        registry
            .items
            .get(&agent_id)
            .is_some_and(|runtime| runtime.info.auto_recovering)
    };
    if is_auto_recovering {
        if from_tool {
            return Err(CoreError::Session(
                "Subagent is automatically recovering from upstream rate limiting; keep waiting with wait_agent instead of retrying or respawning."
                    .into(),
            ));
        }
        inner.supervisor.remove(&agent_id);
    }
    if super::live(child.status) {
        return Err(CoreError::Session(
            "target subagent is already running".into(),
        ));
    }
    // 人类显式重试时解除该供应商的配额/鉴权熔断并清空恢复周期，允许立即探活。
    if !from_tool {
        inner.supervisor.remove(&agent_id);
        if let Some(key) = inner.recovery_key(&child.session.cwd, &child.session.model) {
            inner
                .provider_gate(&key.provider_id)
                .clear_recovery_block(&key.scope);
        }
    }
    // 是否可重试看 transcript 正向标记，不依赖可能已清空的内存注册表（跨重启仍准确）。
    let entries = inner.sessions.read_entries(&child.session.id).await?;
    if crate::service::prompt::turn_completed(&entries) {
        return Err(CoreError::Session(
            "target subagent's last turn already completed; use message_agent to send a follow-up instead"
                .into(),
        ));
    }

    let record = inner.sessions.get(&child.session.id).await?;
    let prompt_lock = record.try_prompt_lock().map_err(|_| {
        CoreError::Session("target subagent is still finishing; try again shortly".into())
    })?;
    retry_wakeup(
        Arc::clone(&inner),
        capabilities,
        parent_id,
        &child.session,
        prompt_lock,
        false,
    )
    .await?;
    current_info(&inner, &child.session.id).await
}

/// 恢复普通子代理。Fusion 执行侧由根回合按当前模型和权限单独恢复。
///
/// 挂起的子代理先启动，再由自己的提示入口恢复后代；其取消令牌已重新挂到父节点，
/// 因而跨进程恢复也保留完整的取消关系。批量恢复时自动为对应供应商开启错峰发射节拍。
pub(crate) async fn resume_suspended_descendants(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    root_id: String,
) -> Result<Vec<moc_protocol::methods::AgentInfo>, CoreError> {
    let sessions = inner.sessions.descendant_summaries(&root_id).await?;
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let registry_statuses: std::collections::HashMap<String, AgentStatus> = {
        let registry = inner.agents.lock().await;
        registry
            .items
            .iter()
            .map(|(id, runtime)| (id.clone(), runtime.info.status))
            .collect()
    };
    // 按 parent_session_id 建索引，只遍历 root_id 的非孤儿子树。
    let mut by_parent: std::collections::HashMap<String, Vec<(SessionInfo, AgentStatus)>> =
        std::collections::HashMap::new();
    for summary in sessions
        .into_iter()
        .filter(|s| !s.retired_actor && !crate::swarm::is_member(&s.info))
    {
        let Some(parent_id) = summary.info.parent_session_id.clone() else {
            continue;
        };
        let status = registry_statuses
            .get(&summary.info.id)
            .copied()
            .unwrap_or_else(|| {
                super::roster::persisted_status_with_reason(
                    summary.last_finish_reason.as_ref(),
                    summary.suspend_reason,
                    summary.has_message,
                )
                .0
            });
        by_parent
            .entry(parent_id)
            .or_default()
            .push((summary.info, status));
    }

    let mut targets: Vec<(String, SessionInfo)> = Vec::new();
    let mut pending = vec![root_id];
    while let Some(parent_id) = pending.pop() {
        let Some(children) = by_parent.remove(&parent_id) else {
            continue;
        };
        let orphans = inner.sessions.orphan_marks(&parent_id).await;
        for (session, status) in children {
            if orphans.contains(&session.id)
                || status == AgentStatus::Stopped
                || session.agent_preset.as_deref() == Some(super::preset::PLAN_REVIEWER)
                || super::roles::is_sidekick(session.agent_preset.as_deref())
            {
                continue;
            }
            if status != AgentStatus::Suspended {
                pending.push(session.id);
                continue;
            }
            targets.push((parent_id.clone(), session));
        }
    }

    // 批量唤醒时为相关供应商开启短期错峰节拍，同时解除用户显式恢复前的配额熔断。
    if !targets.is_empty() {
        let burst = targets.len() > 1;
        let mut touched_scopes = std::collections::HashSet::new();
        for (_, session) in &targets {
            inner.supervisor.remove(&session.id);
            if let Some(key) = inner.recovery_key(&session.cwd, &session.model)
                && touched_scopes.insert(key.clone())
            {
                let gate = inner.provider_gate(&key.provider_id);
                gate.clear_recovery_block(&key.scope);
                if burst {
                    gate.enable_burst_pacing(&key.scope, std::time::Duration::from_secs(10));
                }
            }
        }
    }

    let mut resumed = Vec::new();
    for (parent_id, session) in targets {
        let record = inner.sessions.get(&session.id).await?;
        let prompt_lock = record.try_prompt_lock()?;
        retry_wakeup(
            Arc::clone(&inner),
            capabilities.clone(),
            parent_id,
            &session,
            prompt_lock,
            false,
        )
        .await?;
        resumed.push(current_info(&inner, &session.id).await?);
    }
    Ok(resumed)
}

/// 统计 `root_id` 子树中处于人工可恢复 `Suspended` 状态（非自动恢复、非孤儿、非已退役编排角色）的子代理数及首个挂起原因。
pub(crate) async fn count_recoverable_descendants(
    inner: &CoreInner,
    root_id: &str,
    unified: bool,
) -> (u32, bool, Option<moc_protocol::methods::SuspendReasonKind>) {
    let Ok(sessions) = inner.sessions.descendant_summaries(root_id).await else {
        return (0, false, None);
    };
    let registry = inner.agents.lock().await;
    let mut by_parent: std::collections::HashMap<
        String,
        Vec<(
            SessionInfo,
            AgentStatus,
            Option<moc_protocol::methods::SuspendReasonKind>,
            bool,
        )>,
    > = std::collections::HashMap::new();
    for summary in sessions
        .into_iter()
        .filter(|s| !s.retired_actor && !crate::swarm::is_member(&s.info))
    {
        let Some(parent_id) = summary.info.parent_session_id.clone() else {
            continue;
        };
        let (status, reason, auto_recovering) = registry
            .items
            .get(&summary.info.id)
            .map(|runtime| {
                (
                    runtime.info.status,
                    runtime.info.suspend_reason,
                    runtime.info.auto_recovering,
                )
            })
            .unwrap_or_else(|| {
                let (status, reason) = super::roster::persisted_status_with_reason(
                    summary.last_finish_reason.as_ref(),
                    summary.suspend_reason,
                    summary.has_message,
                );
                (status, reason, false)
            });
        by_parent.entry(parent_id).or_default().push((
            summary.info,
            status,
            reason,
            auto_recovering,
        ));
    }
    drop(registry);

    let mut count = 0u32;
    let mut partner_suspended = false;
    let partner = match inner.sessions.get(root_id).await {
        Ok(record) => record.state.lock().await.pending_sidekick.clone(),
        Err(_) => None,
    };
    let mut first_reason = None;
    let mut pending = vec![root_id.to_owned()];
    while let Some(parent_id) = pending.pop() {
        let Some(children) = by_parent.remove(&parent_id) else {
            continue;
        };
        let orphans = inner.sessions.orphan_marks(&parent_id).await;
        for (session, status, reason, auto_recovering) in children {
            if session.agent_preset.as_deref() == Some(super::preset::PLAN_REVIEWER) {
                continue;
            }
            if super::roles::is_sidekick(session.agent_preset.as_deref())
                && partner.as_deref() != Some(session.id.as_str())
            {
                continue;
            }
            if orphans.contains(&session.id) || status == AgentStatus::Stopped {
                continue;
            }
            if status == AgentStatus::Suspended && !auto_recovering {
                if unified && super::roles::is_sidekick(session.agent_preset.as_deref()) {
                    partner_suspended = true;
                } else {
                    count = count.saturating_add(1);
                }
                if first_reason.is_none() {
                    first_reason = reason;
                }
            } else {
                pending.push(session.id);
            }
        }
    }
    (count, partner_suspended, first_reason)
}
