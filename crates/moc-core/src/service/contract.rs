//! 契约与提交同条写入，审批标识只由日志中的不可变身份构成。
use super::prompt::review;
use crate::session::{
    entries::{Entry, EntryPayload, PlanActivity, UserInput},
    state::SessionState,
    stored::StoredEntry,
};
use moc_protocol::{
    PlanAcceptance, PlanApproval, PlanContract, PlanInfo, PlanRunStatus, PlanStatus, PlanStrategy,
    RpcError, SessionPlanContractParams, SessionPlanContractResult,
};

pub(crate) fn activity(activity: PlanActivity) -> EntryPayload {
    EntryPayload::PlanActivity {
        activity: Box::new(activity),
    }
}

fn checklist(body: &str) -> Result<Vec<PlanAcceptance>, String> {
    let mut out = Vec::new();
    let mut header = None;
    let mut fence = None;
    for (i, raw) in body.lines().enumerate() {
        let line = i as u32 + 1;
        let text = raw.trim();
        if text.is_empty() {
            continue;
        }
        if let Some((c, n)) = fence {
            if text.chars().all(|x| x == c) && text.len() >= n {
                fence = None;
            }
            continue;
        }
        if matches!(raw.trim_end(), "## 验收" | "## Acceptance") {
            if header.replace(line).is_some() {
                return Err(format!("Line {line}: duplicate acceptance section"));
            }
            continue;
        }
        if header.is_none() {
            if let Some(c @ ('~' | '`')) = text.chars().next() {
                let n = text.chars().take_while(|x| *x == c).count();
                if n >= 3 {
                    fence = Some((c, n));
                }
            }
            continue;
        }
        let err = || {
            format!(
                "Line {line}: use a unique '- [ ] step ⇒ expected' with distinct nonempty fields"
            )
        };
        let (a, b) = raw
            .strip_prefix("- [ ] ")
            .and_then(|x| x.split_once('⇒'))
            .ok_or_else(err)?;
        let (step, expected) = (a.trim(), b.trim());
        if step.trim_start_matches("[post-delivery]").trim().is_empty()
            || expected.is_empty()
            || expected.contains('⇒')
            || step == expected
            || out
                .iter()
                .any(|x: &PlanAcceptance| x.step == step && x.expected == expected)
        {
            return Err(err());
        }
        if out.len() >= 128 || raw.len() > 4096 {
            return Err(format!("Line {line}: at most 128 items, 4096 bytes each"));
        }
        out.push(PlanAcceptance {
            line,
            step: step.into(),
            expected: expected.into(),
        });
    }
    if out.is_empty() {
        return Err(format!(
            "Line {}: end the plan with ## Acceptance or ## 验收 and one '- [ ] step ⇒ expected' per line",
            header.unwrap_or(body.lines().count() as u32 + 1)
        ));
    }
    Ok(out)
}

pub(crate) fn requirements(state: &SessionState) -> String {
    state
        .entries
        .iter()
        .rev()
        .find_map(|item| match item {
            StoredEntry::Message {
                entry, user_input, ..
            } if entry.is_plain_user() => match user_input {
                Some(UserInput::Manual) | None => Some(entry.message.text().to_string()),
                Some(UserInput::BeforeSkill(s)) => Some(s.clone()),
                _ => None,
            },
            StoredEntry::Other(e) => match e.as_ref() {
                Entry::PlanFeedback {
                    annotations, note, ..
                } => Some(serde_json::json!({"annotations":annotations,"note":note}).to_string()),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_default()
}

pub(crate) fn freeze(
    state: &SessionState,
    plan: &PlanInfo,
    recommendation: Option<PlanStrategy>,
) -> Result<Box<PlanContract>, String> {
    let acceptance = checklist(&plan.markdown)?;
    if state.planning_strategy != PlanStrategy::Normal
        && state.review_turn.is_none()
        && state.research.as_ref().is_none_or(|r| {
            r.reports.len() != 2 || r.round != crate::agents::planning::round(state)
        })
    {
        return Err("Call plan(research=scope) for this planning strategy and compare both reports before submitting.".into());
    }
    let recommended_execution_strategy =
        recommendation.ok_or("Provide recommended_execution_strategy for this version")?;
    Ok(Box::new(PlanContract {
        source_session_id: state.session.id.clone(),
        plan_id: plan.plan_id.clone(),
        version: plan.version,
        planning_strategy: state.planning_strategy,
        recommended_execution_strategy,
        requirements: requirements(state),
        decisions: state.grill_decisions.clone(),
        acceptance,
    }))
}

pub(crate) fn approval(state: &SessionState, plan: &PlanInfo) -> Option<PlanApproval> {
    let mut latest = None;
    for item in state.entries.iter().rev() {
        let StoredEntry::Other(e) = item else {
            continue;
        };
        match e.as_ref() {
            Entry::PlanReview { id, checkpoint, .. }
                if latest.is_none()
                    && checkpoint.summary.plan_id.as_ref() == Some(&plan.plan_id) =>
            {
                latest = Some((id, checkpoint))
            }
            Entry::Plan {
                id,
                contract: Some(c),
                plan_id,
                version,
                status: PlanStatus::Submitted,
                ..
            } if plan_id == &plan.plan_id && *version == plan.version => {
                let mut contract = (**c).clone();
                if let Some((_, cp)) = latest
                    && let Some(round) = &cp.round
                {
                    for a in round.checks.iter().filter_map(|x| x.acceptance.as_ref()) {
                        if a.line > 0
                            && plan
                                .markdown
                                .lines()
                                .nth(a.line as usize - 1)
                                .is_some_and(|l| l.contains(&a.step) && l.contains(&a.expected))
                            && !contract.acceptance.contains(a)
                        {
                            contract.acceptance.push(a.clone());
                        }
                    }
                }
                let snapshot = serde_json::json!([
                    state.session.id,
                    id,
                    plan.version,
                    plan.status,
                    latest.map(|x| x.0)
                ])
                .to_string();
                return Some(PlanApproval {
                    contract,
                    snapshot,
                    risk: review::action(state, plan),
                });
            }
            _ => {}
        }
    }
    None
}

/// 记录执行结果。验收清单指导检查，队列是否继续由执行策略决定。
pub(crate) async fn settle(
    inner: &super::CoreInner,
    record: &crate::session::SessionRecord,
    success: bool,
) -> Result<(), RpcError> {
    let Some(mut run) = record.state.lock().await.active_plan_run().cloned() else {
        return Ok(());
    };
    run.status = if success {
        PlanRunStatus::Completed
    } else {
        PlanRunStatus::Paused
    };
    run.reason = (!success).then(|| "execution_incomplete".into());
    run.results.clear();
    let session_id = run.target_session_id.clone();
    inner
        .sessions
        .append(&session_id, activity(PlanActivity::Run(run)))
        .await
        .map_err(super::to_rpc)?;
    Ok(())
}

pub(crate) async fn query(
    inner: &super::CoreInner,
    p: SessionPlanContractParams,
) -> Result<SessionPlanContractResult, RpcError> {
    let record = inner
        .sessions
        .get(&p.session_id)
        .await
        .map_err(super::to_rpc)?;
    let s = record.state.lock().await;
    Ok(SessionPlanContractResult {
        sequence: s.entries.len() as u64,
        planning_strategy: s.planning_strategy,
        approvals: s
            .plans
            .iter()
            .filter(|x| {
                x.status.can_approve() && (p.plan_ids.is_empty() || p.plan_ids.contains(&x.plan_id))
            })
            .filter_map(|x| approval(&s, x))
            .collect(),
        run: s.plan_run.clone(),
        research: s.research.clone(),
        available: PlanStrategy::ALL.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_acceptance() {
        let body = "~~~
## Acceptance
~~~
## 验收
- [ ] A ⇒ B
- [ ] C ⇒ D";
        let a = checklist(body).unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].line, 6);
        for bad in [
            "## 验收",
            "A",
            "- [ ] A ⇒ B",
            "- [ ] A ⇒ A",
            "- [ ] x ⇒ y ⇒ z",
        ] {
            assert!(checklist(&format!("{body}\n{bad}")).is_err())
        }
    }
}
