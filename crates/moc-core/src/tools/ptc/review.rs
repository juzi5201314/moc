//! 自动修订的子调用不能仅依赖脚本缓存：草稿与交付语义随 ChildTool 一起提交。
use super::{
    access::ReplayAccess,
    replay::{Journal, Replay},
    state::error,
};
use crate::session::{
    entries::{Entry, ReviewChild, TurnCommit},
    stored::StoredEntry,
};
use crate::tools::ToolCtx;
use moc_protocol::ToolStatus;
use moc_ptc_protocol::wire::{HostRequest, Operation, ScriptError};
use serde_json::Value;

fn conflict() -> crate::CoreError {
    crate::CoreError::Session(moc_i18n::t!("core.err.review_evidence_revision").into_owned())
}

fn mismatch() -> ScriptError {
    error(
        "E_REPLAY_MISMATCH",
        "The recorded revision does not match this script or handoff. No call was repeated.",
    )
}

pub(super) async fn outer_arguments(
    ctx: &ToolCtx,
    arguments: &Value,
) -> Result<Option<String>, ScriptError> {
    if !ctx.catalog.review_revision() {
        return Ok(None);
    }
    let state = ctx.state.lock().await;
    let owner = StoredEntry::tool_owner(&state.entries).ok_or_else(mismatch)?;
    let mut calls = owner
        .message
        .tool_calls()
        .filter(|c| c.id == ctx.tool_call_id);
    let call = calls.next().ok_or_else(mismatch)?;
    if ctx.tool_owner.as_deref() != Some(owner.id.as_str())
        || calls.next().is_some()
        || call.name != "execute"
    {
        return Err(mismatch());
    }
    let original: Value = serde_json::from_str(&call.arguments).map_err(|_| mismatch())?;
    Ok((original != *arguments).then(|| arguments.to_string()))
}
pub(super) async fn snapshot(
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    result: &Value,
) -> Result<Option<Box<ReviewChild>>, crate::CoreError> {
    if !crate::tools::plan::review_call(&call.name, &call.arguments) {
        return Ok(None);
    }
    let state = ctx.state.lock().await;
    if !state.review_revision() {
        return Ok(None);
    }
    let h = state
        .review
        .as_ref()
        .and_then(|cp| cp.handoff.as_ref())
        .ok_or_else(conflict)?;
    let owner = StoredEntry::tool_owner(&state.entries).ok_or_else(conflict)?;
    if ctx.tool_owner.as_deref() != Some(owner.id.as_str())
        || owner
            .message
            .tool_calls()
            .filter(|c| c.id == ctx.tool_call_id && c.name == "execute")
            .count()
            != 1
    {
        return Err(conflict());
    }
    Ok(Some(Box::new(ReviewChild {
        handoff: h.id.clone(),
        assistant: owner.id.clone(),
        outer: ctx.tool_call_id.clone(),
        arguments: ctx
            .replay_dispatch
            .as_ref()
            .ok_or_else(conflict)?
            .outer_arguments()
            .map(str::to_owned),
        operation: call.clone(),
        snapshot: state.review_turn.clone().ok_or_else(conflict)?,
        result: result.clone(),
    })))
}

/// 只有当前修订助手的已提交子调用可以证明脚本进度。外层恢复时会逐项核验，
/// 水位以内缺失日志的非计划工具一律视为未知，不能再次派发。
pub(crate) fn interrupted(
    state: &crate::session::state::SessionState,
    owner: &str,
    outer: &str,
) -> Option<crate::session::entries::ToolWait> {
    use crate::session::entries::{ReviewContract, ToolWait};
    let cp = state.review.as_deref()?;
    let h = cp.handoff.as_deref()?;
    if cp.contract != ReviewContract::Evidence
        || cp.step != moc_protocol::PlanReviewPhase::Revising
        || h.actor != state.session.id
        || h.review_id != cp.summary.review_id
        || h.step != cp.step
    {
        return None;
    }
    let (next_id, arguments) = state
        .entries
        .iter()
        .rev()
        .take_while(|entry| entry.id() != owner)
        .filter_map(|entry| {
            let StoredEntry::Other(log) = entry else {
                return None;
            };
            let Entry::ChildTool {
                call,
                review: Some(child),
                ..
            } = log.as_ref()
            else {
                return None;
            };
            if child.handoff != h.id
                || child.assistant != owner
                || child.outer != outer
                || call.parent_tool_call_id != outer
                || call.status != ToolStatus::Completed
            {
                return None;
            }
            call.id
                .strip_prefix(outer)?
                .strip_prefix(':')?
                .parse::<u32>()
                .ok()
                .map(|n| (u64::from(n) + 1, child.arguments.as_ref()))
        })
        .max_by_key(|(n, _)| *n)?;
    Some(ToolWait::Execute {
        next_id: Some(next_id),
        arguments: arguments.cloned(),
    })
}

/// 只从本次助手消息的成功子结果恢复。脚本重放仍须逐个匹配原操作并通过当前权限检查。
pub(super) async fn replay(
    ctx: &ToolCtx,
    journal: &Journal,
    request: &HostRequest,
) -> Result<(Replay, Option<String>), ScriptError> {
    let recorded = journal.load(request).await?;
    let Operation::Tool { name, arguments } = &request.operation else {
        return Ok((recorded, None));
    };
    if !matches!(name.as_str(), "plan" | "exit_plan")
        && !crate::tools::plan::is_plan_edit(name, arguments)
    {
        return Ok((recorded, None));
    }
    let state = ctx.state.lock().await;
    if !state.review_revision() {
        return Ok((recorded, None));
    }
    let handoff = state
        .review
        .as_ref()
        .and_then(|cp| cp.handoff.as_ref())
        .ok_or_else(mismatch)?;
    let owner = ctx.tool_owner.as_deref().ok_or_else(mismatch)?;
    let id = format!("{}:{}", ctx.tool_call_id, request.id);
    let mut matches = state
        .entries
        .iter()
        .rev()
        .take_while(|e| e.id() != owner)
        .filter_map(|e| match e {
            StoredEntry::Other(log) => match log.as_ref() {
                Entry::ChildTool {
                    call,
                    review: Some(child),
                    ..
                } if call.id == id => Some((call, child)),
                _ => None,
            },
            _ => None,
        });
    let Some((call, child)) = matches.next() else {
        if matches!(recorded, Replay::Completed(Ok(_), ..)) {
            return Err(mismatch());
        }
        return Ok((recorded, None));
    };
    if matches.next().is_some()
        || call.status != ToolStatus::Completed
        || child.assistant != owner
        || child.outer != ctx.tool_call_id
        || child.handoff != handoff.id
        || call.parent_tool_call_id != child.outer
        || child.operation.id != id
        || child.arguments != journal.outer_arguments
        || child.operation.name != *name
        || call.name != *name
        || child.operation.arguments != call.arguments
        || serde_json::from_str::<Value>(&call.arguments).ok().as_ref() != Some(arguments)
    {
        return Err(mismatch());
    }
    let end = (name == "exit_plan").then(|| call.result.clone());
    let result = child.result.clone();
    drop(state);
    let recorded = match recorded {
        Replay::Completed(Ok(ref value), ..) if value == &result => recorded,
        Replay::Unknown | Replay::New => {
            let operation = serde_json::to_value(&request.operation).map_err(|_| mismatch())?;
            let access = vec![ReplayAccess::capture(ctx, name, arguments, &operation)];
            let result = Ok(result);
            if !super::access::permits(ctx, &request.operation, &access, &result, true).await {
                return Err(error(
                    "E_REPLAY_ACCESS",
                    "Current permissions do not allow revision replay.",
                ));
            }
            journal
                .complete_revision(request.id, &operation, &result, &access)
                .await?;
            Replay::Completed(result, Vec::new(), access)
        }
        _ => return Err(mismatch()),
    };
    Ok((recorded, end))
}

pub(crate) async fn exit_commit(ctx: &ToolCtx) -> Result<Option<TurnCommit>, crate::CoreError> {
    let state = ctx.state.lock().await;
    if !state.review_revision() {
        return Ok(None);
    }
    let h = state
        .review
        .as_ref()
        .and_then(|cp| cp.handoff.as_ref())
        .ok_or_else(conflict)?;
    let owner = ctx.tool_owner.as_deref().ok_or_else(conflict)?;
    let mut exits = state
        .entries
        .iter()
        .rev()
        .take_while(|e| e.id() != owner)
        .filter_map(|item| match item {
            StoredEntry::Other(log) => match log.as_ref() {
                Entry::ChildTool {
                    call,
                    review: Some(child),
                    ..
                } if call.name == "exit_plan"
                    && call.status == ToolStatus::Completed
                    && child.outer == ctx.tool_call_id
                    && child.assistant == owner
                    && child.handoff == h.id =>
                {
                    Some(call)
                }
                _ => None,
            },
            _ => None,
        });
    let exit = exits.next().ok_or_else(conflict)?;
    if exits.next().is_some() {
        return Err(conflict());
    }
    Ok(Some(TurnCommit::ReviewExit {
        handoff: h.id.clone(),
        assistant: owner.to_owned(),
        call: ctx.tool_call_id.clone(),
        child: exit.id.clone(),
    }))
}
