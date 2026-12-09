use super::AgentRegistry;
use super::WAIT_DEFAULT_WINDOW_SECS;
use super::WAIT_PROGRESS_INTERVAL;
use super::WaitProgress;
use super::WaitRow;
use super::WaitSnapshot;
use super::invalid;
use super::live;
use super::roster::peers;
use super::terminal;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::store::now_ms;
use moc_protocol::methods::AgentActivitySnapshot;
use moc_protocol::methods::AgentProgressSnapshot;
use moc_protocol::methods::AgentStatus;
use moc_protocol::methods::AgentWaitEntry;
use moc_protocol::methods::AgentWaitResult;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionUpdate;
use moc_protocol::methods::ToolProgressRow;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::futures::OwnedNotified;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// 在注册表锁内建立等待者并读取快照。
///
/// 完成路径先写终态、再 `notify_waiters`；这两步如果和这里的读取交错，等待者会错过
/// 唤醒并一直挂起（`notify_waiters` 不保存许可）。所以锁内先建等待者再读状态，无论怎么
/// 交错，结果都会是「立即返回终态」或「等待者已就绪」。
#[cfg(test)]
pub(super) fn wait_snapshot(registry: &AgentRegistry, targets: &[SessionInfo]) -> WaitSnapshot {
    let with_fallback: Vec<(SessionInfo, AgentStatus)> = targets
        .iter()
        .cloned()
        .map(|session| (session, AgentStatus::Idle))
        .collect();
    wait_snapshot_with_fallback(registry, &with_fallback)
}

fn wait_snapshot_with_fallback(
    registry: &AgentRegistry,
    targets: &[(SessionInfo, AgentStatus)],
) -> WaitSnapshot {
    let mut rows = Vec::with_capacity(targets.len());
    let mut watched = Vec::with_capacity(targets.len());
    let mut settled = false;
    let now = now_ms();
    let checkpoint_at = Instant::now();
    let elapsed_ms = |at| checkpoint_at.saturating_duration_since(at).as_millis() as u64;
    for (session, fallback_status) in targets {
        let Some(runtime) = registry.items.get(&session.id) else {
            // 进程重启后沿用落盘终态，挂起仍不是已完成结果。
            let status = *fallback_status;
            settled |= terminal(status);
            rows.push(WaitRow {
                entry: AgentWaitEntry {
                    id: session.id.clone(),
                    title: session.title.clone(),
                    status,
                    message: None,
                    finish_reason: None,
                    structured_result: None,
                    current_activity: Vec::new(),
                    last_progress: None,
                },
                elapsed_ms: 0,
                activity: None,
            });
            continue;
        };
        let info = &runtime.info;
        if terminal(info.status) {
            settled = true;
        } else if live(info.status) {
            watched.push(Box::pin(Arc::clone(&runtime.notify).notified_owned()));
        }
        rows.push(WaitRow {
            entry: AgentWaitEntry {
                id: info.id.clone(),
                title: info.title.clone(),
                status: info.status,
                message: runtime.message.clone(),
                finish_reason: runtime.finish_reason.clone(),
                structured_result: runtime.structured.clone(),
                current_activity: runtime
                    .active_tools
                    .values()
                    .map(|activity| AgentActivitySnapshot {
                        tool: activity.tool.clone(),
                        summary: activity.summary.clone(),
                        elapsed_ms: elapsed_ms(activity.started_at),
                    })
                    .collect(),
                last_progress: runtime.last_progress.as_ref().map(|progress| {
                    AgentProgressSnapshot {
                        event: progress.event,
                        summary: progress.summary.clone(),
                        age_ms: elapsed_ms(progress.at),
                    }
                }),
            },
            elapsed_ms: if live(info.status) {
                now.saturating_sub(info.updated_at_ms)
            } else {
                0
            },
            activity: live(info.status)
                .then(|| runtime.activity.clone())
                .flatten(),
        });
    }
    let all_suspended = !rows.is_empty()
        && !settled
        && watched.is_empty()
        && rows
            .iter()
            .all(|row| row.entry.status == AgentStatus::Suspended);
    WaitSnapshot {
        rows,
        watched,
        settled,
        all_suspended,
    }
}

/// 逐个轮询一组等待者，任一就绪即返回。
///
/// 等价于「select 全部 `Notified`」，避免为每个目标各起一个任务。
pub(super) async fn await_any(watchers: &mut [std::pin::Pin<Box<OwnedNotified>>]) {
    std::future::poll_fn(|context| {
        for watcher in watchers.iter_mut() {
            if watcher.as_mut().poll(context).is_ready() {
                return std::task::Poll::Ready(());
            }
        }
        std::task::Poll::Pending
    })
    .await
}

pub(super) async fn push_progress(progress: Option<&WaitProgress>, rows: &[WaitRow]) {
    let Some(progress) = progress else {
        return;
    };
    let rows = rows
        .iter()
        .map(|row| ToolProgressRow {
            agent_id: row.entry.id.clone(),
            title: row.entry.title.clone(),
            status: row.entry.status,
            elapsed_ms: row.elapsed_ms,
            activity: row.activity.clone(),
        })
        .collect();
    progress.op.emit(SessionUpdate::ToolProgress {
        prompt_id: progress.prompt_id.clone(),
        tool_call_id: progress.tool_call_id.clone(),
        rows,
    });
}

pub(super) fn wait_result(
    rows: Vec<WaitRow>,
    settled: bool,
    messages_pending: bool,
    timed_out: bool,
) -> AgentWaitResult {
    AgentWaitResult {
        agents: rows.into_iter().map(|row| row.entry).collect(),
        settled,
        messages_pending,
        timed_out,
    }
}

/// 等待目标集：显式 id 校验为直接子代理，省略则取全部运行中或挂起中的直接子代理。
pub(super) async fn resolve_wait_targets(
    inner: &CoreInner,
    session_id: &str,
    agent_ids: Option<Vec<String>>,
) -> Result<Vec<(SessionInfo, AgentStatus)>, CoreError> {
    let peers = peers(inner, session_id).await?;
    match agent_ids.filter(|ids| !ids.is_empty()) {
        Some(ids) => ids
            .iter()
            .map(|id| {
                peers
                    .children
                    .iter()
                    .find(|entry| entry.session.id == *id)
                    .map(|entry| (entry.session.clone(), entry.status))
                    .ok_or_else(|| invalid(format!("target `{id}` is not a direct child")))
            })
            .collect(),
        None => {
            let active_targets: Vec<(SessionInfo, AgentStatus)> = peers
                .children
                .iter()
                .filter(|entry| live(entry.status) || entry.status == AgentStatus::Suspended)
                .map(|entry| (entry.session.clone(), entry.status))
                .collect();
            if !active_targets.is_empty() {
                return Ok(active_targets);
            }
            // 子代理全都结束了：直接回报它们的终态。否则「刚 spawn 就 wait」这种很快
            // 结束的子代理会撞上空目标错误，而这恰恰是最常见的收集结果时机。
            if peers.children.is_empty() {
                return Err(invalid("no child agents to wait for"));
            }
            Ok(peers
                .children
                .iter()
                .map(|entry| (entry.session.clone(), entry.status))
                .collect())
        }
    }
}

/// `wait_checked` 的返回：区分常规就绪/超时与「全部等待目标已因上游挂起」。
pub(crate) enum WaitOutcome {
    Ready(AgentWaitResult),
    AllSuspended(AgentWaitResult),
}

/// `agent/wait`：等待任一子代理进入终态，或被消息唤醒，或窗口到期。
pub(crate) async fn wait(
    inner: &CoreInner,
    session_id: &str,
    agent_ids: Option<Vec<String>>,
    timeout_secs: Option<u64>,
    progress: Option<&WaitProgress>,
    cancel: &CancellationToken,
) -> Result<AgentWaitResult, CoreError> {
    match wait_checked(inner, session_id, agent_ids, timeout_secs, progress, cancel).await? {
        WaitOutcome::Ready(result) | WaitOutcome::AllSuspended(result) => Ok(result),
    }
}

/// 带「全部目标已挂起」识别的等待：供 `wait_agent` 工具与阻塞 `sidekick` 联动暂停父会话。
pub(crate) async fn wait_checked(
    inner: &CoreInner,
    session_id: &str,
    agent_ids: Option<Vec<String>>,
    timeout_secs: Option<u64>,
    progress: Option<&WaitProgress>,
    cancel: &CancellationToken,
) -> Result<WaitOutcome, CoreError> {
    let targets = resolve_wait_targets(inner, session_id, agent_ids).await?;
    let session_runtime = inner.runtime(session_id).await;
    let window = Duration::from_secs(timeout_secs.unwrap_or(WAIT_DEFAULT_WINDOW_SECS));
    let deadline = Instant::now() + window;
    // 首个 tick 立即就绪：先消费掉，进度节奏由下面的循环控制。
    let mut ticker = tokio::time::interval(WAIT_PROGRESS_INTERVAL);
    ticker.tick().await;
    let mut deadline_reached = false;
    loop {
        let WaitSnapshot {
            rows,
            mut watched,
            settled,
            all_suspended,
        } = {
            let registry = inner.agents.lock().await;
            wait_snapshot_with_fallback(&registry, &targets)
        };
        let (inbox_notified, inbox_pending) = {
            let inbox = session_runtime.agent_inbox.lock().await;
            (
                Arc::clone(&inbox.notify).notified_owned(),
                !inbox.messages.is_empty(),
            )
        };
        let (steering_notified, steering_pending) = {
            let steering = session_runtime.steering.lock().await;
            (
                Arc::clone(&steering.notify).notified_owned(),
                !steering.messages.is_empty(),
            )
        };
        let mut inbox_notified = std::pin::pin!(inbox_notified);
        let mut steering_notified = std::pin::pin!(steering_notified);
        let messages_pending = inbox_pending || steering_pending;
        // 每轮都推一次：既是最新进度行，也是返回前的最终快照。
        push_progress(progress, &rows).await;
        if settled || messages_pending || cancel.is_cancelled() {
            return Ok(WaitOutcome::Ready(wait_result(
                rows,
                settled,
                messages_pending,
                false,
            )));
        }
        if all_suspended {
            return Ok(WaitOutcome::AllSuspended(wait_result(
                rows, false, false, false,
            )));
        }
        if deadline_reached {
            return Ok(WaitOutcome::Ready(wait_result(rows, false, false, true)));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Ok(WaitOutcome::Ready(wait_result(rows, false, false, false)));
            }
            _ = tokio::time::sleep_until(deadline) => {
                // 重新读取快照，纳入窗口内发生的进展、终态和消息。
                deadline_reached = true;
            }
            _ = ticker.tick() => {}
            _ = await_any(&mut watched) => {}
            _ = inbox_notified.as_mut() => {}
            _ = steering_notified.as_mut() => {}
        }
    }
}

/// workflow driver 等待单个子 actor 结束当前回合：不受父会话收件箱/steering 消息
/// 或 `wait_agent` 180s 轮询窗口打断，只在目标进入终态、挂起或 run 取消时返回。
pub(crate) async fn wait_workflow_actor(
    inner: &CoreInner,
    session_id: &str,
    child_id: &str,
    cancel: &CancellationToken,
) -> Result<AgentWaitEntry, CoreError> {
    let targets = resolve_wait_targets(inner, session_id, Some(vec![child_id.to_owned()])).await?;
    loop {
        let WaitSnapshot {
            rows,
            mut watched,
            settled,
            all_suspended,
        } = {
            let registry = inner.agents.lock().await;
            wait_snapshot_with_fallback(&registry, &targets)
        };
        if settled || all_suspended || cancel.is_cancelled() {
            return rows
                .into_iter()
                .next()
                .map(|row| row.entry)
                .ok_or_else(|| invalid("actor session unreachable"));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let registry = inner.agents.lock().await;
                let snapshot = wait_snapshot_with_fallback(&registry, &targets);
                return snapshot
                    .rows
                    .into_iter()
                    .next()
                    .map(|row| row.entry)
                    .ok_or_else(|| invalid("actor session unreachable"));
            }
            _ = await_any(&mut watched) => {}
        }
    }
}
