//! 计划和任务图只包含组依赖；候选之间没有隐含的串行顺序。
use super::{
    Result, error,
    task::{Group, Live, Plan, Task, Version},
};
use crate::config::TurboStrategy;
use moc_protocol::{TurboCandidate, TurboPhase, TurboSelection, TurboStatus as Status};
use std::collections::BTreeSet;

impl Task {
    pub fn plan(&self, mut plans: Vec<Plan>, write: bool) -> Result<Vec<Group>> {
        if plans.is_empty() || plans.len() > 32 {
            return Err(error("Expected 1–32 groups"));
        }
        let mut names = BTreeSet::new();
        for p in &mut plans {
            if p.id.is_empty()
                || p.id.len() > 48
                || !p
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !names.insert(p.id.clone())
                || p.objective.trim().is_empty()
            {
                return Err(error(
                    "Use a unique short ASCII group id and an explicit objective",
                ));
            }
            p.research |= !write;
            if p.directions.is_empty()
                || p.directions.len() > 12
                || p.directions.iter().any(|d| d.trim().is_empty())
            {
                return Err(error("Provide 1–12 non-empty directions per group"));
            }
            if p.directions.len() > 1 && self.config.strategy == TurboStrategy::SameDirection {
                p.directions = vec![p.directions[0].clone(); self.pool.len().min(12)];
            } else if p.directions.iter().collect::<BTreeSet<_>>().len() != p.directions.len() {
                return Err(error("Directions must be distinct"));
            }
        }
        let mut done = BTreeSet::new();
        let mut groups = Vec::new();
        while !plans.is_empty() {
            let Some(index) = plans
                .iter()
                .position(|p| p.depends.iter().all(|d| done.contains(d)))
            else {
                return Err(error("Missing dependency or cycle"));
            };
            let p = plans.remove(index);
            done.insert(p.id.clone());
            let version = |id: String, model: String, direction: String, tester: bool| Version {
                info: TurboCandidate {
                    id,
                    group: p.id.clone(),
                    direction,
                    model,
                    status: Status::Queued,
                    attempt: 0,
                    tests: 0,
                    files: 0,
                    reason: String::new(),
                },
                tester,
                change: Default::default(),
                tested: Default::default(),
                commands: Vec::new(),
                report: String::new(),
                checks: Vec::new(),
                feedback: String::new(),
            };
            let mut versions = vec![version(
                format!("{}.test", p.id),
                self.parent.clone(),
                "Independent acceptance".into(),
                true,
            )];
            for (i, direction) in p.directions.iter().enumerate() {
                let index = if self.config.strategy == TurboStrategy::SameModel {
                    0
                } else {
                    i % self.pool.len()
                };
                versions.push(version(
                    format!("{}.{}", p.id, i + 1),
                    self.pool[index].clone(),
                    direction.clone(),
                    false,
                ));
            }
            groups.push(Group {
                plan: p,
                generation: 1,
                versions,
                selected: None,
                base: String::new(),
                baseline: Vec::new(),
            });
        }
        Ok(groups)
    }
    pub fn available(&self, i: usize) -> bool {
        let g = &self.groups[i];
        g.selected.is_none()
            && g.plan.depends.iter().all(|d| {
                self.groups[..i]
                    .iter()
                    .any(|g| g.plan.id == *d && g.winner().is_some())
            })
    }
}

impl Live {
    pub fn choose(&mut self, id: &str, reason: &str, first: bool) -> Result<()> {
        if self.task.pending() || reason.trim().is_empty() {
            return Err(error("Process input and explain the selection first"));
        }
        let (i, j) = self.task.item(id)?;
        let g = &self.task.groups[i];
        if j == 0
            || g.versions[j].info.status != Status::Passed
            || g.tester().info.status != Status::Passed
            || (!first && !g.settled())
        {
            return Err(error(
                "Select only a verified implementation after the group settles",
            ));
        }
        if first && self.task.config.selection != TurboSelection::FirstVerified {
            return Err(error("Automatic first selection is disabled"));
        }
        if g.selected.is_some() {
            self.invalidate(i, false);
        }
        let g = &mut self.task.groups[i];
        for v in &mut g.versions {
            if v.info.status == Status::Selected {
                v.info.status = Status::Passed;
            }
            if first
                && !v.tester
                && v.info.id != id
                && !matches!(v.info.status, Status::Failed | Status::Passed)
            {
                if let Some(c) = self.cancels.get(&v.info.id) {
                    c.cancel();
                }
                v.info.status = Status::Cancelled;
            }
        }
        g.versions[j].info.status = Status::Selected;
        g.versions[j].info.reason = reason.chars().take(512).collect();
        g.selected = Some(id.into());
        self.task.summary.phase = TurboPhase::Running;
        self.task.summary.message = reason.chars().take(512).collect();
        Ok(())
    }

    /// 改选只重做下游；改变需求连同本组一起失效。
    pub fn invalidate(&mut self, index: usize, include: bool) {
        let mut affected = BTreeSet::from([self.task.groups[index].plan.id.clone()]);
        for (i, g) in self.task.groups.iter_mut().enumerate().skip(index) {
            if (i == index && !include)
                || (i != index && !g.plan.depends.iter().any(|d| affected.contains(d)))
            {
                continue;
            }
            affected.insert(g.plan.id.clone());
            g.generation += 1;
            g.selected = None;
            g.base.clear();
            g.baseline.clear();
            for v in &mut g.versions {
                if let Some(c) = self.cancels.get(&v.info.id) {
                    c.cancel();
                }
                v.info.status = Status::Queued;
                v.info.reason.clear();
                v.checks.clear();
                v.change.clear();
                v.tested.clear();
                v.info.files = 0;
                v.info.tests = 0;
                v.feedback.clear();
                v.commands.clear();
                v.report.clear();
            }
        }
        self.task.checks.clear();
    }

    pub fn rework(&mut self, id: &str, feedback: &str) -> Result<()> {
        let (i, j) = self.task.item(id)?;
        if self.task.pending()
            || feedback.trim().is_empty()
            || !self.task.groups[i].settled() && self.cancels.contains_key(id)
        {
            return Err(error(
                "Wait for this candidate and provide a concrete counterexample",
            ));
        }
        self.invalidate(i, false);
        let g = &mut self.task.groups[i];
        g.selected = None;
        if j == 0 {
            g.baseline.clear();
        }
        for (k, v) in g.versions.iter_mut().enumerate() {
            if v.info.status == Status::Selected {
                v.info.status = Status::Passed;
            }
            if j == 0 && matches!(v.info.status, Status::Passed | Status::Testing) {
                if let Some(c) = self.cancels.get(&v.info.id) {
                    c.cancel();
                }
                v.info.status = Status::Ready;
                v.checks.clear();
                v.tested.clear();
                v.info.tests = 0;
            }
            if j == k {
                v.info.status = Status::Queued;
                v.feedback = feedback.into();
                v.checks.clear();
                v.tested.clear();
                v.info.tests = 0;
            }
        }
        self.task.summary.phase = TurboPhase::Running;
        Ok(())
    }

    pub fn respond(
        &mut self,
        through: u64,
        reason: &str,
        groups: &[String],
        question: bool,
    ) -> Result<()> {
        if reason.trim().is_empty()
            || !self
                .task
                .receipts
                .iter()
                .any(|r| r.id == through && !r.withdrawn && r.decision.is_none() && r.delivered)
        {
            return Err(error("Respond to the delivered input id"));
        }
        if !question {
            let affected: Vec<_> = self
                .task
                .groups
                .iter()
                .enumerate()
                .filter_map(|(i, g)| {
                    (groups.is_empty() || groups.contains(&g.plan.id)).then_some(i)
                })
                .collect();
            if !groups.is_empty() && affected.len() != groups.len() {
                return Err(error("Unknown affected group"));
            }
            self.task.summary.revision += 1;
            for i in affected {
                self.invalidate(i, true);
            }
            if !self.task.groups.is_empty() {
                self.task.summary.phase = TurboPhase::Running;
            }
        }
        for r in self
            .task
            .receipts
            .iter_mut()
            .filter(|r| r.id <= through && r.delivered && !r.withdrawn && r.decision.is_none())
        {
            r.decision = Some(if question {
                String::new()
            } else {
                reason.into()
            });
        }
        self.task.summary.message = reason.chars().take(1024).collect();
        Ok(())
    }
}
