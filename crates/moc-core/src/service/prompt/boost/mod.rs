//! 根提示独占接力。工具只把决定随结果提交，工作者在下一次模型请求之前运行。
mod handoff;
mod media;

pub(crate) use handoff::{drive, reminder};
pub(crate) use media::shake;

use crate::service::{
    CoreInner, control, invalid_params, operation::OperationContext, queue, to_rpc,
};
use crate::session::{
    SessionRecord,
    entries::{BoostChange, BoostCheckpoint, EntryPayload, UserInput},
};
use moc_llm::{ContentPart, FinishReason, Message};
use moc_protocol::{BoostPhase, BoostSummary, InputPart, RpcError, SessionUpdate};
use std::sync::Arc;

fn invalid() -> RpcError {
    invalid_params(moc_i18n::t!("core.boost.invalid").into_owned())
}

/// 提示工具表和实际执行使用同一阶段门控，重放也不能在路由阶段执行检查。
pub(super) fn permits(phase: BoostPhase, name: &str) -> bool {
    match phase {
        BoostPhase::Route => matches!(name, "boost" | "execute"),
        BoostPhase::Verify => true,
        BoostPhase::Work | BoostPhase::Improve | BoostPhase::Answer => false,
    }
}

pub(crate) fn validate_input(input: &[InputPart]) -> Result<(), RpcError> {
    let task = input.iter().find_map(|part| match part {
        InputPart::Text { text } if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    });
    if let Some(task) = task
        && !task.starts_with("/skill:")
    {
        let first = task.split_whitespace().next().unwrap_or_default();
        if !first.strip_prefix('/').is_some_and(|name| {
            moc_protocol::commands::BUILTIN_COMMANDS
                .iter()
                .any(|cmd| cmd.name == name || cmd.aliases.contains(&name))
        }) {
            return Ok(());
        }
    }
    Err(invalid_params(
        moc_i18n::t!("core.boost.usage").into_owned(),
    ))
}

pub(crate) fn compatible(
    message: &Message,
    capabilities: crate::ModelCapabilities,
) -> Result<(), RpcError> {
    for part in message.content.iter() {
        match part {
            ContentPart::Image { .. } if !capabilities.image => {
                return Err(to_rpc(crate::CoreError::UnsupportedImageInput));
            }
            ContentPart::Media(media)
                if !(if media.is_video() {
                    capabilities.video
                } else {
                    capabilities.audio
                }) =>
            {
                return Err(invalid_params(
                    "The managed helper does not support this media type",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) async fn start(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    config: &crate::ResolvedConfig,
    message: Message,
    source: UserInput,
) -> Result<String, RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    let _lock = runtime.goal_op.lock().await;
    let parent = {
        let state = record.state.lock().await;
        control::check_action(
            &control::SessionControlSnapshot::from_state(&state),
            control::SessionAction::BoostStart,
        )
        .map_err(control::ControlConflict::into_rpc)?;
        state.model.clone()
    };
    if config.agents.max_depth == 0 {
        return Err(invalid_params("Boost requires agents.max_depth >= 1"));
    }
    let resolve = |name: &str| {
        let model =
            crate::agents::plan_review::resolve_model(config, &parent, name).map_err(to_rpc)?;
        compatible(
            &message,
            config.resolve_model(&model).map_err(to_rpc)?.capabilities,
        )?;
        Ok::<_, RpcError>(model)
    };
    let summary = BoostSummary {
        task_id: crate::ids::entry_id(),
        phase: BoostPhase::Route,
        round: 1,
        max_rounds: config.boost.max_rounds,
        kind: None,
        worker: None,
        improver: None,
        suspended: None,
    };
    let cp = BoostCheckpoint {
        summary: summary.clone(),
        models: [
            resolve(&config.roles.boost_worker)?,
            resolve(&config.roles.boost_improver)?,
        ],
        context: String::new(),
        gap: String::new(),
        deliveries: [None, None],
        previous: None,
        decision: None,
    };
    queue::append_task(
        inner,
        record,
        op,
        message,
        source,
        None,
        Some((
            summary.task_id.clone(),
            crate::session::entries::TurnCommit::Boost {
                checkpoint: Box::new(cp),
            },
        )),
    )
    .await?;
    let id = summary.task_id.clone();
    op.emit(SessionUpdate::BoostChanged {
        boost: Some(summary),
    });
    Ok(id)
}

async fn save(
    inner: &CoreInner,
    op: &OperationContext,
    cp: &BoostCheckpoint,
) -> Result<(), RpcError> {
    inner
        .sessions
        .append(
            &op.session_id,
            EntryPayload::Boost {
                change: BoostChange::Advance(Box::new(cp.clone())),
            },
        )
        .await
        .map_err(to_rpc)?;
    op.emit(SessionUpdate::BoostChanged {
        boost: Some(cp.summary.clone()),
    });
    Ok(())
}

pub(super) async fn resume(
    inner: &CoreInner,
    op: &OperationContext,
    record: &SessionRecord,
) -> Result<(), RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    let _lock = runtime.goal_op.lock().await;
    let mut cp = {
        let state = record.state.lock().await;
        let mut snapshot = control::SessionControlSnapshot::from_state(&state);
        snapshot.boost = false;
        control::check_action(&snapshot, control::SessionAction::BoostStart)
            .map_err(control::ControlConflict::into_rpc)?;
        let cp = state.boost.as_deref().ok_or_else(invalid)?;
        if !state.transcript.iter().any(|m| m.id == cp.summary.task_id) {
            return Err(invalid());
        }
        cp.clone()
    };
    cp.summary.suspended = None;
    save(inner, op, &cp).await
}

async fn end(
    inner: &CoreInner,
    op: &OperationContext,
    task: String,
    abandoned: bool,
) -> Result<(), RpcError> {
    inner
        .sessions
        .append(
            &op.session_id,
            EntryPayload::Boost {
                change: BoostChange::End { task, abandoned },
            },
        )
        .await
        .map_err(to_rpc)?;
    op.emit(SessionUpdate::BoostChanged { boost: None });
    Ok(())
}

/// 正常答复即结束接力。返回值表示是否允许计划验收和队列继续结算为成功。
pub(super) async fn settle(
    inner: &CoreInner,
    op: &OperationContext,
    record: &SessionRecord,
    reason: &FinishReason,
) -> Result<bool, RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    let _lock = runtime.goal_op.lock().await;
    let (cp, has_plan) = {
        let state = record.state.lock().await;
        let Some(cp) = state.boost.clone() else {
            return Ok(true);
        };
        (cp, crate::tools::acceptance::active(&state).is_some())
    };
    let answered = cp.summary.phase == BoostPhase::Answer
        && matches!(reason, FinishReason::Stop | FinishReason::StopSequence)
        && !op.cancel.is_cancelled();
    if (has_plan && !answered)
        || super::is_suspended_reason(Some(reason))
        || inner.is_hibernating(&op.session_id)
    {
        let mut cp = Arc::unwrap_or_clone(cp);
        cp.summary.suspended = Some(
            record
                .state
                .lock()
                .await
                .last_suspend
                .as_ref()
                .map_or_else(|| "interrupted".into(), |s| format!("{:?}", s.reason)),
        );
        save(inner, op, &cp).await?;
        return Ok(false);
    }
    end(inner, op, cp.summary.task_id.clone(), false).await?;
    Ok(!has_plan || cp.gap.starts_with("Passed:"))
}

pub(crate) async fn abandon(
    inner: &CoreInner,
    op: &OperationContext,
    task_id: &str,
) -> Result<(), RpcError> {
    let sid = &op.session_id;
    let record = inner.sessions.get(sid).await.map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    inner
        .sessions
        .ensure_write_lease(sid, &record, &op.capabilities.frontend)
        .await
        .map_err(to_rpc)?;
    let runtime = inner.runtime(sid).await;
    let _goal = runtime.goal_op.lock().await;
    {
        let state = record.state.lock().await;
        if state.session.is_subagent() {
            return Err(invalid());
        }
        // 持有空闲根的主槽和提示锁：包括上一次进程在写挂起标记前崩溃的情形。
        if !state
            .boost
            .as_ref()
            .is_some_and(|cp| cp.summary.task_id == task_id)
        {
            return Ok(());
        }
    }
    queue::abandon_managed(inner, &record, sid, task_id).await?;
    end(inner, op, task_id.to_owned(), true).await
}
