//! 工具交付前与恢复交付时共用同一套核验，不能只靠模型遵守提示。
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub summary: String,
    pub findings: Vec<PlanFinding>,
    #[serde(default)]
    pub checks: Vec<PlanCheck>,
    #[serde(default)]
    pub limitations: Vec<String>,
    pub impossible: Option<PlanImpossibility>,
}

pub(super) fn parse(
    value: serde_json::Value,
    cp: &ReviewCheckpoint,
    ledger: &Ledger,
    plan: Option<&PlanInfo>,
) -> Result<Report, RpcError> {
    let tracked = cp.contract == ReviewContract::Evidence;
    if value.get("checks").is_some() != tracked || value.get("limitations").is_some() == tracked {
        return Err(invalid("Use the assigned review output contract."));
    }
    let report: Report = serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
    let prior = &ledger.findings;
    let arbitration = cp.step == Phase::Arbitrating;
    let judge_findings = !arbitration || cp.unchanged >= 3 || !tracked;
    if !judge_findings && !report.findings.is_empty() {
        return Err(invalid("Only adjudicate the assigned checks."));
    }
    ledger.validate_checks(cp, plan, &report)?;
    let mut ids = std::collections::BTreeSet::new();
    let lines = plan.map_or(0, |p| p.markdown.lines().count());
    for item in &report.findings {
        let previous = prior.get(&item.id);
        if !ids.insert(&item.id)
            || [
                &item.id,
                &item.title,
                &item.problem,
                &item.evidence,
                &item.impact,
                &item.recommendation,
            ]
            .iter()
            .any(|text| text.trim().is_empty())
            || (item.severity == PlanSeverity::P3)
                != (item.disposition == PlanDisposition::Suggested)
            || item.end_line.is_some() && item.start_line.is_none()
            || item.start_line.is_some_and(|start| {
                start == 0
                    || item.end_line.unwrap_or(start) < start
                    || item.end_line.unwrap_or(start) as usize > lines
            })
            || item.source_line.is_some() && item.source.is_none()
            || item.source.as_deref().is_some_and(|p| {
                p.trim().is_empty()
                    || Path::new(p).is_absolute()
                    || p.split(['/', '\\']).any(|part| part == "..")
                    || p.contains("://")
            })
            || arbitration && previous.is_none_or(|p| p.disposition != PlanDisposition::Open)
            || previous.is_none()
                && matches!(
                    item.disposition,
                    PlanDisposition::Resolved | PlanDisposition::Dismissed
                )
            || previous.is_some_and(|p| {
                p.disposition != PlanDisposition::Open
                    && item.disposition == PlanDisposition::Open
                    && p.evidence.trim() == item.evidence.trim()
            })
            || previous.is_some_and(|p| {
                p.disposition == PlanDisposition::Open
                    && item.disposition == PlanDisposition::Suggested
            })
        {
            return Err(invalid(format!(
                "Invalid finding or unsupported change of status: {}",
                item.id
            )));
        }
    }
    if report.summary.trim().is_empty()
        || report.impossible.as_ref().is_some_and(|claim| {
            !reviewer::valid_claim(claim)
                || arbitration
                || !report.limitations.is_empty()
                || !report.checks.is_empty()
                || !report.findings.is_empty()
        })
        || judge_findings
            && report.impossible.is_none()
            && prior
                .values()
                .any(|f| f.disposition == PlanDisposition::Open && !ids.contains(&f.id))
    {
        return Err(invalid(
            "Incomplete review or unsupported impossibility claim.",
        ));
    }
    Ok(report)
}

pub(crate) async fn validate_yield(
    inner: &CoreInner,
    parent: &str,
    actor: &str,
    value: &serde_json::Value,
) -> Result<(), crate::CoreError> {
    let record = inner.sessions.get(parent).await?;
    let state = record.state.lock().await;
    let cp = state
        .review
        .as_deref()
        .filter(|cp| cp.summary.phase.running())
        .ok_or_else(|| crate::CoreError::Session("No active review.".into()))?;
    let h = cp
        .handoff
        .as_deref()
        .filter(|h| h.actor == actor && h.review_id == cp.summary.review_id && h.step == cp.step)
        .ok_or_else(|| crate::CoreError::Session("This handoff is no longer active.".into()))?;
    parse(
        value.clone(),
        cp,
        &Ledger::load(&state.entries, cp),
        h.plan.as_ref(),
    )
    .map_err(|e| crate::CoreError::Session(e.message))?;
    Ok(())
}

/// 与旧记录的只读投影共用归并；阶段、计数和报告在同一个父检查点提交。
pub(super) fn commit(cp: &mut ReviewCheckpoint, ledger: &mut Ledger, report: Report, key: String) {
    let arbitration = cp.step == Phase::Arbitrating;
    cp.reviewer = report.impossible;
    cp.reviewer_delivery = cp.reviewer.as_ref().map(|_| key);
    let prior = &mut ledger.findings;
    let old_open = prior
        .values()
        .filter(|f| f.disposition == PlanDisposition::Open)
        .map(|f| f.id.clone())
        .collect::<Vec<_>>();
    let round = PlanReviewRound {
        round: cp.summary.round + 1,
        plan_id: cp.summary.plan_id.clone(),
        summary: report.summary,
        findings: report.findings,
        limitations: report.limitations,
        checks: report.checks,
        evidence: Vec::new(),
        supplement: None,
        response: None,
        arbitration,
    };
    ledger.apply(&round);
    let prior = &ledger.findings;
    let s = &mut cp.summary;
    s.round += 1;
    s.detail = round.summary.clone();
    s.open = prior
        .values()
        .filter(|f| f.disposition == PlanDisposition::Open)
        .count() as u32;
    s.suggestions = prior
        .values()
        .filter(|f| f.disposition == PlanDisposition::Suggested)
        .count() as u32;
    s.resolved = prior.len() as u32 - s.open - s.suggestions;
    if arbitration && (cp.contract == ReviewContract::Legacy || cp.unchanged >= 3)
        || old_open.len() != s.open as usize
        || old_open
            .iter()
            .any(|id| prior[id].disposition != PlanDisposition::Open)
    {
        cp.unchanged = 0;
    }
    let legacy_block = !round.limitations.is_empty() && s.open == 0;
    cp.round = Some(round);
    if cp.contract == ReviewContract::Evidence {
        s.checks = Some(ledger.counts());
    }
    cp.step = if legacy_block {
        Phase::Failed
    } else {
        ledger.next(cp, arbitration)
    };
    if cp.step == Phase::Failed {
        cp.summary.detail = if legacy_block {
            moc_i18n::t!("core.err.review_legacy").into_owned()
        } else {
            moc_i18n::t!("core.err.review_binding").into_owned()
        };
    }
    if cp.reviewer.is_none() {
        cp.planner = None;
    }
}
