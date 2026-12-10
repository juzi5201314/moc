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
use super::workflow_scope;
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
    AgentProgressEvent, AgentStatus, InputPart, OperationKind, PromptParams, SessionInfo,
    SessionUpdate,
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
    if let Some(runtime) = inner.agents.lock().await.items.get_mut(session_id) {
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
    if let Some(runtime) = inner.agents.lock().await.items.get_mut(session_id)
        && let Some(activity) = runtime.active_tools.remove(call_id)
    {
        runtime.last_progress = Some(AgentProgressState {
            event: AgentProgressEvent::ToolFinished,
            summary: activity.summary,
            at: Instant::now(),
        });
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
            prompt_lock,
            retry,
            emit_user,
        } = wakeup;
        let record = inner.sessions.get(&agent_id).await?;
        let session = record.state.lock().await.session.clone();
        workflow_scope::actor_run(&inner, &session).await?;
        let op_guard = inner
            .operations
            .try_admit_main_with_cancel(
                agent_id.clone(),
                if retry {
                    OperationKind::Retry
                } else {
                    OperationKind::Prompt
                },
                cancel.clone(),
                &inner.shutdown,
            )
            .map_err(|_| CoreError::Session(moc_i18n::t!("core.err.session_busy").into_owned()))?;
        // 锁被占说明该会话还有提示没结束，唤醒只能放弃（调用方据此改走收件箱）。
        let prompt_lock = match prompt_lock {
            Some(lock) => lock,
            None => record.try_prompt_lock()?,
        };
        {
            let mut registry = inner.agents.lock().await;
            let runtime = registry
                .items
                .get_mut(&agent_id)
                .ok_or_else(|| CoreError::Session(format!("SESSION_NOT_FOUND: {agent_id}")))?;
            runtime.info.status = AgentStatus::Running;
            runtime.info.updated_at_ms = now_ms();
        }
        inner.publish_session_update(
            &parent_id,
            None,
            SessionUpdate::AgentStatusChanged {
                agent_id: agent_id.clone(),
                status: AgentStatus::Running,
                last_message: None,
            },
        );
        let child_hub = inner.session_hub(&agent_id);
        let child_op = OperationContext::new(
            op_guard.operation_id.clone(),
            agent_id.clone(),
            cancel.clone(),
            capabilities,
            child_hub,
        );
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
            let _finishing = AgentFinishGuard(runtime);
            let result = crate::service::prompt::run_prompt_with_lock(
                Arc::clone(&task_inner),
                child_op,
                op_guard,
                PromptParams {
                    session_id: agent_id.clone(),
                    // retry 唤醒不带新输入；剪尾重放由 run_prompt_locked 负责。
                    input: if retry {
                        Vec::new()
                    } else {
                        vec![InputPart::Text { text: task }]
                    },
                    mode: None,
                    agent_message: agent,
                    goal_round: None,
                    max_turns: None,
                },
                Arc::clone(&record),
                prompt_lock,
                if retry {
                    PromptRun::Retry
                } else if emit_user {
                    PromptRun::AgentUserWake
                } else {
                    PromptRun::Normal
                },
            )
            .await;
            finish(task_inner, parent_id, agent_id, record, cancel, result).await;
        });
        Ok(())
    })
}

async fn finish(
    inner: Arc<CoreInner>,
    parent_id: String,
    agent_id: String,
    record: Arc<SessionRecord>,
    cancel: CancellationToken,
    result: Result<moc_protocol::methods::PromptResult, RpcError>,
) {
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
    let (mut status, message, mut finish_reason) = match result {
        Ok(result) => {
            if crate::service::prompt::is_suspended_reason(Some(&result.finish_reason)) {
                (
                    AgentStatus::Suspended,
                    Some(result.message),
                    Some(result.finish_reason),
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
            tracing::debug!(agent_id = %agent_id, %error, "子代理已取消");
            (AgentStatus::Stopped, None, Some(FinishReason::Cancelled))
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
    // 上游挂起不交付失败报告；状态提交与 stop 共用注册表锁，用户取消优先。
    if status == AgentStatus::Suspended {
        {
            let mut registry = inner.agents.lock().await;
            let Some(runtime) = registry.items.get_mut(&agent_id) else {
                return;
            };
            if !cancel.is_cancelled() {
                let text = message.as_ref().map(Message::text).unwrap_or_default();
                let trimmed = text.trim();
                let last_message = (!trimmed.is_empty()).then(|| preview_text(trimmed, 240).0);
                runtime.info.status = AgentStatus::Suspended;
                runtime.info.updated_at_ms = now_ms();
                runtime.info.last_message = last_message.clone();
                runtime.message = message;
                runtime.finish_reason = finish_reason;
                runtime.active_tools.clear();
                let notify = Arc::clone(&runtime.notify);
                notify.notify_waiters();
                inner.publish_session_update(
                    &parent_id,
                    None,
                    SessionUpdate::AgentStatusChanged {
                        agent_id,
                        status: AgentStatus::Suspended,
                        last_message,
                    },
                );
                return;
            }
        }
        status = AgentStatus::Stopped;
        finish_reason = Some(FinishReason::Cancelled);
        // 提示层可能已经落盘 Suspended，取消在收尾间隙到达时必须覆盖，否则重启会误恢复。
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
    let finish_for_event = finish_reason.clone();
    let changes = recorded_changes(&record).await;
    let (message, last_message, title, notify, notice) = {
        let mut registry = inner.agents.lock().await;
        let Some(runtime) = registry.items.get_mut(&agent_id) else {
            return;
        };
        // `yield` 报告是子代理自己交付的最终结果，会覆盖模型最后一条正文；
        // 结构化结果留在 runtime 里给 wait 查询。
        let yielded = runtime.yielded.take();
        if let Some(yielded) = &yielded {
            runtime.structured = yielded.result.clone();
        }
        let mut message = yielded
            .map(|yielded| Message::assistant_text(yielded.report))
            .or(message);
        let (last_message, notice) = prepare_result(&mut message, &changes, runtime.awaited);
        runtime.info.last_message = last_message.clone();
        runtime.message = message.clone();
        runtime.finish_reason = finish_reason;
        let title = runtime.info.title.clone();
        let notify = Arc::clone(&runtime.notify);
        (message, last_message, title, notify, notice)
    };
    // 阻塞中的 `sidekick` 调用已把报告放在工具结果里，完成通知不再重复投递。
    if let Some(notice) = notice
        && let Err(error) = deliver_result(
            &inner,
            &parent_id,
            &agent_id,
            &title,
            status,
            message.as_ref(),
            &notice,
        )
        .await
    {
        tracing::error!(agent_id, %error, "子代理结果投递失败");
    }
    // 先提交报告与模型提醒，再公开终态；wait_agent 返回时结果已经可读取。
    {
        let mut registry = inner.agents.lock().await;
        if let Some(runtime) = registry.items.get_mut(&agent_id) {
            runtime.info.status = status;
            runtime.info.updated_at_ms = now_ms();
            runtime.active_tools.clear();
        }
        prune_terminal_agents(&mut registry);
    }
    notify.notify_waiters();
    inner.publish_session_update(
        &parent_id,
        None,
        SessionUpdate::AgentStatusChanged {
            agent_id: agent_id.clone(),
            status,
            last_message,
        },
    );
    if let Ok(parent) = parent_snapshot(&inner, &parent_id).await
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
}

/// 保存完整展示结果并推送卡片；模型接收独立截断的报告和文件清单预览。
async fn deliver_result(
    inner: &CoreInner,
    parent_id: &str,
    agent_id: &str,
    title: &str,
    status: AgentStatus,
    message: Option<&Message>,
    notice_suffix: &str,
) -> Result<(), CoreError> {
    let label = match status {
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
    let notice = format!("Subagent \"{title}\" ({agent_id}) {label}{notice_suffix}");
    let body = message.map_or_else(String::new, Message::text);
    let meta = moc_protocol::methods::AgentResultMeta {
        agent_id: agent_id.to_owned(),
        title: title.to_owned(),
        status,
    };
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
    parent
        .state
        .lock()
        .await
        .notices
        .push(crate::session::state::SessionNotice::new(notice));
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

/// 失败/停止/挂起态的子代理不带新消息重跑一轮。
///
/// 与 `deliver` 的唤醒路径同构：重建注册表条目（收件箱重开、cancel 重新挂
/// 父令牌），预占的提示锁转交给 `activate`；`retry = true` 让
/// `run_prompt_locked` 走剪尾+重放分支而不是追加输入。
pub(crate) async fn retry_wakeup(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    parent_id: String,
    target: &SessionInfo,
    prompt_lock: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), CoreError> {
    inner.runtime(&target.id).await.wait_agent_finish().await;
    let info = info_from_session(target, AgentStatus::Queued);
    let cancel = child_cancel(&inner, &parent_id).await;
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
            prompt_lock: Some(prompt_lock),
            retry: true,
            emit_user: false,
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
    if from_tool && child.session.agent_preset.as_deref() == Some(super::preset::SIDEKICK_PRESET) {
        return Err(super::invalid(
            "Address the sidekick through the sidekick tool with mode=\"retry\".",
        ));
    }
    if workflow_scope::run_id(&inner, &child.session)
        .await?
        .is_some()
    {
        return Err(super::invalid(
            "workflow actors are controlled by their workflow run and cannot be retried directly",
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
    )
    .await?;
    current_info(&inner, &child.session.id).await
}

/// 恢复 `root_id` 子树中挂起的非孤儿代理（含 sidekick），跳过 workflow actor 子树。
///
/// 挂起的子代理先启动，再由自己的提示入口恢复后代；其取消令牌已重新挂到父节点，
/// 因而跨进程恢复也保留完整的取消关系。非挂起节点继续向下查找。
pub(crate) async fn resume_suspended_descendants(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    root_id: String,
) -> Result<Vec<moc_protocol::methods::AgentInfo>, CoreError> {
    let sessions = inner.sessions.known_with_finish_reasons().await?;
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
    for (session, last_finish_reason) in sessions {
        let Some(parent_id) = session.parent_session_id.clone() else {
            continue;
        };
        let status = registry_statuses
            .get(&session.id)
            .copied()
            .unwrap_or_else(|| super::roster::persisted_status(last_finish_reason.as_ref()));
        by_parent
            .entry(parent_id)
            .or_default()
            .push((session, status));
    }

    let mut resumed = Vec::new();
    let mut pending = vec![root_id];
    while let Some(parent_id) = pending.pop() {
        let Some(children) = by_parent.remove(&parent_id) else {
            continue;
        };
        let orphans = inner.sessions.orphan_marks(&parent_id).await;
        for (session, status) in children {
            if orphans.contains(&session.id)
                || status == AgentStatus::Stopped
                || workflow_scope::run_id(&inner, &session).await?.is_some()
            {
                continue;
            }
            if status != AgentStatus::Suspended {
                pending.push(session.id);
                continue;
            }
            let record = inner.sessions.get(&session.id).await?;
            let prompt_lock = record.try_prompt_lock()?;
            retry_wakeup(
                Arc::clone(&inner),
                capabilities.clone(),
                parent_id.clone(),
                &session,
                prompt_lock,
            )
            .await?;
            resumed.push(current_info(&inner, &session.id).await?);
        }
    }
    Ok(resumed)
}
