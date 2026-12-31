use super::AgentProgressState;
use super::AgentToolActivity;
mod launch;
use super::parent_snapshot;
use super::preview_text;
use super::prune_terminal_agents;
use super::result::{prepare_result, recorded_changes};
use super::roster::current_info;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::SessionRuntime;
use crate::service::export::redact;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::SessionRecord;
use crate::session::store::now_ms;
pub(crate) use launch::{ChildPrompt, before_reask, run_direct};
pub(super) use launch::{Turn, launch};
use moc_llm::FinishReason;
use moc_llm::Message;
use moc_protocol::RpcError;
use moc_protocol::methods::{AgentProgressEvent, AgentStatus, SessionInfo, SessionUpdate};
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

/// 在搭档启动前写入本次委派的回退锚点。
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

async fn finish(
    inner: Arc<CoreInner>,
    op: &crate::service::operation::OperationContext,
    parent_id: String,
    record: Arc<SessionRecord>,
    result: Result<moc_protocol::methods::PromptResult, RpcError>,
) -> bool {
    let agent_id = op.session_id.clone();
    let operation_id = op.operation_id.as_str();
    let cancel = &op.cancel;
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
    if inner
        .agents
        .lock()
        .await
        .items
        .get(&agent_id)
        .is_none_or(|r| r.operation_id != operation_id)
    {
        return false;
    }
    let suspend_meta = inner.runtime(&agent_id).await.pending_suspend.lock().take();
    let reviewing = agent_id.starts_with(crate::ids::REVIEW_PREFIX);
    let managed = reviewing
        || super::managed::managed(record.state.lock().await.session.agent_preset.as_deref());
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
            if managed {
                *inner.runtime(&parent_id).await.pending_suspend.lock() = suspend_meta.clone();
            }

            if !managed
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
                        operation_id: operation_id.to_owned(),
                        agent_id: agent_id.clone(),
                        parent_id: parent_id.clone(),
                        rate_key: meta.rate_key.clone(),
                        capabilities: op.capabilities.clone(),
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
                if runtime.operation_id != operation_id {
                    return false;
                }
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
                if !auto_recovering {
                    inner.supervisor.remove(&agent_id);
                }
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
    let sealed_changes = if status == AgentStatus::Completed {
        record
            .state
            .lock()
            .await
            .last_yield
            .as_ref()
            .map(|y| super::result::change_summary(&y.changes))
    } else {
        None
    };
    let changes = match sealed_changes {
        Some(changes) => changes,
        None => recorded_changes(&record).await,
    };
    let (message, last_message, meta, notify, notice) = {
        let mut registry = inner.agents.lock().await;
        let Some(runtime) = registry.items.get_mut(&agent_id) else {
            return false;
        };
        // `yield` 报告是子代理自己交付的最终结果，会覆盖模型最后一条正文；
        // 结构化结果留在 runtime 里给 wait 查询，并同步持久化至子会话日志以跨重启保真。
        let yielded = runtime
            .yielded
            .take()
            .filter(|_| status == AgentStatus::Completed);
        if let Some(yielded) = &yielded {
            runtime.structured = yielded.result.clone();
        }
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
        (message, last_message, meta, notify, notice)
    };
    // 正常交付已随提示写入子日志。父暂不可写时保留待投递标记，不重跑子提示。
    if status == AgentStatus::Completed {
        if let Err(error) = super::delivery::deliver(&inner, &parent_id, &record).await {
            tracing::warn!(%agent_id, %error, "子报告保留，等待父会话恢复可写");
            if let Ok(parent) = inner.sessions.get(&parent_id).await {
                parent.delivery_pending.store(true, Ordering::Release);
            }
        }
    } else if !swarm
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
pub(crate) enum SwarmTurn {
    Wake {
        text: String,
        meta: Option<moc_protocol::SwarmWakeMeta>,
    },
    Retry(crate::service::operation::Recovery),
}

pub(crate) async fn activate_swarm(
    inner: Arc<CoreInner>,
    caps: ClientCapabilitySnapshot,
    session: &SessionInfo,
    lock: tokio::sync::OwnedMutexGuard<()>,
    turn: SwarmTurn,
) -> Result<(), CoreError> {
    launch(inner, caps, session, Some(lock), Turn::Swarm(turn)).await
}

/// 失败/停止/挂起态的子代理不带新消息重跑一轮，重新绑定父会话的取消令牌。
pub(crate) async fn retry_wakeup(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    target: &SessionInfo,
    prompt_lock: tokio::sync::OwnedMutexGuard<()>,
    awaited: bool,
    recovery: crate::service::operation::Recovery,
) -> Result<(), CoreError> {
    if target.parent_session_id.as_deref() != Some(&parent_id) {
        return Err(super::invalid("Not a direct child"));
    }
    launch(
        inner,
        capabilities,
        target,
        Some(prompt_lock),
        Turn::Retry { awaited, recovery },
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
    if is_auto_recovering && from_tool {
        return Err(CoreError::Session(
                "Subagent is automatically recovering from upstream rate limiting; keep waiting with wait_agent instead of retrying or respawning."
                    .into(),
            ));
    }
    if super::live(child.status) {
        return Err(CoreError::Session(
            "target subagent is already running".into(),
        ));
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
        if from_tool {
            crate::service::operation::Recovery::Internal
        } else {
            crate::service::operation::Recovery::manual()
        },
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
    recovery: &crate::service::operation::Recovery,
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
                || super::managed::managed(session.agent_preset.as_deref())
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

    let burst = targets.len() > 1;
    let mut resumed = Vec::new();
    for (parent_id, session) in targets {
        let record = inner.sessions.get(&session.id).await?;
        let prompt_lock = record.try_prompt_lock()?;
        if !matches!(recovery, crate::service::operation::Recovery::Manual { .. })
            && inner
                .agents
                .lock()
                .await
                .items
                .get(&session.id)
                .is_some_and(|r| r.info.auto_recovering)
        {
            continue;
        }
        retry_wakeup(
            Arc::clone(&inner),
            capabilities.clone(),
            parent_id,
            &session,
            prompt_lock,
            false,
            recovery.for_children(burst),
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
            if session.agent_preset.as_deref() == Some(super::preset::PLAN_REVIEWER)
                || super::managed::managed(session.agent_preset.as_deref())
            {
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
