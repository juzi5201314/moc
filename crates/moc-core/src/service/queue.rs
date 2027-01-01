//! 独立提示的唯一派发者。生命周期门闩把入队、领取和任务终态串行化；
//! 客户端断线、附着和空闲通知均不是消费信号。
mod dispatch;
mod task;

use std::sync::Arc;

use moc_i18n::t;
use moc_protocol::{
    QueueAction, QueueChange, QueueCommand, QueuePause, QueueReceipt, RequestContext, RpcError,
    RpcErrorCode, SessionQueueParams, SessionQueueResult, SessionUpdate,
};

use super::{CoreInner, invalid_params, to_rpc};
use crate::session::{
    SessionRecord,
    queue::{Completed, Manifest, QueueState, Receipt, digest},
};

pub(super) use dispatch::{begin_compact, finish, finish_compact, finish_shell};
pub(crate) use task::swarm_wake;
pub(crate) use task::{append_input, append_task, approval, execution, failed, retry};
pub(crate) use task::{checkpoint, plan_checkpoint};

fn conflict() -> RpcError {
    invalid_params(t!("core.err.queue_conflict").into_owned())
}

fn storage_error() -> RpcError {
    RpcError::new(
        RpcErrorCode::InternalError.code(),
        t!("core.err.queue_storage").into_owned(),
    )
}

pub(crate) async fn abandon_managed(
    inner: &CoreInner,
    record: &SessionRecord,
    sid: &str,
    task_id: &str,
) -> Result<(), RpcError> {
    let mut gate = record.lease_gate.lock().await;
    if gate
        .disk
        .waiting
        .as_ref()
        .is_some_and(|task| task.entry_id == task_id)
    {
        let mut next = gate.disk.clone();
        next.waiting = None;
        next.pause(moc_protocol::QueuePause::Interrupted);
        publish(inner, sid, record, &mut gate, next, None).await?;
    }
    Ok(())
}
async fn publish(
    inner: &CoreInner,
    sid: &str,
    record: &SessionRecord,
    gate: &mut QueueState,
    next: Manifest,
    payload: Option<(String, Vec<u8>)>,
) -> Result<(), RpcError> {
    inner.sessions.check_record(sid, record).map_err(to_rpc)?;
    let result = gate.publish(record, next, payload).await;
    if let Some(hub) = inner.session_hub_if_present(sid) {
        hub.publish(
            None,
            SessionUpdate::QueueChanged {
                queue: gate.snapshot(),
            },
        );
    }
    result.map_err(|error| {
        tracing::error!(%sid, %error, "待发队列提交失败");
        storage_error()
    })
}

/// 私有载荷和回执只向该连接的活跃控制订阅开放，不能凭会话 ID 单独读取。
fn require_controller(inner: &CoreInner, ctx: &RequestContext, sid: &str) -> Result<(), RpcError> {
    if inner.session_hub_if_present(sid).is_some_and(|hub| {
        hub.active_control_connections()
            .contains(&ctx.connection_id())
    }) {
        Ok(())
    } else {
        Err(RpcError::of(RpcErrorCode::SessionLocked))
    }
}
pub(super) async fn handle(
    inner: Arc<CoreInner>,
    ctx: RequestContext,
    params: SessionQueueParams,
) -> Result<SessionQueueResult, RpcError> {
    let sid = &params.session_id;
    if !inner.sessions.locking_enabled() {
        return Err(RpcError::of(RpcErrorCode::NotSupported));
    }
    require_controller(&inner, &ctx, sid)?;
    let record = inner.sessions.get(sid).await.map_err(to_rpc)?;
    if record.retired_actor() || record.state.lock().await.session.is_subagent() {
        return Err(conflict());
    }
    if let QueueCommand::Write {
        request_id,
        expected_version,
        action,
    } = params.command
    {
        if moc_shared::environment::current().is_some() && record.environment.read().is_none() {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams.code(),
                "请先执行 /session env，使用本端启动环境".to_owned(),
            ));
        }
        // 与转写提交相同，即使原 RPC 被取消也必须把清单、内存和通知一次提交完。
        let sid = params.session_id;
        return moc_shared::task::spawn_result(async move {
            write(
                &inner,
                &ctx,
                &sid,
                record,
                request_id,
                expected_version,
                action,
            )
            .await
        })
        .await
        .map_err(|_| storage_error())?;
    }
    let gate = record.lease_gate.lock().await;
    inner.sessions.check_record(sid, &record).map_err(to_rpc)?;
    require_controller(&inner, &ctx, sid)?;
    let observed;
    let disk = if record.write_lease().is_none() || gate.fault {
        if inner.sessions.external_lock(sid, &record).is_some() {
            return Err(RpcError::of(RpcErrorCode::SessionLocked));
        }
        observed = QueueState::observe(&record).await.map_err(to_rpc)?;
        &observed
    } else {
        &gate.disk
    };
    let mut result = reply(disk, None);
    match params.command {
        QueueCommand::List => {
            result.previews = disk.items.iter().map(|i| i.preview.clone()).collect()
        }
        QueueCommand::Get { item_id } => {
            if disk.claim.as_ref().is_some_and(|c| c.item_id == item_id) {
                return Err(conflict());
            }
            result.prompt = Some(disk.prompt(&record, &item_id).await.map_err(to_rpc)?);
        }
        QueueCommand::Receipt { request_id } => {
            result.receipt = disk
                .receipts
                .iter()
                .find(|r| r.result.request_id == request_id)
                .map(|r| r.result.clone());
        }
        QueueCommand::Write { .. } => unreachable!(),
    }
    Ok(result)
}

fn reply(disk: &Manifest, receipt: Option<QueueReceipt>) -> SessionQueueResult {
    SessionQueueResult {
        queue: disk.snapshot(),
        receipt,
        previews: vec![],
        prompt: None,
    }
}

fn index(disk: &Manifest, id: &str) -> Result<usize, RpcError> {
    disk.items
        .iter()
        .position(|i| i.info.item_id == id)
        .ok_or_else(conflict)
}

async fn write(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    sid: &str,
    record: Arc<SessionRecord>,
    request_id: String,
    version: u64,
    action: QueueAction,
) -> Result<SessionQueueResult, RpcError> {
    if request_id.is_empty() || request_id.len() > 128 || inner.shutdown.is_cancelled() {
        return Err(conflict());
    }
    let fingerprint = digest(&serde_json::to_vec(&(version, &action)).map_err(|_| conflict())?);
    let frontend = &ctx.client().frontend;
    let caps = inner.capability_snapshot_for_connection(ctx.connection_id(), frontend);
    let mut gate = record.lease_gate.lock().await;
    inner
        .sessions
        .acquire_locked(sid, &record, frontend, &mut gate)
        .await
        .map_err(to_rpc)?;
    // 回执指纹仍对应原请求。压缩期间不能抢占主槽，也不能把新消息提到队首。
    let compacting =
        |id: &str| gate.compact.as_deref() == Some(id) || inner.session_hub(sid).is_compacting(id);
    let action = match action {
        QueueAction::Interrupt {
            target_operation_id,
            prompt,
        } if compacting(&target_operation_id)
            || matches!(&gate.completed, Some(Completed::Compact(id)) if id == &target_operation_id) =>
        {
            QueueAction::Enqueue {
                target_operation_id,
                prompt,
            }
        }
        other => other,
    };
    // 空闲时的显式发送和迟到入队必须先取得提示锁。运行中的普通入队绝不等待该锁。
    let immediate = matches!(
        action,
        QueueAction::SendNow {
            target_operation_id: None,
            ..
        }
    );
    let enqueue = match &action {
        QueueAction::Enqueue {
            target_operation_id,
            ..
        }
        | QueueAction::Shell {
            target_operation_id,
            ..
        } => Some(target_operation_id.as_str()),
        _ => None,
    };

    let mut prompt_lock = None;
    let late = enqueue.is_some_and(|id| {
        gate.current.is_none()
            && gate
                .completed
                .as_ref()
                .is_some_and(|t| t.operation_id() == id)
    });
    if immediate || late {
        let lease = record.write_lease().ok_or_else(storage_error)?;
        let release = if late {
            inner.operations.main_release_for(sid, enqueue)
        } else {
            None
        };
        drop(gate);
        if let Some(mut release) = release {
            let _ = release.changed().await;
        }
        prompt_lock = record.try_prompt_lock().ok();
        gate = record.lease_gate.lock().await;
        inner.sessions.check_record(sid, &record).map_err(to_rpc)?;
        if record
            .write_lease()
            .is_none_or(|current| !Arc::ptr_eq(&current, &lease))
        {
            return Err(conflict());
        }
    }
    require_controller(inner, ctx, sid)?;
    if gate.fault || record.write_lease().is_none() {
        return Err(storage_error());
    }
    let disk = &gate.disk;
    if let Some(old) = disk
        .receipts
        .iter()
        .find(|r| r.result.request_id == request_id)
    {
        return if old.fingerprint == fingerprint {
            Ok(reply(disk, Some(old.result.clone())))
        } else {
            Err(conflict())
        };
    }
    if disk.version != version || disk.claim.is_some() || gate.interrupt.is_some() {
        return Err(conflict());
    }
    let active = inner.operations.active_main_operation_id(sid);
    let mut next = disk.clone();
    let mut payload = None;
    let mut temporary = None;
    let mut interrupt = None;
    let mut start = immediate;
    let (change, item_id) = match action {
        QueueAction::Enqueue {
            ref target_operation_id,
            ..
        }
        | QueueAction::Shell {
            ref target_operation_id,
            ..
        } => {
            let task = match &gate.current {
                Some(task)
                    if task.operation_id == *target_operation_id
                        && active.as_ref() == Some(target_operation_id) =>
                {
                    Some(task)
                }
                None if late
                    && active.is_none()
                    && gate
                        .completed
                        .as_ref()
                        .is_some_and(|t| t.operation_id() == target_operation_id) =>
                {
                    start = true;
                    match gate.completed.as_ref() {
                        Some(Completed::Prompt(task)) => Some(task),
                        _ => None,
                    }
                }
                None if gate.compact.as_ref() == Some(target_operation_id)
                    && active.as_ref() == Some(target_operation_id) =>
                {
                    None
                }
                None if matches!(action, QueueAction::Shell { .. })
                    && gate.direct_shell.as_ref() == Some(target_operation_id)
                    && active.as_ref() == Some(target_operation_id) =>
                {
                    None
                }
                _ => return Err(conflict()),
            };
            if next.items.is_empty() {
                next.waiting = task.cloned();
                next.paused = None;
            } else if next.paused.is_some()
                || next.waiting.as_ref().map(|t| &t.operation_id) != task.map(|t| &t.operation_id)
            {
                return Err(conflict());
            }
            if let QueueAction::Enqueue { prompt, .. } = action {
                if prompt.input.is_empty() {
                    return Err(conflict());
                }
                let (id, bytes) = next.add(Some(&prompt)).map_err(to_rpc)?;
                next.items.last_mut().unwrap().review_origin = caps.review_origin;
                payload = bytes.map(|data| (id.clone(), data));
                (QueueChange::Enqueue, id)
            } else if let QueueAction::Shell { command, .. } = action
                && frontend == "tui"
                && !command.command.trim().is_empty()
            {
                let (id, _) = next.add(None).map_err(to_rpc)?;
                temporary = Some((id.clone(), command));
                (QueueChange::Shell, id)
            } else {
                return Err(conflict());
            }
        }
        QueueAction::Remove { item_id } => {
            next.items.remove(index(&next, &item_id)?);
            if next.items.is_empty() {
                next.paused = None;
            }
            (QueueChange::Remove, item_id)
        }
        QueueAction::Move { item_id, before } => {
            let item = next.items.remove(index(&next, &item_id)?);
            let pos = before
                .map(|id| index(&next, &id))
                .transpose()?
                .unwrap_or(next.items.len());
            next.items.insert(pos, item);
            (QueueChange::Move, item_id)
        }
        QueueAction::SendNow {
            item_id,
            target_operation_id,
        } => {
            if target_operation_id != active {
                return Err(conflict());
            }
            if target_operation_id
                .as_deref()
                .is_some_and(|id| inner.session_hub(sid).is_compacting(id))
            {
                return Err(conflict());
            }
            let selected = next.items.remove(index(&next, &item_id)?);
            if selected.info.shell && !gate.shells.iter().any(|(id, _)| id == &item_id) {
                return Err(conflict());
            }
            next.items.insert(0, selected);
            interrupt = target_operation_id;
            (QueueChange::SendNow, item_id)
        }
        QueueAction::Interrupt {
            target_operation_id,
            prompt,
        } => {
            if active.as_ref() != Some(&target_operation_id) || prompt.input.is_empty() {
                return Err(conflict());
            }
            let (id, bytes) = next.add(Some(&prompt)).map_err(to_rpc)?;
            next.items.last_mut().unwrap().review_origin = caps.review_origin;
            payload = bytes.map(|data| (id.clone(), data));
            next.items.rotate_right(1);
            interrupt = Some(target_operation_id);
            (QueueChange::Interrupt, id)
        }
    };
    if let Some(target) = &interrupt
        && gate
            .current
            .as_ref()
            .is_none_or(|t| &t.operation_id != target || t.awaiting_execution)
    {
        return Err(conflict());
    }
    let admission = if start {
        let lock = prompt_lock.ok_or_else(conflict)?;
        let predecessor = if immediate {
            None
        } else {
            gate.completed.as_ref().map(Completed::operation_id)
        };
        let guard = inner.operations.admit_after(
            sid.to_owned(),
            inner.shutdown.child_token(),
            &inner.shutdown,
            predecessor,
        )?;
        Some((lock, guard))
    } else {
        None
    };
    let receipt = QueueReceipt {
        request_id,
        change,
        item_id: item_id.clone(),
        version: version + 1,
        entry_id: None,
    };
    next.remember(Receipt {
        fingerprint,
        result: receipt.clone(),
    });
    if interrupt.is_some() || immediate {
        next.waiting = None;
        next.paused = None;
    }
    require_controller(inner, ctx, sid)?;
    publish(inner, sid, &record, &mut gate, next, payload).await?;
    if let Some(shell) = temporary {
        gate.shells.push(shell);
    }
    if let Some(target) = interrupt {
        if inner.operations.interrupt(sid, &target) {
            gate.interrupt = Some((target, item_id));
        } else {
            let mut next = gate.disk.clone();
            next.pause(QueuePause::Interrupted);
            publish(inner, sid, &record, &mut gate, next, None).await?;
        }
    }
    if let Some((lock, guard)) = admission {
        gate.completed = None;
        dispatch::start(inner, sid, &record, &mut gate, caps, lock, guard).await?;
    }
    Ok(reply(&gate.disk, Some(receipt)))
}
