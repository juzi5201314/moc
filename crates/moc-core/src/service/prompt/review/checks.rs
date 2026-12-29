//! 逐项归并审查、修订和仲裁。只按已提交轮次重建，同一轮的多条检查点只计一次。
use super::*;
use PlanCheckStatus as Status;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Ledger {
    pub findings: BTreeMap<String, PlanFinding>,
    checks: BTreeMap<String, Check>,
}

struct Check {
    item: PlanCheck,
    plan_id: Option<String>,
    answer: Option<PlanEvidence>,
    misses: u32,
    binding: Option<PlanEvidence>,
    awaiting_verification: bool,
}

impl Check {
    fn external(&self) -> bool {
        self.answer
            .as_ref()
            .is_some_and(|a| a.kind == PlanEvidenceKind::External)
    }

    fn dispute(&self) -> bool {
        self.item.status == Status::Pending
            && !self.awaiting_verification
            && (self.external()
                && self.item.question.is_some()
                && self
                    .binding
                    .as_ref()
                    .is_none_or(|a| a.kind != PlanEvidenceKind::External)
                || self.binding.is_none() && self.misses >= 3)
    }

    fn must_recheck(&self, cp: &ReviewCheckpoint) -> bool {
        if cp.step == Phase::Arbitrating {
            self.dispute()
        } else {
            self.item.status == Status::Pending || self.plan_id != cp.summary.plan_id
        }
    }
}

impl Ledger {
    pub(super) fn load(entries: &[StoredEntry], cp: &ReviewCheckpoint) -> Self {
        let mut ledger = Self::default();
        if cp.summary.round == 0 {
            return ledger;
        }
        // 不从最后一条全局审查推断归属；忽略交接和用量检查点的重复轮次。
        let mut last: Option<&PlanReviewRound> = None;
        for item in entries {
            let StoredEntry::Other(entry) = item else {
                continue;
            };
            let Entry::PlanReview { checkpoint, .. } = entry.as_ref() else {
                continue;
            };
            if checkpoint.summary.review_id != cp.summary.review_id {
                continue;
            }
            if let Some(round) = &checkpoint.round {
                if let Some(previous) = last
                    && previous.round != round.round
                {
                    ledger.apply(previous);
                }
                last = Some(round);
            }
        }
        if let Some(last) = last {
            ledger.apply(last);
        }
        ledger
    }

    pub(super) fn apply(&mut self, round: &PlanReviewRound) {
        for finding in &round.findings {
            self.findings.insert(finding.id.clone(), finding.clone());
        }
        for item in &round.checks {
            let c = self.checks.entry(item.id.clone()).or_insert_with(|| Check {
                item: item.clone(),
                plan_id: None,
                answer: None,
                misses: 0,
                binding: None,
                awaiting_verification: false,
            });
            if item.status != Status::Pending {
                c.misses = 0;
                c.binding = None;
            } else if round.arbitration {
                c.binding.clone_from(&c.answer);
            } else if c.awaiting_verification {
                c.misses += 1;
            }
            c.awaiting_verification = false;
            c.item.clone_from(item);
            c.plan_id.clone_from(&round.plan_id);
        }
        if let Some(input) = &round.supplement {
            for id in &input.ids {
                if let Some(c) = self.checks.get_mut(id) {
                    c.item.status = Status::Pending;
                    c.item.question = None;
                    c.answer = None;
                }
            }
        }
        self.answer(&round.evidence);
    }

    pub(super) fn answer(&mut self, answers: &[PlanEvidence]) {
        for a in answers {
            if let Some(c) = self.checks.get_mut(&a.id) {
                c.answer = Some(a.clone());
                c.awaiting_verification = true;
            }
        }
    }

    pub(super) fn input_ids(&self) -> Vec<String> {
        self.checks
            .values()
            .filter(|c| c.item.status == Status::NeedsInput)
            .map(|c| c.item.id.clone())
            .collect()
    }

    pub(super) fn checks_for(&self, cp: &ReviewCheckpoint) -> Vec<serde_json::Value> {
        self.checks.values().filter(|c| c.must_recheck(cp)).map(|c| json!({
            "check":c.item,"answer":c.answer,"failed_verifications":c.misses,"binding":c.binding.is_some()
        })).collect()
    }

    pub(super) fn counts(&self) -> PlanCheckCounts {
        let mut counts = PlanCheckCounts::default();
        for c in self.checks.values() {
            match c.item.status {
                Status::Pending => counts.pending += 1,
                Status::Verified => counts.verified += 1,
                Status::Dismissed => counts.dismissed += 1,
                Status::Acceptance => counts.acceptance += 1,
                Status::NeedsInput => counts.needs_input += 1,
            }
        }
        counts
    }

    pub(super) fn next(&self, cp: &ReviewCheckpoint, arbitration: bool) -> Phase {
        if cp.planner.is_some() || cp.reviewer.is_some() || cp.summary.plan_id.is_none() {
            return Phase::Revising;
        }
        // 本轮复核过的绑定补救仍未落实。其他编号的仲裁不能提前消耗补救机会。
        if !arbitration
            && cp.round.as_ref().is_some_and(|round| {
                round.checks.iter().any(|item| {
                    let c = &self.checks[&item.id];
                    item.status == Status::Pending && c.binding.is_some() && !c.dispute()
                })
            })
        {
            return Phase::Failed;
        }
        if self.checks.values().any(Check::dispute) || cp.unchanged >= 3 && cp.summary.open > 0 {
            return Phase::Arbitrating;
        }
        let counts = self.counts();
        if cp.summary.open > 0 || counts.pending > 0 {
            return Phase::Revising;
        }
        if counts.needs_input > 0 {
            return Phase::NeedsInput;
        }
        if arbitration
            && cp
                .round
                .as_ref()
                .is_some_and(|round| round.checks.is_empty() || !round.findings.is_empty())
        {
            Phase::Verifying
        } else {
            Phase::Passed
        }
    }

    pub(super) fn validate_checks(
        &self,
        cp: &ReviewCheckpoint,
        plan: Option<&PlanInfo>,
        report: &Report,
    ) -> Result<(), RpcError> {
        let arbitration = cp.step == Phase::Arbitrating;
        let mut ids = BTreeSet::new();
        for item in &report.checks {
            let old = self.checks.get(&item.id);
            let valid_anchor = |a: &PlanAcceptance| {
                item.scope == PlanCheckScope::Implementation
                    && a.line > 0
                    && !a.step.trim().is_empty()
                    && !a.expected.trim().is_empty()
                    && a.step.trim() != a.expected.trim()
                    && plan
                        .and_then(|p| p.markdown.lines().nth(a.line as usize - 1))
                        .is_some_and(|line| {
                            line.contains(a.step.trim()) && line.contains(a.expected.trim())
                        })
            };
            if !ids.insert(&item.id)
                || self.findings.contains_key(&item.id)
                || report.findings.iter().any(|f| f.id == item.id)
                || [&item.id, &item.claim, &item.impact, &item.basis]
                    .iter()
                    .any(|s| s.trim().is_empty())
                || item.id.trim() != item.id
                || item.source.as_ref().is_some_and(|s| s.trim().is_empty())
                || item
                    .question
                    .as_ref()
                    .is_some_and(|q| q.trim().is_empty() || old.is_none_or(|c| !c.external()))
                || arbitration && old.is_none_or(|c| !c.dispute())
                || old.is_some_and(|c| {
                    c.item.scope != item.scope
                        || c.item.claim.trim() != item.claim.trim()
                        || c.item.status != Status::Pending
                            && c.plan_id == cp.summary.plan_id
                            && item.status != c.item.status
                            && (c.item.basis.trim() == item.basis.trim()
                                || item.source.is_none()
                                || item.source == c.item.source)
                })
                || (item.status == Status::Acceptance) != item.acceptance.is_some()
                || item.acceptance.as_ref().is_some_and(|a| !valid_anchor(a))
                || match item.status {
                    Status::NeedsInput => {
                        !arbitration
                            || item.question.is_none()
                            || old.is_none_or(|c| c.item.question.is_none() || !c.external())
                    }
                    Status::Verified | Status::Dismissed => {
                        item.source.is_none() || item.question.is_some()
                    }
                    Status::Pending => {
                        arbitration
                            && (item.question.is_some()
                                || old.is_some_and(|c| c.item.basis.trim() == item.basis.trim()))
                    }
                    Status::Acceptance => item.question.is_some(),
                }
            {
                return Err(invalid(format!(
                    "Invalid check {}. Keep ID, claim and scope stable. Cite new evidence to reopen. For implementation acceptance quote a step and expectation on the stated line of the current plan. Only arbitration can confirm a proposed external question or prescribe a specific remedy.",
                    item.id
                )));
            }
        }
        if report
            .findings
            .iter()
            .any(|f| self.checks.contains_key(&f.id))
        {
            return Err(invalid("Finding IDs and check IDs must be distinct."));
        }
        if report.impossible.is_none()
            && let Some(c) = self
                .checks
                .values()
                .find(|c| c.must_recheck(cp) && !ids.contains(&c.item.id))
        {
            return Err(invalid(format!(
                "Missing independent decision for check {}.",
                c.item.id
            )));
        }
        Ok(())
    }

    pub(super) fn validate_answers(
        &self,
        answers: &[PlanEvidence],
        changed: bool,
    ) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for a in answers {
            if !seen.insert(&a.id)
                || self
                    .checks
                    .get(&a.id)
                    .is_none_or(|c| c.item.status != Status::Pending)
                || a.method.trim().is_empty()
                || a.result.trim().is_empty()
                || a.kind == PlanEvidenceKind::Change && !changed
                || a.kind == PlanEvidenceKind::External
                    && a.alternative.as_deref().is_none_or(|s| s.trim().is_empty())
            {
                return Err(format!(
                    "Invalid evidence for {}. Answer each pending ID once. Provide method and result, an actual revision for change, and an attempted alternative for external.",
                    a.id
                ));
            }
        }
        if let Some(c) = self
            .checks
            .values()
            .find(|c| c.item.status == Status::Pending && !seen.contains(&c.item.id))
        {
            return Err(format!("Supply evidence for pending check {}.", c.item.id));
        }
        Ok(())
    }
}

pub(crate) fn validate_evidence(
    state: &SessionState,
    answers: &[PlanEvidence],
    changed: bool,
) -> Result<(), String> {
    let cp = state.review.as_ref().ok_or("No review is in progress.")?;
    if cp.contract == ReviewContract::Legacy {
        return if answers.is_empty() {
            Ok(())
        } else {
            Err("This review does not support evidence.".into())
        };
    }
    Ledger::load(&state.entries, cp).validate_answers(answers, changed)
}
