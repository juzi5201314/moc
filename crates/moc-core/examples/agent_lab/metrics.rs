//! 分母是成功的试次，不是发出过请求的试次。缺测只影响依赖该字段的指标。
use crate::observation::{Status, Trial};
use crate::report::Manifest;
use moc_llm::Usage;
use moc_shared::model::model_cost;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct Scores {
    pub planned: usize,
    pub recorded: usize,
    pub completed: usize,
    pub successes: usize,
    pub hard_errors: Option<usize>,
    pub first_pass: Option<bool>,
    pub stable: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub planned: usize,
    pub recorded: usize,
    pub completed: usize,
    pub completion: f64,
    pub successes: usize,
    pub first_pass_rate: Option<f64>,
    pub stable_rate: Option<f64>,
    pub success_rate: Option<f64>,
    pub cases: BTreeMap<String, Scores>,
    pub calls_observed: usize,
    pub calls_with_usage: usize,
    pub calls_with_cache: usize,
    pub totals: Costs,
    pub per_success: Costs,
    pub unavailable: Vec<&'static str>,
}

#[derive(Debug, Default, Serialize)]
pub struct Costs {
    pub wall_ms: Option<f64>,
    pub model_calls: Option<f64>,
    pub tool_calls: Option<f64>,
    pub denied: Option<f64>,
    pub input: Option<f64>,
    pub cached: Option<f64>,
    pub uncached: Option<f64>,
    pub output: Option<f64>,
    pub estimated_usd: Option<f64>,
}

impl Costs {
    fn divide(&self, successes: usize) -> Self {
        if successes == 0 {
            return Self::default();
        }
        let divide = |value: Option<f64>| value.map(|n| n / successes as f64);
        Self {
            wall_ms: divide(self.wall_ms),
            model_calls: divide(self.model_calls),
            tool_calls: divide(self.tool_calls),
            denied: divide(self.denied),
            input: divide(self.input),
            cached: divide(self.cached),
            uncached: divide(self.uncached),
            output: divide(self.output),
            estimated_usd: divide(self.estimated_usd),
        }
    }
}

fn scores(trials: &[&Trial], planned: usize) -> Scores {
    let completed = trials.iter().filter(|t| t.status.comparable()).count();
    let successes = trials.iter().filter(|t| t.status == Status::Passed).count();
    let first = trials
        .iter()
        .find(|t| t.attempt == 1 && t.status.comparable());
    Scores {
        planned,
        recorded: trials.len(),
        completed,
        successes,
        first_pass: first.map(|t| t.status == Status::Passed),
        stable: (completed == planned).then_some(successes == planned),
        hard_errors: (trials.len() == planned
            && trials.iter().all(|t| t.observed && t.verdict.is_some()))
        .then(|| trials.iter().filter(|t| t.hard_error()).count()),
    }
}

fn rate(mut values: impl Iterator<Item = Option<bool>>, count: usize) -> Option<f64> {
    let passed = values.try_fold(0, |acc, v| Some(acc + usize::from(v?)))?;
    Some(passed as f64 / count as f64)
}

pub fn calculate(plan: &Manifest, trials: &[Trial]) -> Summary {
    let cases: BTreeMap<_, _> = plan
        .cases
        .keys()
        .map(|id| {
            let group: Vec<_> = trials.iter().filter(|t| &t.case == id).collect();
            (id.clone(), scores(&group, plan.attempts as usize))
        })
        .collect();
    let planned = cases.len() * plan.attempts as usize;
    let completed: usize = cases.values().map(|row| row.completed).sum();
    let successes: usize = cases.values().map(|row| row.successes).sum();
    let mut unavailable = vec![];
    if planned != completed {
        unavailable.push("计划未跑完或有环境、观测、上游故障");
    }
    if successes == 0 {
        unavailable.push("没有成功试次，无法计算每成功消耗");
    }
    let mut totals = Costs {
        wall_ms: Some(trials.iter().map(|t| t.wall_ms as f64).sum()),
        ..Default::default()
    };
    let calls_observed = trials.iter().map(|t| t.calls.len()).sum::<usize>();
    let usages: Vec<Usage> = trials
        .iter()
        .flat_map(|t| &t.calls)
        .filter_map(|c| c.usage)
        .collect();
    let cached = usages
        .iter()
        .filter(|u| u.cached_input_tokens.is_some())
        .count();
    let observed = !trials.is_empty() && trials.iter().all(|t| t.observed && !t.calls.is_empty());
    if observed {
        totals.model_calls = Some(calls_observed as f64);
        totals.tool_calls = Some(
            trials
                .iter()
                .flat_map(|t| t.tools.values())
                .map(|c| c.count() as f64)
                .sum(),
        );
        totals.denied = Some(
            trials
                .iter()
                .flat_map(|t| t.tools.values())
                .map(|c| c.denied as f64)
                .sum(),
        );
    } else {
        unavailable.push("观测不全，无法确认请求、工具和硬错误总数");
    }
    if observed && calls_observed == usages.len() {
        totals.input = Some(usages.iter().map(|u| u.input_tokens as f64).sum());
        totals.output = Some(usages.iter().map(|u| u.output_tokens as f64).sum());
        let uncached: Option<f64> = usages
            .iter()
            .map(|u| {
                let miss = u.input_tokens.checked_sub(u.cached_input_tokens?)?;
                miss.checked_sub(u.cache_creation_input_tokens.unwrap_or(0))?;
                Some(miss as f64)
            })
            .sum();
        if uncached.is_some() {
            totals.uncached = uncached;
            totals.cached = usages
                .iter()
                .map(|u| u.cached_input_tokens.map(|n| n as f64))
                .sum();
            if let Some(pricing) = &plan.manual_usd_per_million {
                totals.estimated_usd = usages
                    .iter()
                    .map(|u| {
                        let written = match u.cache_creation_input_tokens {
                            Some(n) => n,
                            None if pricing.cache_write == Some(pricing.input) => 0,
                            None => return None,
                        };
                        Some(model_cost(
                            pricing,
                            u.input_tokens,
                            u.cached_input_tokens?,
                            written,
                            u.output_tokens,
                        ))
                    })
                    .sum();
                if totals.estimated_usd.is_none() {
                    unavailable.push("缓存写入用量缺失且写入费率不同");
                }
            }
        } else {
            unavailable.push("缓存用量缺失或超过输入");
        }
    } else {
        unavailable.push("模型用量覆盖不全");
    }
    if plan.manual_usd_per_million.is_none() {
        unavailable.push("无完整手动单价");
    }
    let per_success = if completed == planned {
        totals.divide(successes)
    } else {
        Costs::default()
    };
    Summary {
        planned,
        recorded: trials.len(),
        completed,
        completion: completed as f64 / planned as f64,
        successes,
        first_pass_rate: rate(cases.values().map(|row| row.first_pass), cases.len()),
        stable_rate: rate(cases.values().map(|row| row.stable), cases.len()),
        success_rate: (completed == planned).then_some(successes as f64 / planned as f64),
        cases,
        calls_observed,
        calls_with_usage: usages.len(),
        calls_with_cache: cached,
        totals,
        per_success,
        unavailable,
    }
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |x| format!("{x:.2}"))
}

impl Summary {
    pub fn print(&self, offline: bool, money: bool) {
        let label = if offline {
            "离线模拟（非能力分）"
        } else {
            "真实模型"
        };
        println!(
            "{label}：成功 {}/{}，完成 {}/{}，首次通过率 {}，稳定通过率 {}",
            self.successes,
            self.planned,
            self.completed,
            self.planned,
            number(self.first_pass_rate),
            number(self.stable_rate)
        );
        for (id, row) in &self.cases {
            println!(
                "  {id}：通过 {}/{}，硬错误 {}",
                row.successes,
                row.planned,
                row.hard_errors
                    .map_or_else(|| "未知".into(), |n| n.to_string())
            );
        }
        for (label, cost) in [("合计", &self.totals), ("每成功", &self.per_success)] {
            println!(
                "{label}：模型 {}，工具 {}（拒绝 {}），耗时 {} ms，输入 {}，命中 {}，未缓存 {}，输出 {}",
                number(cost.model_calls),
                number(cost.tool_calls),
                number(cost.denied),
                number(cost.wall_ms),
                number(cost.input),
                number(cost.cached),
                number(cost.uncached),
                number(cost.output)
            );
            if money && let Some(usd) = cost.estimated_usd {
                println!("{label}估算 USD {usd:.6}");
            }
        }
        println!(
            "观测调用 {}，有用量 {}，有缓存数据 {}",
            self.calls_observed, self.calls_with_usage, self.calls_with_cache
        );
        if !self.unavailable.is_empty() {
            println!("未定义项：{}", self.unavailable.join("；"));
        }
    }
}
