use std::sync::Arc;

use moc_protocol::{BashParams, PromptMode, PromptParams, QueuePause, RpcError};
use tokio::sync::OwnedMutexGuard;

use super::{publish, task};
use crate::service::{
    CoreInner, bash,
    control::{self, SessionAction},
    operation::{ClientCapabilitySnapshot, OperationContext, OperationGuard},
    prompt::PromptRun,
};
use crate::session::{
    SessionRecord,
    queue::{Claim, Completed, QueueState},
};

type PromptLock = OwnedMutexGuard<()>;

/// 独立压缩没有用户输入锚点，不得接管其它任务留下的队列。
pub(crate) async fn begin_compact(record: &SessionRecord, op: &OperationContext) {
    let mut gate = record.lease_gate.lock().await;
    if !gate.fault
        && gate.current.is_none()
        && gate.disk.items.is_empty()
        && gate.disk.claim.is_none()
    {
        gate.completed = None;
        gate.compact = Some(op.operation_id.clone());
    }
}

pub(crate) async fn finish_compact(
    inner: &Arc<CoreInner>,
    record: &Arc<SessionRecord>,
    op: &OperationContext,
    guard: &mut OperationGuard,
    lock: PromptLock,
    success: bool,
) -> Result<bool, RpcError> {
    let mut gate = record.lease_gate.lock().await;
    if gate.compact.as_ref() != Some(&op.operation_id) || gate.fault {
        return Ok(false);
    }
    gate.compact = None;
    let sid = &op.session_id;
    let stopped =
        guard.cancel.is_cancelled() || inner.shutdown.is_cancelled() || inner.is_hibernating(sid);
    if gate.disk.items.is_empty() {
        if success && !stopped {
            gate.completed = Some(Completed::Compact(op.operation_id.clone()));
        }
        return Ok(false);
    }
    if !success || stopped {
        let mut next = gate.disk.clone();
        next.pause(if stopped {
            QueuePause::Interrupted
        } else {
            QueuePause::Failed
        });
        publish(inner, sid, record, &mut gate, next, None).await?;
        return Ok(false);
    }
    let caps = inner
        .effective_session_capabilities(sid, &op.capabilities)
        .await;
    handoff(inner, sid, record, &mut gate, guard, lock, caps, false).await?;
    Ok(true)
}

/// None 表示锁和主操作槽已移交，调用方不再启动其它续跑。
pub(crate) async fn finish(
    inner: &Arc<CoreInner>,
    record: &Arc<SessionRecord>,
    op: &OperationContext,
    guard: &mut OperationGuard,
    lock: PromptLock,
    normal: bool,
    caps: ClientCapabilitySnapshot,
) -> Result<Option<PromptLock>, RpcError> {
    let mut gate = record.lease_gate.lock().await;
    if gate.fault {
        return Ok(Some(lock));
    }
    let sid = &op.session_id;
    if gate
        .disk
        .claim
        .as_ref()
        .is_some_and(|c| c.operation_id == op.operation_id)
    {
        // 用户输入未通过校验，仍在队首；不因收尾事件重复执行。
        let mut next = gate.disk.clone();
        next.claim = None;
        next.pause(QueuePause::InvalidInput);
        publish(inner, sid, record, &mut gate, next, None).await?;
        return Ok(None);
    }
    let Some(mut current) = gate.current.take() else {
        return Ok(Some(lock));
    };
    if current.operation_id != op.operation_id {
        return Ok(Some(lock));
    }
    let interrupt = gate.interrupt.take().is_some_and(|(target, item)| {
        target == op.operation_id
            && gate
                .disk
                .items
                .first()
                .is_some_and(|i| i.info.item_id == item)
    });
    let barrier = task::plan_barrier(record, &mut current).await;
    let verified = normal
        && !guard.cancel.is_cancelled()
        && !inner.shutdown.is_cancelled()
        && !inner.is_hibernating(sid)
        && barrier.is_none();
    let linked = task::waiting(&gate, &op.operation_id);
    if gate.disk.items.is_empty() {
        gate.completed = verified.then_some(Completed::Prompt(current));
        return Ok(Some(lock));
    }
    if !interrupt && (!linked || gate.disk.paused.is_some()) {
        return Ok(Some(lock));
    }
    if !(verified || interrupt) || inner.is_hibernating(sid) || inner.shutdown.is_cancelled() {
        let mut next = gate.disk.clone();
        next.waiting = Some(current);
        next.pause(
            if guard.cancel.is_cancelled() || inner.shutdown.is_cancelled() {
                QueuePause::Interrupted
            } else {
                barrier.unwrap_or(QueuePause::Failed)
            },
        );
        publish(inner, sid, record, &mut gate, next, None).await?;
        return Ok(Some(lock));
    }
    handoff(inner, sid, record, &mut gate, guard, lock, caps, interrupt).await?;
    Ok(None)
}

async fn handoff(
    inner: &Arc<CoreInner>,
    sid: &str,
    record: &Arc<SessionRecord>,
    gate: &mut QueueState,
    guard: &mut OperationGuard,
    lock: PromptLock,
    caps: ClientCapabilitySnapshot,
    interrupt: bool,
) -> Result<(), RpcError> {
    match inner
        .operations
        .handoff_checked(sid.to_owned(), guard, &inner.shutdown, interrupt)
    {
        Ok(next) => start(inner, sid, record, gate, caps, lock, next).await,
        Err(_) => {
            let mut next = gate.disk.clone();
            next.pause(QueuePause::Interrupted);
            publish(inner, sid, record, gate, next, None).await
        }
    }
}

pub(super) async fn start(
    inner: &Arc<CoreInner>,
    sid: &str,
    record: &Arc<SessionRecord>,
    gate: &mut QueueState,
    caps: ClientCapabilitySnapshot,
    lock: PromptLock,
    guard: OperationGuard,
) -> Result<(), RpcError> {
    let mut next = gate.disk.clone();
    let caps = ClientCapabilitySnapshot {
        review_origin: next.items[0].review_origin,
        ..caps
    };
    let head = next.items[0].info.clone();
    let item_id = head.item_id;
    let shell = gate
        .shells
        .iter()
        .find(|(id, _)| id == &item_id)
        .map(|(_, command)| command.clone());
    let action = if head.shell {
        SessionAction::Bash
    } else {
        SessionAction::Prompt {
            enter_plan: false,
            enter_goal: false,
            ask: head.mode == Some(PromptMode::Ask),
        }
    };
    let reason = if head.shell && shell.is_none() {
        Some(QueuePause::MissingShell)
    } else if control::check_session_action(inner, sid, action)
        .await
        .is_err()
    {
        Some(QueuePause::InvalidInput)
    } else {
        None
    };
    if let Some(why) = reason {
        next.pause(why);
        return publish(inner, sid, record, gate, next, None).await;
    }
    let prompt = if head.shell {
        None
    } else {
        match next.prompt(record, &item_id).await {
            Ok(prompt) => Some(prompt),
            Err(_) => {
                next.pause(QueuePause::Storage);
                return publish(inner, sid, record, gate, next, None).await;
            }
        }
    };
    // 持有当前队首的原始门闩，重登只唤醒原领取者，不能重复提交。
    if !inner.wait_for_frontend().await {
        next.pause(QueuePause::Interrupted);
        return publish(inner, sid, record, gate, next, None).await;
    }
    next.claim = Some(Claim {
        operation_id: guard.operation_id.clone(),
        item_id,
        entry_id: (!head.shell).then(|| uuid::Uuid::now_v7().simple().to_string()),
    });
    next.paused = None;
    next.waiting = None;
    publish(inner, sid, record, gate, next, None).await?;
    let op = OperationContext::new(
        guard.operation_id.clone(),
        sid.to_owned(),
        guard.cancel.clone(),
        caps,
        inner.session_hub(sid),
    );
    if !guard.cancel.is_cancelled() && !inner.shutdown.is_cancelled() && !inner.is_hibernating(sid)
    {
        let started = if let Some(prompt) = prompt {
            CoreInner::spawn_detached_prompt(
                inner,
                op,
                guard,
                PromptParams {
                    session_id: sid.to_owned(),
                    input: prompt.input,
                    mode: prompt.mode,
                    enter_goal: false,
                    enter_plan: false,
                    grill: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                },
                record.clone(),
                lock,
                PromptRun::Normal,
            )
            .await
        } else {
            let params = BashParams {
                session_id: sid.to_owned(),
                command: shell.expect("已校验本地命令"),
            };
            let core = inner.clone();
            let cancel = guard.cancel.clone();
            let record = record.clone();
            inner
                .spawn_operation(
                    cancel,
                    Box::pin(async move {
                        if let Err(error) = bash::run_with_lock(
                            core.clone(),
                            op.clone(),
                            guard,
                            params,
                            record.clone(),
                            lock,
                        )
                        .await
                        {
                            task::failed(&core, &record, &op).await;
                            tracing::warn!(%error, "临时命令失败");
                        }
                    }),
                )
                .await
        };
        if started {
            return Ok(());
        }
    }
    let mut next = gate.disk.clone();
    next.claim = None;
    next.pause(QueuePause::Interrupted);
    publish(inner, sid, record, gate, next, None).await
}

pub(crate) async fn finish_shell(
    inner: &Arc<CoreInner>,
    record: &Arc<SessionRecord>,
    op: &OperationContext,
    guard: &mut OperationGuard,
    lock: PromptLock,
    success: bool,
    caps: ClientCapabilitySnapshot,
) -> Result<bool, RpcError> {
    let mut gate = record.lease_gate.lock().await;
    let direct = gate.direct_shell.as_ref() == Some(&op.operation_id);
    if direct {
        gate.direct_shell = None;
        if gate.fault || gate.disk.items.is_empty() {
            return Ok(false);
        }
    } else if !gate
        .disk
        .claim
        .as_ref()
        .is_some_and(|c| c.operation_id == op.operation_id && c.entry_id.is_none())
    {
        return Ok(false);
    }
    let mut next = gate.disk.clone();
    // 直接执行的命令不占队首，只有领取过的命令才消费对应占位。
    if !direct {
        next.items.remove(0);
        next.claim = None;
    }
    if !success || guard.cancel.is_cancelled() || inner.shutdown.is_cancelled() {
        next.pause(QueuePause::Failed);
    }
    let resume = !next.items.is_empty() && next.paused.is_none();
    if !direct || !resume {
        publish(inner, &op.session_id, record, &mut gate, next, None).await?;
    }
    if resume {
        handoff(
            inner,
            &op.session_id,
            record,
            &mut gate,
            guard,
            lock,
            caps,
            false,
        )
        .await?;
    }
    Ok(resume)
}
