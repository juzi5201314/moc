//! 只观察 Goal 自动续跑。提示内收集事实，提示终态确定后才移动会话窗口。

use moc_protocol::methods::GoalRoundMeta;
use parking_lot::Mutex;

mod output;
mod tools;

pub(crate) use output::CommandLog;
pub(crate) use tools::ToolSignal;

pub(crate) fn is_delivery(notice: &crate::session::state::SessionNotice) -> bool {
    notice.agent_id.is_some()
        || notice
            .job
            .as_ref()
            .is_some_and(|job| job.status.is_terminal())
}

// 初始观测参数，不是循环保护或调度阈值。窗口含当前轮，跨提示最多保留前两轮。
const ROUNDS: usize = 3;
const MAX_FACTS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fact {
    Read(u128),
    Error(u128),
    Check {
        target: u128,
        exit: i32,
        output: u128,
    },
}

impl Fact {
    fn failed(&self) -> bool {
        matches!(self, Self::Check { exit, .. } if *exit != 0)
    }
}

/// 只在当前提示中共享；晚到的子调用不能写入下一提示。
#[derive(Default)]
pub(crate) struct Round {
    facts: Vec<Fact>,
    interrupted: bool,
    incomplete: bool,
}

impl Round {
    fn record(&mut self, fact: Fact) {
        if self.incomplete || self.interrupted || self.facts.contains(&fact) {
            return;
        }
        if self.facts.len() == MAX_FACTS {
            // 不能用前 16 个相同事实掩盖第 17 个不同事实。
            self.incomplete = true;
            return;
        }
        if let Fact::Check { target, .. } = fact
            && self
                .facts
                .iter()
                .any(|old| matches!(old, Fact::Check { target: t, .. } if *t == target))
        {
            // 同一对象在一轮里出现不同结果，不能按并行工具的提交顺序选取一次失败。
            self.interrupt();
            return;
        }
        self.facts.push(fact);
        debug_assert!(self.facts.len() <= MAX_FACTS);
    }

    pub(crate) fn interrupt(&mut self) {
        self.interrupted = true;
    }
}

#[derive(Default)]
pub(crate) struct Progress(Mutex<Option<Window>>);

struct Window {
    last: GoalRoundMeta,
    prior: Vec<Vec<Fact>>,
    reported: bool,
}

pub(crate) struct Diagnostic {
    start: u32,
    end: u32,
    target: u128,
    exit: i32,
    output: u128,
}

impl Diagnostic {
    pub(crate) fn emit(self, meta: &GoalRoundMeta) {
        tracing::info!(
            target: "moc_core::goal::progress",
            goal_id = %meta.goal_id,
            revision = meta.revision,
            round_start = self.start,
            round_end = self.end,
            failure_category = "E_BASH_EXIT",
            exit_code = self.exit,
            target_fingerprint = %format_args!("{:032x}", self.target),
            failure_fingerprint = %format_args!("{:032x}", self.output),
            repetitions = ROUNDS,
            dedup_reason = "first_in_streak",
            "目标续跑连续出现相同验证失败"
        );
    }
}

impl Progress {
    pub(crate) fn reset(&self) {
        *self.0.lock() = None;
    }

    /// 先与会话当前的已提交轮次比对，过期结果连清空窗口也不允许。
    pub(crate) fn settle(
        &self,
        meta: &GoalRoundMeta,
        live: &GoalRoundMeta,
        round: Round,
    ) -> Option<Diagnostic> {
        if meta != live {
            return None;
        }
        let mut slot = self.0.lock();
        if let Some(window) = slot.as_ref()
            && (window.last.goal_id != meta.goal_id || window.last.revision != meta.revision)
        {
            *slot = None;
        }
        let window = slot.get_or_insert_with(|| Window {
            last: GoalRoundMeta {
                round: 0,
                ..meta.clone()
            },
            prior: Vec::with_capacity(ROUNDS - 1),
            reported: false,
        });
        window.advance(meta.round, round)
    }
}

impl Window {
    fn advance(&mut self, number: u32, round: Round) -> Option<Diagnostic> {
        if number <= self.last.round {
            return None;
        }
        let gap = number - self.last.round != 1;
        self.last.round = number;
        let usable =
            !round.interrupted && !round.incomplete && round.facts.iter().any(Fact::failed);
        // 新事实可以成为下一段的起点；变更、等待和证据不全的轮次本身不计入。
        if gap
            || !usable
            || round
                .facts
                .iter()
                .any(|fact| !self.prior.iter().any(|previous| previous.contains(fact)))
        {
            self.prior.clear();
            self.reported = false;
        }
        if !usable {
            return None;
        }
        let diagnostic = self.repeated_failure(&round.facts);
        self.reported |= diagnostic.is_some();
        if self.prior.len() == ROUNDS - 1 {
            self.prior.remove(0);
        }
        self.prior.push(round.facts);
        debug_assert!(self.prior.len() < ROUNDS);
        debug_assert!(self.prior.iter().all(|facts| facts.len() <= MAX_FACTS));
        diagnostic
    }

    fn repeated_failure(&self, current: &[Fact]) -> Option<Diagnostic> {
        if self.reported || self.prior.len() != ROUNDS - 1 {
            return None;
        }
        let &Fact::Check {
            target,
            exit,
            output,
        } = current.iter().find(|fact| {
            fact.failed() && self.prior.iter().all(|previous| previous.contains(fact))
        })?
        else {
            return None;
        };
        Some(Diagnostic {
            start: self.last.round - (ROUNDS - 1) as u32,
            end: self.last.round,
            target,
            exit,
            output,
        })
    }
}

#[cfg(test)]
mod tests;
