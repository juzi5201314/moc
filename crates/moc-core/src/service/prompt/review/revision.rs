//! 修订使用当前父操作；工作文件只是工具结果快照的可重建副本。
use super::*;
use crate::session::entries::{ReviewHandoff, ReviewInput, ReviewTurn, TurnCommit};
use moc_llm::Role;

fn conflict() -> RpcError {
    handoff::conflict(&moc_i18n::t!("core.err.review_evidence_revision"))
}

#[derive(Default)]
struct Revision {
    reminded: bool,
    turn: ReviewTurn,
    exit: Option<String>,
}

fn apply_snapshot(
    turn: &mut ReviewTurn,
    call: &moc_llm::ToolCall,
    snapshot: &ReviewTurn,
) -> Result<(), RpcError> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).map_err(|_| conflict())?;
    if call.name == "exit_plan" {
        let evidence = args.get("evidence").cloned().unwrap_or_else(|| json!([]));
        if snapshot
            .draft
            .as_ref()
            .map(|p| (&p.plan_id, &p.title, &p.markdown))
            != turn
                .draft
                .as_ref()
                .map(|p| (&p.plan_id, &p.title, &p.markdown))
            || snapshot.response.as_deref() != args["response"].as_str()
            || json!(snapshot.impossible) != args["impossible"]
            || json!(snapshot.evidence) != evidence
            || snapshot.contract.as_ref().is_some_and(|c| {
                json!(c.recommended_execution_strategy) != args["recommended_execution_strategy"]
            })
            || snapshot
                .impossible
                .as_ref()
                .is_some_and(|c| !reviewer::valid_claim(c))
            || snapshot.impossible.is_none()
                && snapshot
                    .response
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
        {
            return Err(conflict());
        }
    } else if call.name == "edit" {
        // 对冻结底版的无变化编辑没有工作副本，不能将其判为丢失快照。
        let target = match (&turn.draft, &snapshot.draft) {
            (None, None) => true,
            (Some(_), None) => false,
            (prior, Some(draft)) => {
                let base_id = prior
                    .as_ref()
                    .map(|p| &p.plan_id)
                    .or(draft.previous_plan_id.as_ref());
                draft.status == PlanStatus::Draft
                    && draft.version == 0
                    && prior.as_ref().is_none_or(|p| p.plan_id == draft.plan_id)
                    && base_id.is_some_and(|id| args["path"] == format!("local://{id}.md"))
            }
        };
        if !target
            || !crate::tools::plan::is_plan_edit(&call.name, &args)
            || !args["edits"].is_object()
            || snapshot.response.is_some()
            || snapshot.impossible.is_some()
            || !snapshot.evidence.is_empty()
        {
            return Err(conflict());
        }
    } else if call.name != "plan"
        || snapshot.draft.as_ref().is_none_or(|d| {
            d.status != PlanStatus::Draft
                || d.version != 0
                || turn
                    .draft
                    .as_ref()
                    .is_some_and(|previous| previous.plan_id != d.plan_id)
                || args["markdown"]
                    .as_str()
                    .is_some_and(|text| text != d.markdown)
                || args["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|title| title != d.title)
                || args["markdown"].is_string() == args["edits"].is_object()
        })
        || snapshot.response.is_some()
        || snapshot.impossible.is_some()
        || !snapshot.evidence.is_empty()
    {
        return Err(conflict());
    }
    turn.clone_from(snapshot);
    Ok(())
}
fn replay(
    entries: &[StoredEntry],
    h: &ReviewHandoff,
    message: &Message,
    stamp: &ReminderItem,
) -> Result<Revision, RpcError> {
    let mut result = Revision::default();
    let tail = handoff::after(entries, &h.tail)?;
    let mut calls = std::collections::HashSet::new();
    let mut pending_exit: Option<(&str, &str, &str)> = None;
    for (index, stored) in tail.iter().enumerate() {
        if let StoredEntry::Other(log) = stored
            && let Entry::ChildTool { call, review, .. } = log.as_ref()
        {
            let Some(child) = review else {
                if call.status == ToolStatus::Completed
                    && crate::tools::plan::review_call(&call.name, &call.arguments)
                {
                    return Err(conflict());
                }
                continue;
            };
            let owner = StoredEntry::tool_owner(&tail[..index]).ok_or_else(conflict)?;
            let mut outer = owner.message.tool_calls().filter(|c| c.id == child.outer);
            if !result.reminded
                || result.exit.is_some()
                || pending_exit.is_some()
                || child.handoff != h.id
                || child.assistant != owner.id
                || outer.next().is_none_or(|c| c.name != "execute")
                || outer.next().is_some()
                || child.outer != call.parent_tool_call_id
                || child.operation.id != call.id
                || child.operation.name != call.name
                || child.operation.arguments != call.arguments
                || call
                    .id
                    .strip_prefix(&format!("{}:", child.outer))
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_none()
                || !calls.insert((&owner.id, &call.id))
                || call.status != ToolStatus::Completed
            {
                return Err(conflict());
            }
            apply_snapshot(&mut result.turn, &child.operation, &child.snapshot)?;
            if call.name == "exit_plan" {
                pending_exit = Some((&owner.id, &child.outer, &call.id));
            }
            continue;
        }
        let Some(entry) = stored.message_entry() else {
            continue;
        };
        if entry
            .reminder
            .as_ref()
            .is_some_and(|r| r.items.iter().any(|i| i.key == stamp.key))
        {
            if result.reminded
                || !entry
                    .reminder
                    .as_ref()
                    .is_some_and(|r| r.items.as_slice() == [stamp.clone()])
                || entry.message != *message
                || !match stored.turn() {
                    Some(TurnCommit::ReviewReminder { handoff }) => *handoff == h.id,
                    None => h.legacy,
                    _ => false,
                }
            {
                return Err(handoff::input_error());
            }
            result.reminded = true;
            continue;
        }
        if !matches!(entry.message.role, Role::Assistant | Role::Tool) {
            continue;
        }
        if !result.reminded {
            return Err(conflict());
        }
        if entry.message.role != Role::Tool {
            if pending_exit.is_some() {
                return Err(conflict());
            }
            continue;
        }
        let Some(tool) = entry
            .tool
            .as_ref()
            .filter(|t| t.status == ToolStatus::Completed)
        else {
            continue;
        };
        let owner = StoredEntry::tool_owner(&tail[..index]).ok_or_else(conflict)?;
        let mut matching = owner
            .message
            .tool_calls()
            .filter(|c| c.id == tool.tool_call_id);
        let call = matching.next().ok_or_else(conflict)?;
        if call.name == "execute"
            && (pending_exit.is_some()
                || matches!(stored.turn(), Some(TurnCommit::ReviewExit { .. })))
        {
            let Some(TurnCommit::ReviewExit {
                handoff,
                assistant,
                call: id,
                child,
            }) = stored.turn()
            else {
                return Err(conflict());
            };
            let mut results = entry.message.tool_results();
            if pending_exit.take() != Some((assistant.as_str(), id.as_str(), child.as_str()))
                || *handoff != h.id
                || *assistant != owner.id
                || *id != call.id
                || matching.next().is_some()
                || entry.finish_reason != Some(FinishReason::Stop)
                || results
                    .next()
                    .is_none_or(|r| r.is_error || r.tool_call_id != call.id)
                || results.next().is_some()
                || result.exit.is_some()
            {
                return Err(conflict());
            }
            result.exit = Some(entry.id.clone());
            continue;
        }
        if !crate::tools::plan::review_call(&call.name, &call.arguments) {
            continue;
        }
        let mut results = entry.message.tool_results();
        if matching.next().is_some()
            || results
                .next()
                .is_none_or(|r| r.is_error || r.tool_call_id != call.id)
            || results.next().is_some()
            || result.exit.is_some()
            || pending_exit.is_some()
            || !calls.insert((&owner.id, &tool.tool_call_id))
        {
            return Err(conflict());
        }
        match stored.turn() {
            Some(TurnCommit::ReviewTool {
                handoff,
                assistant,
                call: id,
                snapshot,
            }) if *handoff == h.id && *assistant == owner.id && *id == call.id => {
                apply_snapshot(&mut result.turn, call, snapshot)?;
            }
            // 旧版没有草稿快照。只有未改稿的答复或独立证明可直接从成对调用恢复。
            None if h.legacy && call.name == "exit_plan" => {
                let args: serde_json::Value =
                    serde_json::from_str(&call.arguments).map_err(|_| conflict())?;
                result.turn.response = args["response"].as_str().map(str::to_owned);
                result.turn.impossible =
                    serde_json::from_value(args["impossible"].clone()).map_err(|_| conflict())?;
            }
            _ => return Err(conflict()),
        }
        if call.name == "exit_plan" {
            let turn = &result.turn;
            if entry.finish_reason != Some(FinishReason::Stop)
                || turn
                    .impossible
                    .as_ref()
                    .is_some_and(|c| !reviewer::valid_claim(c))
                || turn.impossible.is_none()
                    && turn.response.as_deref().is_none_or(|s| s.trim().is_empty())
            {
                return Err(conflict());
            }
            result.exit = Some(entry.id.clone());
        }
    }
    if result.exit.is_none() && super::super::retry::stored_turn_completed(tail) {
        return Err(conflict());
    }
    Ok(result)
}

fn validate_path(draft: &PlanInfo) -> Result<(), RpcError> {
    if draft
        .plan_id
        .strip_prefix("plan_")
        .is_none_or(|s| s.len() != 8 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
        || draft.path != format!("local://{}.md", draft.plan_id)
    {
        return Err(conflict());
    }
    Ok(())
}

async fn restore_file(record: &SessionRecord, turn: &ReviewTurn) -> Result<(), PromptError> {
    if let Some(draft) = &turn.draft {
        validate_path(draft)?;
        resource(&record.paths.plans(), &draft.plan_id, &draft.markdown).await?;
    }
    Ok(())
}

pub(super) async fn revise(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    record: &Arc<SessionRecord>,
    cp: &mut ReviewCheckpoint,
    state: &SessionState,
    plan: Option<&PlanInfo>,
    prior: &Ledger,
) -> Result<ReviewTurn, PromptError> {
    let text = revision_task(cp, plan, prior);
    let stamp = ReminderItem {
        key: reminder::key::PLAN_REVIEW.into(),
        digest: reminder::digest(&text),
    };
    let message = Message::custom(reminder::wrap(&text));
    let h = handoff::reserve(
        inner,
        op,
        cp,
        state,
        state,
        plan,
        ReviewInput::Revision { reminder: text },
    )
    .await?;
    let changes = handoff::plan_delta(state, &h)?;
    let config = inner.project_config(Path::new(&state.session.cwd))?;
    let mut revision = replay(&state.entries, &h, &message, &stamp)?;
    handoff::settle(inner, &config, cp, &h, &state.entries)?;
    if revision.exit.is_none() {
        if !changes.is_empty() {
            return Err(handoff::plan_error().into());
        }
        let run = if revision.reminded {
            restore_file(record, &revision.turn).await?;
            PromptRun::Retry
        } else {
            inner
                .sessions
                .append_turn(
                    &op.session_id,
                    EntryPayload::Reminder {
                        message: message.clone(),
                        items: vec![stamp.clone()],
                    },
                    TurnCommit::ReviewReminder {
                        handoff: h.id.clone(),
                    },
                )
                .await?;
            PromptRun::Wake
        };
        let mut revision_op = op.clone();
        revision_op.review = Some(Progress::new(inner, op, &cp.summary, &state.model, &config));
        record.state.lock().await.review_turn = Some(revision.turn);
        let outcome = run_prompt_locked(
            inner.clone(),
            &revision_op,
            params(op.session_id.clone()),
            record.clone(),
            run,
        )
        .await;
        let entries = {
            let mut current = record.state.lock().await;
            current.review_turn = None;
            current.entries.clone()
        };
        handoff::settle(inner, &config, cp, &h, &entries)?;
        outcome?;
        revision = replay(&entries, &h, &message, &stamp)?;
    }
    let exit = revision.exit.ok_or_else(conflict)?;
    let turn = revision.turn;
    let submitted = turn
        .draft
        .as_ref()
        .filter(|d| d.status == PlanStatus::Submitted);
    if cp.contract == ReviewContract::Evidence && turn.impossible.is_none() {
        prior
            .validate_answers(&turn.evidence, submitted.is_some())
            .map_err(invalid)?;
    }
    if let Some(draft) = submitted {
        let expected = state
            .plans
            .iter()
            .filter(|p| p.plan_id != draft.plan_id)
            .map(|p| p.version)
            .max()
            .unwrap_or_default()
            .saturating_add(1);
        if plan.is_some_and(|p| p.title == draft.title && p.markdown == draft.markdown)
            || turn.impossible.is_some()
            || draft.version != expected
            || draft.previous_plan_id.as_ref() != plan.map(|p| &p.plan_id)
            || (changes.is_empty() && state.plans.iter().any(|p| p.plan_id == draft.plan_id))
        {
            return Err(conflict().into());
        }
        restore_file(record, &turn).await?;
        if let Some(c) = &turn.contract
            && crate::service::contract::freeze(
                &state,
                draft,
                Some(c.recommended_execution_strategy),
            )
            .map_err(invalid)?
                != *c
        {
            return Err(conflict().into());
        }
    } else if let Some(draft) = &turn.draft {
        validate_path(draft)?;
        let path = record.paths.plans().join(format!("{}.md", draft.plan_id));
        if let Err(error) = tokio::fs::remove_file(path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(crate::CoreError::Io(error).into());
        }
    }
    // 双方均给出证明时，只有驱动器核对目标一致后才能替换旧计划。
    if turn.impossible.is_none() || cp.reviewer.is_none() {
        handoff::commit_plans(
            inner,
            op,
            state,
            &h,
            exit.clone(),
            submitted,
            submitted.is_some(),
            turn.contract.as_deref(),
        )
        .await?;
    }
    Ok(turn)
}
