//! 父检查点是派发凭据。只接受指定执行会话在派发锚点后写入的输入、用量和交付。
use super::*;
use crate::session::entries::{
    DeliveryRoute, ReviewHandoff, ReviewInput, ReviewOrigin, ReviewUsage, TurnCommit,
};
use moc_i18n::t;

pub(super) fn conflict(reason: &str) -> RpcError {
    invalid(t!("core.err.review_retry_conflict", reason = reason).into_owned())
}
pub(super) fn input_error() -> RpcError {
    conflict(&t!("core.err.review_evidence_input"))
}
pub(super) fn plan_error() -> RpcError {
    conflict(&t!("core.err.review_evidence_plan"))
}
fn actor_error() -> RpcError {
    conflict(&t!("core.err.review_evidence_actor"))
}
fn delivery_error() -> RpcError {
    conflict(&t!("core.err.review_evidence_delivery"))
}

pub(super) fn after<'a>(
    entries: &'a [StoredEntry],
    anchor: &str,
) -> Result<&'a [StoredEntry], RpcError> {
    let mut matches = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.id() == anchor);
    let (index, _) = matches.next().ok_or_else(input_error)?;
    if matches.next().is_some() {
        return Err(input_error());
    }
    Ok(&entries[index + 1..])
}

/// 旧检查点没有尾锚。先找这一阶段的第一条检查点，不能拿重启后刚补写的状态作锚。
fn stage_start<'a>(
    state: &'a SessionState,
    cp: &ReviewCheckpoint,
) -> Result<(&'a str, u64), RpcError> {
    state
        .entries
        .iter()
        .find_map(|entry| {
            let StoredEntry::Other(log) = entry else {
                return None;
            };
            let Entry::PlanReview { id, checkpoint, .. } = log.as_ref() else {
                return None;
            };
            (checkpoint.summary.review_id == cp.summary.review_id
                && checkpoint.step == cp.step
                && checkpoint.summary.round == cp.summary.round
                && checkpoint.summary.plan_id == cp.summary.plan_id)
                .then_some((id.as_str(), checkpoint.summary.tokens))
        })
        .ok_or_else(input_error)
}

/// 旧常驻审查者每完成一个非仲裁轮次恰有一条生成输入，且必须有对应交付。
fn legacy_tail(
    state: &SessionState,
    parent: &SessionState,
    cp: &ReviewCheckpoint,
) -> Result<String, RpcError> {
    let prior = if cp.step == Phase::Arbitrating {
        0
    } else {
        history(&parent.entries, None)
            .into_iter()
            .find(|r| r.summary.review_id == cp.summary.review_id)
            .ok_or_else(input_error)?
            .rounds
            .iter()
            .filter(|r| !r.arbitration)
            .count()
    };
    let mut tail = state.entries.first().ok_or_else(input_error)?.id();
    let (mut inputs, mut deliveries) = (0, 0);
    for entry in state.entries.iter() {
        match entry {
            StoredEntry::Message {
                entry, user_input, ..
            } if entry.is_plain_user() => {
                if !matches!(user_input, Some(UserInput::Generated)) || inputs != deliveries {
                    return Err(input_error());
                }
                inputs += 1;
            }
            StoredEntry::Other(log) if matches!(**log, Entry::AgentYield { .. }) => {
                deliveries += 1;
                if inputs != deliveries {
                    return Err(input_error());
                }
                if deliveries == prior {
                    tail = entry.id();
                }
            }
            _ => {}
        }
    }
    if deliveries < prior || inputs > prior + 1 {
        return Err(input_error());
    }
    Ok(tail.to_owned())
}

pub(super) async fn reserve(
    inner: &CoreInner,
    op: &OperationContext,
    cp: &mut ReviewCheckpoint,
    parent: &SessionState,
    state: &SessionState,
    plan: Option<&PlanInfo>,
    input: ReviewInput,
) -> Result<Box<ReviewHandoff>, PromptError> {
    let round = cp.summary.round + u32::from(cp.step != Phase::Revising);
    if let Some(h) = &cp.handoff {
        if h.actor != state.session.id || h.model != state.model {
            return Err(actor_error().into());
        }
        if h.review_id != cp.summary.review_id
            || h.round != round
            || h.step != cp.step
            || h.input != input
            || h.plan.as_ref() != plan
            || h.planner != cp.planner
            || h.reviewer != cp.reviewer
        {
            return Err(input_error().into());
        }
        return Ok(h.clone());
    }
    let legacy = !cp.journaled;
    let (parent_tail, base_tokens) = if legacy {
        stage_start(parent, cp)?
    } else {
        (parent.last_entry_id.as_str(), cp.summary.tokens)
    };
    let tail = if !legacy {
        state.last_entry_id.clone()
    } else if cp.step == Phase::Revising {
        parent_tail.to_owned()
    } else {
        legacy_tail(state, parent, cp)?
    };
    let h = Box::new(ReviewHandoff {
        id: crate::ids::entry_id(),
        review_id: cp.summary.review_id.clone(),
        step: cp.step,
        round,
        actor: state.session.id.clone(),
        model: state.model.clone(),
        tail,
        parent_tail: parent_tail.to_owned(),
        plan: plan.cloned(),
        input,
        legacy,
        planner: cp.planner.clone(),
        reviewer: cp.reviewer.clone(),
    });
    // 旧版挂起时可能已经按整轮结算。仅在累计值和一段已落账用量完全一致时承接游标。
    if legacy && cp.summary.tokens != base_tokens {
        let mut total = base_tokens;
        for entry in after(&state.entries, &h.tail)? {
            if let StoredEntry::Other(log) = entry
                && let Entry::Usage { usage, .. } = log.as_ref()
            {
                total += usage
                    .total_tokens
                    .unwrap_or(usage.input_tokens + usage.output_tokens);
                if total == cp.summary.tokens {
                    cp.usage_cursor = Some(ReviewUsage {
                        actor: h.actor.clone(),
                        handoff: h.id.clone(),
                        entry: entry.id().to_owned(),
                    });
                    break;
                }
            }
        }
        if total != cp.summary.tokens {
            return Err(input_error().into());
        }
    }
    cp.handoff = Some(h.clone());
    cp.journaled = true;
    save(&inner.sessions, op, cp).await?;
    Ok(h)
}

/// 实时投影不参加恢复结算。游标和父汇总同一条检查点提交，不改写会话总账。
pub(super) fn settle(
    inner: &CoreInner,
    config: &crate::ResolvedConfig,
    cp: &mut ReviewCheckpoint,
    h: &ReviewHandoff,
    entries: &[StoredEntry],
) -> Result<(), RpcError> {
    let mut pending = after(entries, &h.tail)?;
    if let Some(cursor) = cp.usage_cursor.as_ref().filter(|c| c.handoff == h.id) {
        if cursor.actor != h.actor {
            return Err(actor_error());
        }
        pending = after(pending, &cursor.entry)?;
    }
    for entry in pending {
        if let StoredEntry::Other(log) = entry
            && let Entry::Usage { model, usage, .. } = log.as_ref()
        {
            let price = inner.pricing.resolve_usage_selector(config, model);
            Progress::charge(&mut cp.summary, *usage, price.as_ref());
            cp.usage_cursor = Some(ReviewUsage {
                actor: h.actor.clone(),
                handoff: h.id.clone(),
                entry: entry.id().to_owned(),
            });
        }
    }
    Ok(())
}

/// 旧版可能已被本次交接替换；返回冻结的旧版本，写入来源在 commit_plans 逐条核验。
pub(super) fn baseline(
    state: &SessionState,
    cp: &ReviewCheckpoint,
) -> Result<Option<PlanInfo>, RpcError> {
    if !state.plan_active || cp.owner != state.session.id {
        return Err(plan_error());
    }
    let plan = match &cp.handoff {
        Some(h) => h.plan.clone(),
        None => state
            .plans
            .iter()
            .find(|p| Some(&p.plan_id) == cp.summary.plan_id.as_ref())
            .cloned(),
    };
    if plan.as_ref().map(|p| &p.plan_id) != cp.summary.plan_id.as_ref() {
        return Err(plan_error());
    }
    if let Some(base) = plan.as_ref() {
        let current = state
            .plans
            .iter()
            .find(|p| p.plan_id == base.plan_id)
            .ok_or_else(plan_error)?;
        let mut expected = base.clone();
        expected.status = current.status;
        if expected != *current
            || base.status != PlanStatus::Submitted
            || (current.status != PlanStatus::Submitted
                && !(current.status == PlanStatus::Superseded && cp.handoff.is_some()))
        {
            return Err(plan_error());
        }
    }
    Ok(plan)
}

pub(super) fn plan_delta<'a>(
    parent: &'a SessionState,
    h: &ReviewHandoff,
) -> Result<Vec<&'a Entry>, RpcError> {
    let mut plans = Vec::new();
    for entry in after(&parent.entries, &h.parent_tail)? {
        match entry {
            StoredEntry::Other(log) => match log.as_ref() {
                Entry::Plan { .. } => plans.push(log.as_ref()),
                Entry::PlanFeedback { .. } | Entry::ResetBoundary { .. } => {
                    return Err(plan_error());
                }
                Entry::PlanReview { checkpoint, .. }
                    if checkpoint.summary.review_id != h.review_id =>
                {
                    return Err(plan_error());
                }
                _ => {}
            },
            StoredEntry::Message { entry, .. } if entry.is_plain_user() => {
                return Err(input_error());
            }
            _ => {}
        }
    }
    Ok(plans)
}

/// 只允许已提交前缀。先校验整个前缀，再按原 ID 补写后缀，不能为恢复分配另一个版本。
pub(super) async fn commit_plans(
    inner: &CoreInner,
    op: &OperationContext,
    parent: &SessionState,
    h: &ReviewHandoff,
    delivery: String,
    next: Option<&PlanInfo>,
    supersede: bool,
    contract: Option<&moc_protocol::PlanContract>,
) -> Result<(), PromptError> {
    let origin = ReviewOrigin {
        review_id: h.review_id.clone(),
        handoff: h.id.clone(),
        base: h.plan.as_ref().map(|p| (p.plan_id.clone(), p.version)),
        delivery,
    };
    let expected: Vec<_> = next
        .into_iter()
        .map(|p| (p, PlanStatus::Submitted))
        .chain(
            h.plan
                .iter()
                .filter(|_| supersede)
                .map(|p| (p, PlanStatus::Superseded)),
        )
        .collect();
    let committed = plan_delta(parent, h)?;
    if committed.len() > expected.len() {
        return Err(plan_error().into());
    }
    for (entry, (plan, target)) in committed.iter().zip(&expected) {
        let Entry::Plan {
            plan_id,
            title,
            markdown,
            path,
            version,
            status,
            previous_plan_id,
            review,
            contract: stored,
            ..
        } = entry
        else {
            unreachable!()
        };
        if *plan_id != plan.plan_id
            || *title != plan.title
            || *markdown != plan.markdown
            || *path != plan.path
            || *version != plan.version
            || *status != *target
            || *previous_plan_id != plan.previous_plan_id
            || review.as_deref() != Some(&origin)
            || (*target == PlanStatus::Submitted && stored.as_deref() != contract)
        {
            return Err(plan_error().into());
        }
    }
    for (plan, status) in expected.into_iter().skip(committed.len()) {
        let mut payload = EntryPayload::plan(plan, status);
        if status == PlanStatus::Submitted
            && let EntryPayload::Plan { contract: slot, .. } = &mut payload
        {
            *slot = contract.cloned().map(Box::new);
        }
        let EntryPayload::Plan { review, .. } = &mut payload else {
            unreachable!()
        };
        *review = Some(Box::new(origin.clone()));
        inner.sessions.append(&op.session_id, payload).await?;
        let plan = PlanInfo {
            status,
            ..plan.clone()
        };
        op.emit(if status == PlanStatus::Submitted {
            SessionUpdate::PlanSubmitted { plan }
        } else {
            SessionUpdate::PlanUpdated { plan }
        });
    }
    Ok(())
}

enum Evidence {
    New,
    Resume,
    Delivered(serde_json::Value, String),
}

fn evidence(h: &ReviewHandoff, entries: &[StoredEntry]) -> Result<Evidence, RpcError> {
    let ReviewInput::Reviewer { task, .. } = &h.input else {
        return Err(input_error());
    };
    let tail = after(entries, &h.tail)?;
    let mut input = None;
    let mut delivery = None;
    for (index, item) in tail.iter().enumerate() {
        match item {
            StoredEntry::Message {
                entry, user_input, ..
            } if entry.is_plain_user() => {
                if input.is_some()
                    || entry.message.text() != *task
                    || !matches!(user_input, Some(UserInput::Generated))
                {
                    return Err(input_error());
                }
                input = Some(&entry.id);
            }
            StoredEntry::Other(log) => match log.as_ref() {
                Entry::AgentYield {
                    id,
                    candidate,
                    result: Some(result),
                    report,
                    ..
                } => {
                    if delivery.is_some() || input.is_none() {
                        return Err(delivery_error());
                    }
                    let key = match candidate {
                        Some(key) if tail[..index].iter().any(|entry| entry.id() == key && matches!(entry.turn(),
                            Some(TurnCommit::Candidate { input: source, yielded: Some(value), route: Some(DeliveryRoute::Local), .. })
                            if (Some(source) == input || h.legacy) && value.result.as_ref() == Some(result) && &value.report == report)) => key,
                        None if h.legacy => id,
                        _ => return Err(delivery_error()),
                    };
                    delivery = Some(Evidence::Delivered(
                        result.clone(),
                        format!("{}:{key}", h.actor),
                    ));
                }
                Entry::AgentYield { .. } | Entry::ResetBoundary { .. } => {
                    return Err(delivery_error());
                }
                _ => {}
            },
            _ => {}
        }
    }
    if let Some(delivered) = delivery {
        return Ok(delivered);
    }
    if super::super::retry::stored_turn_completed(tail) {
        return Err(delivery_error());
    }
    if input.is_some() {
        return Ok(Evidence::Resume);
    }
    if tail.iter().any(|item| {
        item.message_entry().is_some_and(|m| {
            matches!(
                m.message.role,
                moc_llm::Role::Assistant | moc_llm::Role::Tool
            )
        })
    }) {
        return Err(input_error());
    }
    Ok(Evidence::New)
}

pub(super) async fn ask(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    parent: &SessionState,
    cp: &mut ReviewCheckpoint,
    plan: Option<&PlanInfo>,
    prior: &Ledger,
) -> Result<(Report, String), PromptError> {
    let arbitration = cp.step == Phase::Arbitrating;
    let assigned = if arbitration {
        cp.handoff.as_ref().map(|h| &h.actor).or_else(|| {
            (!cp.journaled)
                .then_some(cp.summary.agent_id.as_ref())
                .flatten()
                .filter(|id| Some(*id) != cp.child.as_ref())
        })
    } else {
        cp.child.as_ref()
    };
    let id = if let Some(id) = assigned {
        id.clone()
    } else {
        if cp.handoff.is_some() || (!cp.journaled && cp.summary.agent_id.is_some() && !arbitration)
        {
            return Err(actor_error().into());
        }
        let info = reviewer::create(
            inner,
            &op.session_id,
            (!cp.summary.model.is_empty()).then(|| cp.summary.model.clone()),
            cp.contract,
        )
        .await?;
        if !arbitration {
            cp.child = Some(info.id.clone());
        }
        info.id
    };
    let record = inner.sessions.get(&id).await.map_err(|_| actor_error())?;
    let lock = record.try_prompt_lock()?;
    inner.runtime(&id).await.wait_agent_finish().await;
    inner
        .sessions
        .ensure_write_lease(&id, &record, &op.capabilities.frontend)
        .await?;
    let state = record.state.lock().await.clone();
    let info = state.session_info();
    if info.parent_session_id.as_deref() != Some(&op.session_id)
        || info.agent_preset.as_deref() != Some(crate::agents::preset::PLAN_REVIEWER)
        || (!cp.summary.model.is_empty() && cp.summary.model != info.model)
        || reviewer::tracked(state.agent.as_ref()) != (cp.contract == ReviewContract::Evidence)
        || record.retired_actor()
        || inner
            .sessions
            .orphan_marks(&op.session_id)
            .await
            .contains(&id)
        || arbitration && cp.child.as_ref() == Some(&id)
    {
        return Err(actor_error().into());
    }
    inner.sessions.ensure_transcript_header(&record).await?;
    cp.summary.agent_id = Some(id.clone());
    cp.summary.model.clone_from(&info.model);
    let goals = requirements(parent);
    let task = reviewer_task(cp, plan, prior, &goals);
    let h = reserve(
        inner,
        op,
        cp,
        parent,
        &state,
        plan,
        ReviewInput::Reviewer {
            task: task.clone(),
            requirements: goals.clone(),
        },
    )
    .await?;
    let changed = !plan_delta(parent, &h)?.is_empty();
    crate::agents::delivery::seal(inner, &id, &record).await?;
    let entries = record.state.lock().await.entries.clone();
    let config = inner.project_config(Path::new(&info.cwd))?;
    let evidence = evidence(&h, &entries)?;
    settle(inner, &config, cp, &h, &entries)?;
    let (value, key) = match evidence {
        Evidence::Delivered(result, key) => (result, key),
        pending => {
            if changed {
                return Err(plan_error().into());
            }
            let dir = record.paths.plans();
            resource(&dir, "requirements", &goals).await?;
            if let Some(plan) = plan {
                resource(&dir, &plan.plan_id, &plan.markdown).await?;
            }
            let progress = Progress::new(inner, op, &cp.summary, &info.model, &config);
            let result = reviewer::run(
                inner,
                op,
                &info,
                lock,
                matches!(pending, Evidence::New).then_some(task),
                progress,
            )
            .await;
            let entries = record.state.lock().await.entries.clone();
            settle(inner, &config, cp, &h, &entries)?;
            if op.cancel.is_cancelled() {
                return Err(crate::CoreError::Cancelled.into());
            }
            if let Some(meta) = inner
                .runtime(&op.session_id)
                .await
                .pending_suspend
                .lock()
                .as_ref()
            {
                return Err(invalid(meta.detail.as_deref().unwrap_or("Review suspended.")).into());
            }
            result?;
            let Evidence::Delivered(value, key) = self::evidence(&h, &entries)? else {
                return Err(delivery_error().into());
            };
            (value, key)
        }
    };
    let report = report::parse(value, cp, prior, plan)?;
    if changed && (report.impossible.is_none() || cp.planner.is_none()) {
        return Err(plan_error().into());
    }
    Ok((report, key))
}

/// 仅投影旧版失败时父记录尚未归并的末轮；不调用派发、封存或结算路径。
pub(super) async fn legacy_report(
    inner: &CoreInner,
    parent: &SessionState,
    cp: &ReviewCheckpoint,
) -> Option<(PlanReviewSummary, PlanReviewRound)> {
    let h = cp.handoff.as_deref()?;
    let ReviewInput::Reviewer {
        task,
        requirements: goals,
    } = &h.input
    else {
        return None;
    };
    let plan = h.plan.as_ref()?;
    if cp.contract != ReviewContract::Legacy
        || cp.owner != parent.session.id
        || h.actor == cp.owner
        || !h.actor.starts_with(crate::ids::REVIEW_PREFIX)
        || h.review_id != cp.summary.review_id
        || h.step != cp.step
        || h.round != cp.summary.round + 1
        || h.planner != cp.planner
        || h.reviewer != cp.reviewer
        || h.model != cp.summary.model
        || Some(&h.actor) != cp.summary.agent_id.as_ref()
        || (cp.child.as_ref() == Some(&h.actor)) == (h.step == Phase::Arbitrating)
        || Some(&plan.plan_id) != cp.summary.plan_id.as_ref()
        || plan.status != PlanStatus::Submitted
    {
        return None;
    }
    let tail = after(&parent.entries, &h.parent_tail).ok()?;
    let mut frozen = parent.clone();
    frozen.entries = Arc::new(parent.entries[..parent.entries.len() - tail.len()].to_vec());
    let original = frozen.entries.iter().rev().find_map(|entry| match entry {
        StoredEntry::Other(log) => match log.as_ref() {
            Entry::Plan {
                plan_id,
                version,
                markdown,
                title,
                path,
                status,
                ..
            } if plan_id == &plan.plan_id => Some((*status, *version, markdown, title, path)),
            _ => None,
        },
        _ => None,
    })?;
    let mut prior = Ledger::load(&frozen.entries, cp);
    if original
        != (
            plan.status,
            plan.version,
            &plan.markdown,
            &plan.title,
            &plan.path,
        )
        || &requirements(&frozen) != goals
        || &reviewer_task(cp, Some(plan), &prior, goals) != task
    {
        return None;
    }
    let child = inner.sessions.get(&h.actor).await.ok()?;
    let state = child.state.lock().await;
    if state.session.parent_session_id.as_ref() != Some(&cp.owner)
        || state.session.agent_preset.as_deref() != Some(crate::agents::preset::PLAN_REVIEWER)
        || state.model != h.model
        || reviewer::tracked(state.agent.as_ref())
    {
        return None;
    }
    let entries = after(&state.entries, &h.tail).ok()?;
    let mut candidates = entries
        .iter()
        .filter(|e| matches!(e.turn(), Some(TurnCommit::Candidate { .. })));
    let candidate = candidates.next()?;
    if candidates.next().is_some()
        || entries.iter().filter(|e| e.id() == candidate.id()).count() != 1
    {
        return None;
    }
    // 比原地恢复更严格：只读投影不能把缺少收件凭据的旧报告当成最终轮。
    let mut exact = h.clone();
    exact.legacy = false;
    let Evidence::Delivered(value, key) = evidence(&exact, &state.entries).ok()? else {
        return None;
    };
    let report = report::parse(value, cp, &prior, Some(plan)).ok()?;
    if report.limitations.is_empty() {
        return None;
    }
    let mut projection = cp.clone();
    report::commit(&mut projection, &mut prior, report, key);
    if projection.summary.open != 0 {
        return None;
    }
    Some((projection.summary, projection.round?))
}
