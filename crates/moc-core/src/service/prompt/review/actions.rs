//! 同一提交可以经历拒绝、恢复或新审查；计划版本和轮号都不足以标识一次确认。
use super::*;
use moc_i18n::t;

pub(super) fn legacy_failure(cp: &ReviewCheckpoint) -> bool {
    cp.contract == ReviewContract::Legacy
        && cp.summary.phase == Phase::Failed
        && (cp.summary.detail == "Review could not verify all required evidence."
            || cp.step == Phase::Failed
                && cp.round.as_ref().is_some_and(|r| !r.limitations.is_empty()))
}

fn action(state: &SessionState, plan: &PlanInfo) -> Option<PlanReviewAction> {
    let mut submission = None;
    let mut checkpoint = None;
    let mut source = None;
    for item in state.entries.iter().rev() {
        let StoredEntry::Other(entry) = item else {
            continue;
        };
        match entry.as_ref() {
            Entry::Plan {
                id,
                plan_id,
                status: PlanStatus::Submitted,
                ..
            } if plan_id == &plan.plan_id && submission.is_none() => submission = Some(id),
            Entry::PlanReview {
                id, checkpoint: cp, ..
            } if cp.summary.plan_id.as_ref() == Some(&plan.plan_id) && source.is_none() => {
                checkpoint.get_or_insert(id);
                let s = &cp.summary;
                if matches!(s.phase, Phase::Passed | Phase::Impossible) {
                    return None;
                }
                if s.phase == Phase::NeedsInput
                    || legacy_failure(cp)
                    || s.checks.is_some_and(|c| c.pending > 0 || c.needs_input > 0)
                {
                    source = Some(s);
                }
            }
            _ => {}
        }
        if source.is_some() && submission.is_some() {
            break;
        }
    }
    let s = source?;
    Some(PlanReviewAction {
        session_id: state.session.id.clone(),
        plan_id: plan.plan_id.clone(),
        version: plan.version,
        submission: submission?.clone(),
        checkpoint: checkpoint?.clone(),
        review_id: s.review_id.clone(),
        round: s.round,
    })
}

fn stale() -> RpcError {
    invalid(t!("core.err.review_stale").into_owned())
}

pub(crate) fn authorize(
    state: &SessionState,
    plan: &PlanInfo,
    params: &SessionPlanApproveParams,
) -> Result<(), RpcError> {
    if matches!(params.action, PlanAction::Reject | PlanAction::Restore) {
        return if params.accept_risk.is_none() {
            Ok(())
        } else {
            Err(stale())
        };
    }
    let required = action(state, plan);
    if required.is_some() && params.accept_risk.is_none() {
        return Err(invalid(t!("core.err.review_risk").into_owned()));
    }
    if required != params.accept_risk || required.is_some() && state.plans.last() != Some(plan) {
        return Err(stale());
    }
    Ok(())
}

pub(super) fn supplement(
    state: &SessionState,
    plan_id: &str,
    p: PlanReviewSupplement,
    op: &OperationContext,
) -> Result<ReviewCheckpoint, RpcError> {
    let plan = state
        .plans
        .last()
        .filter(|plan| {
            state.plan_active && plan.plan_id == plan_id && plan.status == PlanStatus::Submitted
        })
        .ok_or_else(stale)?;
    let cp = state
        .review
        .as_deref()
        .filter(|cp| {
            cp.contract == ReviewContract::Evidence
                && cp.summary.phase == Phase::NeedsInput
                && cp.owner == state.session.id
                && cp.summary.plan_id.as_deref() == Some(plan_id)
                && cp.summary.review_id == p.action.review_id
                && cp.handoff.is_none()
        })
        .ok_or_else(stale)?;
    if action(state, plan).as_ref() != Some(&p.action) {
        return Err(stale());
    }
    let text = p.text.trim();
    if text.is_empty() {
        return Err(invalid(t!("core.err.review_input").into_owned()));
    }
    let ids = Ledger::load(&state.entries, cp).input_ids();
    if ids.is_empty() {
        return Err(stale());
    }
    let mut next = cp.clone();
    let counts = next.summary.checks.as_mut().ok_or_else(stale)?;
    counts.pending += counts.needs_input;
    counts.needs_input = 0;
    next.round.as_mut().ok_or_else(stale)?.supplement = Some(PlanReviewInput {
        ids,
        text: text.into(),
    });
    next.step = Phase::Revising;
    next.summary.phase = next.step;
    next.summary.activity = None;
    next.summary.agent_id = None;
    next.summary.detail.clear();
    next.operation.clone_from(&op.operation_id);
    Ok(next)
}

/// 历史查询只读取已交付的结果，不启动子会话、不封存候选或结算用量。
pub(crate) async fn details(
    inner: &CoreInner,
    state: &SessionState,
    plan_id: Option<&str>,
) -> Vec<PlanReview> {
    let mut reviews = history(&state.entries, plan_id);
    if let Some(plan) = state
        .plans
        .last()
        .filter(|p| p.status == PlanStatus::Submitted && plan_id.is_none_or(|id| id == p.plan_id))
        && let Some(token) = action(state, plan)
        && let Some(review) = reviews
            .iter_mut()
            .find(|r| r.summary.review_id == token.review_id)
    {
        review.action = Some(token);
    }
    for review in &mut reviews {
        if review.summary.phase != Phase::Failed || review.summary.checks.is_some() {
            continue;
        }
        let Some(cp) = state
            .entries
            .iter()
            .rev()
            .find_map(|item| match item {
                StoredEntry::Other(entry) => match entry.as_ref() {
                    Entry::PlanReview { checkpoint, .. }
                        if checkpoint.summary.review_id == review.summary.review_id =>
                    {
                        Some(checkpoint.as_ref())
                    }
                    _ => None,
                },
                _ => None,
            })
            .filter(|cp| legacy_failure(cp))
        else {
            continue;
        };
        review.summary.detail = t!("core.err.review_legacy").into_owned();
        review.recovery = Some(
            if cp.handoff.is_none()
                && review
                    .rounds
                    .last()
                    .is_some_and(|r| r.round == cp.summary.round && !r.limitations.is_empty())
            {
                PlanReviewRecovery::LegacyLimitations
            } else if let Some((summary, round)) = handoff::legacy_report(inner, state, cp).await {
                review.summary = summary;
                review.rounds.push(round);
                PlanReviewRecovery::FromChild
            } else {
                PlanReviewRecovery::Unavailable
            },
        );
    }
    reviews
}
