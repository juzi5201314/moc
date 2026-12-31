//! 队列只跟随用户任务，不跟随碰巧使用同一主槽的其它操作。
use std::sync::Arc;

use moc_protocol::{PlanReviewPhase, PromptMode, QueuePause, RpcError};

use super::{conflict, publish};
use crate::service::{
    CoreInner,
    operation::{OperationContext, OperationGuard},
    to_rpc,
};
use crate::session::{
    SessionRecord,
    entries::{Entry, UserInput},
    queue::{QueueState, Task},
    stored::StoredEntry,
};

pub(super) fn waiting(gate: &QueueState, operation: &str) -> bool {
    gate.disk
        .waiting
        .as_ref()
        .is_some_and(|t| t.operation_id == operation)
}

/// 在真正的用户输入追加路径消费领取；只有 Core 可以指定预留的条目 ID。
pub(crate) async fn append_input(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    message: moc_llm::Message,
    source: UserInput,
    mode: Option<PromptMode>,
) -> Result<Entry, RpcError> {
    append_task(inner, record, op, message, source, mode, None).await
}

pub(crate) async fn append_task(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    message: moc_llm::Message,
    source: UserInput,
    mode: Option<PromptMode>,
    managed: Option<(String, crate::session::entries::TurnCommit)>,
) -> Result<Entry, RpcError> {
    let sid = &op.session_id;
    let mut gate = record.lease_gate.lock().await;
    let reserved = gate
        .disk
        .claim
        .as_ref()
        .filter(|c| c.operation_id == op.operation_id)
        .and_then(|c| c.entry_id.clone());
    let queued = reserved.is_some();
    let plan = match &source {
        UserInput::PlanExecution(id) => Some(id.clone()),
        _ => None,
    };
    let entry = if let Some(id) = reserved {
        if op.cancel.is_cancelled() || inner.shutdown.is_cancelled() {
            return Err(conflict());
        }
        inner
            .sessions
            .append_queued_input(sid, message, source, id)
            .await
    } else if let Some((id, turn)) = managed {
        use crate::session::entries::EntryPayload;
        inner
            .sessions
            .append_reserved(
                sid,
                EntryPayload::UserInput { message, source },
                Some(id),
                Some(turn),
            )
            .await
    } else {
        inner.sessions.append_user_input(sid, message, source).await
    }
    .map_err(|error| {
        // 写入或同步报错时，用户条目可能已经存在。不可清掉预留 ID 后允许再次发送。
        if queued {
            gate.fault = true;
            op.emit(moc_protocol::SessionUpdate::QueueChanged {
                queue: gate.snapshot(),
            });
        }
        to_rpc(error)
    })?;
    let previous = gate.current.take();
    let mut task = Task {
        operation_id: op.operation_id.clone(),
        entry_id: entry.id().to_owned(),
        parent_id: entry.parent_id().unwrap_or_default().to_owned(),
        mode,
        last_steer: None,
        plan_id: plan.clone(),
        review_id: None,
        awaiting_execution: false,
    };
    gate.completed = None;
    let mut next = gate.disk.clone();
    if queued {
        next.consume(task.clone());
        publish(inner, sid, record, &mut gate, next, None).await?;
    } else if gate.compact.as_ref() == Some(&op.operation_id) {
        // 审批压缩后交接到执行轮，接下来必须等实际执行通过验收。
        gate.compact = None;
        if !next.items.is_empty() {
            next.waiting = Some(task.clone());
            publish(inner, sid, record, &mut gate, next, None).await?;
        }
    } else if let Some(before) =
        previous.filter(|t| t.operation_id == op.operation_id && t.awaiting_execution)
    {
        // 只有同一计划的实际执行输入才能把审批阶段变为执行阶段。
        if plan.is_none() || before.plan_id != plan {
            if waiting(&gate, &op.operation_id) {
                next.pause(QueuePause::Unverified);
                publish(inner, sid, record, &mut gate, next, None).await?;
            }
            return Ok(entry);
        }
        task.review_id = before.review_id;
        if waiting(&gate, &op.operation_id) {
            next.waiting = Some(task.clone());
            publish(inner, sid, record, &mut gate, next, None).await?;
        }
    } else if next.waiting.is_some() && !gate.fault {
        // 无关输入使旧任务不可再自动恢复，即使之后的新问题成功也不能放行。
        next.waiting = None;
        next.pause(QueuePause::Unverified);
        publish(inner, sid, record, &mut gate, next, None).await?;
    }
    gate.current = Some(task);
    Ok(entry)
}

/// 阶段证据先写入转写，再更新队列；没有后继时只维护本租约内的当前身份。
pub(crate) async fn checkpoint(
    sessions: &crate::session::SessionTable,
    sid: &str,
    operation: &str,
    update: impl FnOnce(&mut Task),
) -> Result<Option<moc_protocol::QueueSnapshot>, crate::CoreError> {
    let record = sessions.get(sid).await?;
    let mut gate = record.lease_gate.lock().await;
    let Some(current) = gate
        .current
        .as_mut()
        .filter(|t| t.operation_id == operation)
    else {
        return Ok(None);
    };
    update(current);
    if !waiting(&gate, operation) || gate.current == gate.disk.waiting {
        return Ok(None);
    }
    let mut next = gate.disk.clone();
    next.waiting.clone_from(&gate.current);
    gate.publish(&record, next, None).await?;
    Ok(Some(gate.snapshot()))
}

pub(crate) async fn plan_checkpoint(
    sessions: &crate::session::SessionTable,
    op: &OperationContext,
    plan: Option<&str>,
    review: Option<&str>,
) -> Result<(), crate::CoreError> {
    if let Some(queue) = checkpoint(sessions, &op.session_id, &op.operation_id, |task| {
        task.awaiting_execution = true;
        task.plan_id = plan.map(str::to_owned);
        task.review_id = review.map(str::to_owned);
    })
    .await?
    {
        op.emit(moc_protocol::SessionUpdate::QueueChanged { queue });
    }
    Ok(())
}

pub(crate) async fn retry(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
) -> Result<Option<PromptMode>, RpcError> {
    let turbo_tail = crate::turbo::inbox::retry_tail(record)
        .await
        .map_err(to_rpc)?;
    let mut gate = record.lease_gate.lock().await;
    if gate.fault {
        return Err(super::storage_error());
    }
    gate.completed = None;
    gate.current = None;
    let mut task = {
        let state = record.state.lock().await;
        let tail = state.entries.iter().rev().find_map(|entry| match entry {
            StoredEntry::Message {
                entry,
                parent_id,
                user_input: Some(_),
                ..
            } => Some((entry, parent_id)),
            _ => None,
        });
        let Some((entry, parent)) = tail else {
            return Ok(None);
        };
        let Some(task) = gate.disk.waiting.as_ref() else {
            if gate.disk.items.is_empty() {
                gate.current = Some(Task {
                    operation_id: op.operation_id.clone(),
                    entry_id: entry.id.clone(),
                    parent_id: parent.clone().unwrap_or_default(),
                    last_steer: None,
                    mode: None,
                    plan_id: None,
                    review_id: None,
                    awaiting_execution: false,
                });
            }
            return Ok(None);
        };
        let anchored = state.entries.iter().rev().any(|stored| {
            matches!(stored, StoredEntry::Message {entry, parent_id, user_input: Some(_), ..}
                if entry.id == task.entry_id && parent_id.as_deref().unwrap_or_default() == task.parent_id)
        });
        let matched = anchored
            && match &turbo_tail {
                Some((root, tail)) => task.entry_id == *root && entry.id == *tail,
                None => entry.id == task.last_steer.as_deref().unwrap_or(&task.entry_id),
            };
        if turbo_tail.is_some() && !matched {
            return Err(super::storage_error());
        }
        let phase = !task.awaiting_execution
            || state.review.as_ref().is_some_and(|r| {
                (r.operation == task.operation_id
                    || task.review_id.as_ref() == Some(&r.summary.review_id))
                    && (r.summary.phase.running()
                        || matches!(
                            r.summary.phase,
                            PlanReviewPhase::Failed | PlanReviewPhase::Suspended
                        ))
            });
        // 无法证明原任务时不改绑。已有只读锚点不能因为收尾时补充了一条输入就提权。
        if !matched || !phase {
            return Ok(task.mode);
        }
        task.clone()
    };
    task.operation_id.clone_from(&op.operation_id);
    if let Some((root, tail)) = turbo_tail {
        task.last_steer = (root != tail).then_some(tail);
    }
    let mut next = gate.disk.clone();
    next.waiting = Some(task.clone());
    next.paused = None;
    publish(inner, &op.session_id, record, &mut gate, next, None).await?;
    let mode = task.mode;
    gate.current = Some(task);
    Ok(mode)
}
pub(crate) async fn swarm_wake(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
) -> Result<(), RpcError> {
    let mut gate = record.lease_gate.lock().await;
    let Some(mut task) = gate.disk.waiting.clone().or_else(|| gate.current.clone()) else {
        return Ok(());
    };
    {
        let s = record.state.lock().await;
        let Some(run) = crate::tools::acceptance::active(&s) else {
            return Ok(());
        };
        if run.strategy!=moc_protocol::PlanStrategy::Swarm || task.plan_id.as_ref()!=Some(&run.approval.contract.plan_id)||task.awaiting_execution||s.swarm.is_none()||!s.entries.iter().any(|e|e.id()==task.entry_id&&matches!(e,StoredEntry::Message{user_input:Some(UserInput::PlanExecution(id)),..} if Some(id)==task.plan_id.as_ref())){return Ok(())}
    }
    let waiting = waiting(&gate, &task.operation_id);
    task.operation_id.clone_from(&op.operation_id);
    if waiting {
        let mut next = gate.disk.clone();
        next.waiting = Some(task.clone());
        publish(inner, &op.session_id, record, &mut gate, next, None).await?;
    }
    gate.current = Some(task);
    Ok(())
}

/// 扫描本任务实际写入的计划及审查记录，不读其它任务的最近终态。
/// 恢复审查可直接合成 Stop，且 Impossible 不一定带有 plan_id。
pub(super) async fn plan_barrier(record: &SessionRecord, task: &mut Task) -> Option<QueuePause> {
    let state = record.state.lock().await;
    for entry in state.entries.iter().rev() {
        if entry.id() == task.entry_id {
            break;
        }
        let StoredEntry::Other(log) = entry else {
            continue;
        };
        match log.as_ref() {
            Entry::PlanReview { checkpoint, .. }
                if checkpoint.operation == task.operation_id
                    || task.review_id.as_ref() == Some(&checkpoint.summary.review_id) =>
            {
                let summary = &checkpoint.summary;
                task.review_id = Some(summary.review_id.clone());
                task.plan_id.clone_from(&summary.plan_id);
                task.awaiting_execution = true;
                return Some(
                    if summary.phase == PlanReviewPhase::Impossible || summary.impossible.is_some()
                    {
                        QueuePause::Impossible
                    } else {
                        QueuePause::Review
                    },
                );
            }
            Entry::Plan {
                plan_id,
                status: moc_protocol::PlanStatus::Submitted | moc_protocol::PlanStatus::Draft,
                ..
            } => {
                task.plan_id = Some(plan_id.clone());
                task.awaiting_execution = true;
                return Some(QueuePause::Review);
            }
            _ => {}
        }
    }
    task.awaiting_execution.then_some(QueuePause::Review)
}

/// 自动批准与执行都必须由真实的原子交接绑定；手动批准不继承旧队列。
pub(crate) async fn approval(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    guard: &mut OperationGuard,
    plan_id: &str,
    normal: bool,
) -> Result<Option<OperationGuard>, RpcError> {
    let mut gate = record.lease_gate.lock().await;
    // 和 Send now 串行：不得在持久化新队首与定向取消之间先交接给审批操作。
    let Ok(next_guard) =
        inner
            .operations
            .handoff_checked(op.session_id.clone(), guard, &inner.shutdown, false)
    else {
        return Ok(None);
    };
    let Some(mut task) = gate
        .current
        .take()
        .filter(|t| t.operation_id == op.operation_id)
    else {
        return Ok(Some(next_guard));
    };
    let barrier = plan_barrier(record, &mut task).await;
    let linked =
        normal && barrier == Some(QueuePause::Review) && task.plan_id.as_deref() == Some(plan_id);
    task.operation_id.clone_from(&next_guard.operation_id);
    if waiting(&gate, &op.operation_id) {
        let mut next = gate.disk.clone();
        if linked {
            next.waiting = Some(task.clone());
        } else {
            next.pause(barrier.unwrap_or(QueuePause::Unverified));
        }
        publish(inner, &op.session_id, record, &mut gate, next, None).await?;
    }
    gate.current = linked.then_some(task);
    Ok(Some(next_guard))
}

pub(crate) async fn execution(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    next_id: &str,
    plan_id: &str,
) -> Result<(), RpcError> {
    let mut gate = record.lease_gate.lock().await;
    if gate.compact.as_ref() == Some(&op.operation_id) {
        gate.compact = Some(next_id.to_owned());
        return Ok(());
    }
    if let Some(task) = &mut gate.current
        && task.operation_id == op.operation_id
        && task.awaiting_execution
        && task.plan_id.as_deref() == Some(plan_id)
    {
        task.operation_id = next_id.to_owned();
        if waiting(&gate, &op.operation_id) {
            let mut next = gate.disk.clone();
            next.waiting.clone_from(&gate.current);
            publish(inner, &op.session_id, record, &mut gate, next, None).await?;
        }
    }
    Ok(())
}

/// 覆盖校验失败、审批中断等早于正常收尾的错误。不得把已落库的输入放回队首。
pub(crate) async fn failed(inner: &CoreInner, record: &Arc<SessionRecord>, op: &OperationContext) {
    let mut gate = record.lease_gate.lock().await;
    if gate.fault {
        return;
    }
    if gate.compact.as_ref() == Some(&op.operation_id) {
        gate.compact = None;
        if !gate.disk.items.is_empty() {
            let mut next = gate.disk.clone();
            next.pause(if op.cancel.is_cancelled() {
                QueuePause::Interrupted
            } else {
                QueuePause::Failed
            });
            let _ = publish(inner, &op.session_id, record, &mut gate, next, None).await;
        }
        return;
    }
    let mut next = gate.disk.clone();
    let claimed = next
        .claim
        .as_ref()
        .is_some_and(|c| c.operation_id == op.operation_id);
    if !claimed && (!waiting(&gate, &op.operation_id) || next.paused.is_some()) {
        return;
    }
    gate.current = None;
    if claimed {
        next.claim = None;
    }
    next.pause(if claimed {
        QueuePause::InvalidInput
    } else {
        QueuePause::Failed
    });
    let _ = publish(inner, &op.session_id, record, &mut gate, next, None).await;
}
