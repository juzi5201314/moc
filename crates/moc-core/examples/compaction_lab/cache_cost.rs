//! 只读已有的用量记录，按纯裁剪检查点对齐主对话请求。报告不含会话或模型标识。

use std::path::PathBuf;

use anyhow::{Result, ensure};
use moc_core::session::{entries::Entry, store::read_entries_sync};
use moc_llm::Role;
use serde::Serialize;

const MAX_GAP_MS: u64 = 120_000;

pub(super) fn uncached(usage: moc_llm::Usage) -> Option<u64> {
    if usage.input_tokens == 0 {
        return None;
    }
    usage.input_tokens.checked_sub(usage.cached_input_tokens?)
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Measurement {
    input_tokens: u64,
    uncached_input_tokens: u64,
    cache_hit_ratio: f64,
    ttft_ms: u64,
}

struct Request {
    at_ms: u64,
    model: String,
    measurement: Measurement,
}

type Observation = Result<Request, &'static str>;

#[derive(Default, Serialize)]
struct Totals {
    requests: usize,
    input_tokens: u64,
    uncached_input_tokens: u64,
    ttft_ms: u64,
}

impl Totals {
    fn add(&mut self, m: Measurement) {
        self.requests += 1;
        self.input_tokens += m.input_tokens;
        self.uncached_input_tokens += m.uncached_input_tokens;
        self.ttft_ms += m.ttft_ms;
    }
}

#[derive(Default, Serialize)]
struct Cycle {
    checkpoint: usize,
    tokens_before: u64,
    tokens_after: u64,
    before: Option<Measurement>,
    first: Option<Measurement>,
    second: Option<Measurement>,
    pair_excluded: Option<&'static str>,
    /// 不含裁剪前的请求。周期尚未闭合或出现不可比事件时只报告已观察到的前缀。
    after: Totals,
    cycle_excluded: Option<&'static str>,
}

impl Cycle {
    fn exclude(&mut self, reason: &'static str) {
        if self.second.is_none() {
            self.pair_excluded.get_or_insert(reason);
        }
        self.cycle_excluded.get_or_insert(reason);
    }

    fn observe(&mut self, previous: &Observation, next: &Observation) {
        if self.cycle_excluded.is_some() {
            return;
        }
        let (previous, next) = match (previous, next) {
            (Ok(previous), Ok(next)) => (previous, next),
            (Err(reason), _) | (_, Err(reason)) => return self.exclude(reason),
        };
        if previous.model != next.model {
            return self.exclude("模型变化");
        }
        if next
            .at_ms
            .checked_sub(previous.at_ms)
            .is_none_or(|gap| gap > MAX_GAP_MS)
        {
            return self.exclude("请求间隔超过 120 秒或时间倒退");
        }
        self.after.add(next.measurement);
        if self.first.is_none() {
            self.first = Some(next.measurement);
        } else if self.second.is_none() {
            self.second = Some(next.measurement);
        }
    }
}

#[derive(Default, Serialize)]
struct Report {
    checkpoints: usize,
    legacy_unknown: usize,
    pairs: usize,
    closed_cycles: usize,
    closed_totals: Totals,
    cycles: Vec<Cycle>,
}

struct Scan {
    report: Report,
    previous: Observation,
    active: Option<Cycle>,
    responses: usize,
}

impl Scan {
    fn new() -> Self {
        Self {
            report: Report::default(),
            previous: Err("缺少裁剪前的请求"),
            active: None,
            responses: 0,
        }
    }

    fn close(&mut self, boundary: Option<&'static str>) {
        if let Some(mut cycle) = self.active.take() {
            if let Some(reason) = boundary {
                cycle.exclude(reason);
            } else if cycle.second.is_none() {
                cycle.exclude("下次压缩前不足两次请求");
            }
            self.report.pairs += usize::from(cycle.pair_excluded.is_none());
            if cycle.cycle_excluded.is_none() {
                self.report.closed_cycles += 1;
                let totals = &mut self.report.closed_totals;
                totals.requests += cycle.after.requests;
                totals.input_tokens += cycle.after.input_tokens;
                totals.uncached_input_tokens += cycle.after.uncached_input_tokens;
                totals.ttft_ms += cycle.after.ttft_ms;
            }
            self.report.cycles.push(cycle);
        }
    }

    fn visit(&mut self, entry: Entry) {
        match entry {
            Entry::Compaction {
                full,
                tokens_before,
                tokens_after,
                ..
            } => {
                if self.responses != 0 {
                    self.interrupt("助手响应缺少对应的用量");
                } else if self
                    .active
                    .as_ref()
                    .is_some_and(|c| c.first.is_none() && c.cycle_excluded.is_none())
                {
                    self.previous = Err("压缩之间缺少请求");
                }
                self.close(None);
                self.report.checkpoints += 1;
                self.report.legacy_unknown += usize::from(full.is_none());
                if full == Some(false) {
                    let mut cycle = Cycle {
                        checkpoint: self.report.checkpoints,
                        tokens_before,
                        tokens_after,
                        ..Cycle::default()
                    };
                    match &self.previous {
                        Ok(sample) => cycle.before = Some(sample.measurement),
                        Err(reason) => cycle.exclude(reason),
                    }
                    self.active = Some(cycle);
                } else {
                    self.previous = Err("上一次压缩不是纯裁剪");
                }
            }
            Entry::Message {
                message, reminder, ..
            } => match message.role {
                Role::Assistant => self.responses += 1,
                Role::User if reminder.is_none() => self.interrupt("新用户轮次"),
                _ => {}
            },
            Entry::ResetBoundary { .. } => self.interrupt("上下文重置"),
            Entry::ModelChange { .. } => self.interrupt("模型变化"),
            Entry::Usage {
                at_ms,
                model,
                usage,
                ttft_ms,
                ..
            } => {
                // 摘要、标题以及失败重试也能产生用量，不能跳过去找下一条凑对。
                let next = match (
                    std::mem::take(&mut self.responses),
                    usage.cached_input_tokens,
                    ttft_ms,
                ) {
                    (1, Some(cached), Some(ttft_ms)) => uncached(usage).map_or(
                        Err("输入或缓存用量无效"),
                        |uncached_input_tokens| {
                            Ok(Request {
                                at_ms,
                                model,
                                measurement: Measurement {
                                    input_tokens: usage.input_tokens,
                                    uncached_input_tokens,
                                    cache_hit_ratio: cached as f64 / usage.input_tokens as f64,
                                    ttft_ms,
                                },
                            })
                        },
                    ),
                    (1, None, _) => Err("缺少缓存用量"),
                    (1, _, None) => Err("缺少首 token 时延"),
                    _ => Err("用量与助手响应未一一对应"),
                };
                if let Some(cycle) = &mut self.active {
                    cycle.observe(&self.previous, &next);
                }
                self.previous = next;
            }
            _ => {}
        }
    }

    fn interrupt(&mut self, reason: &'static str) {
        self.close(Some(reason));
        self.previous = Err(reason);
        self.responses = 0;
    }

    fn finish(mut self) -> Report {
        self.close(Some("日志结束，周期未闭合"));
        self.report
    }
}

pub(super) fn run(paths: impl Iterator<Item = PathBuf>) -> Result<()> {
    let mut reports = Vec::new();
    for path in paths {
        let mut scan = Scan::new();
        read_entries_sync(&path, &mut |entry| {
            scan.visit(entry);
            Ok(())
        })?;
        reports.push(scan.finish());
    }
    ensure!(!reports.is_empty(), "--cache-cost 需要至少一份会话日志");
    serde_json::to_writer_pretty(std::io::stdout().lock(), &reports)?;
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_core::session::entries::EntryPayload;
    use moc_llm::{Message, Usage};

    fn checkpoint(full: bool) -> Entry {
        Entry::from_payload(
            EntryPayload::Compaction {
                // 纯裁剪继承旧摘要的方法名，不应按 method 判断。
                method: "soft".into(),
                summary: "不进入报告".into(),
                first_kept_id: None,
                tokens_before: 900,
                tokens_after: 400,
                duration_ms: None,
                instructions: None,
                model: None,
                reminder: None,
                pruned_tokens: (!full).then_some(500),
                full,
                stages: Vec::new(),
            },
            String::new(),
            2,
        )
    }

    fn request(scan: &mut Scan, at: u64, model: &str, cached: Option<u64>, ttft_ms: Option<u64>) {
        scan.visit(Entry::from_payload(
            EntryPayload::Message {
                message: Message::assistant_text("不进入报告"),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            String::new(),
            at,
        ));
        scan.visit(Entry::from_payload(
            EntryPayload::Usage {
                model: model.into(),
                usage: Usage {
                    input_tokens: 100,
                    cached_input_tokens: cached,
                    ..Usage::default()
                },
                active_ms: 150,
                ttft_ms,
                outcome: moc_core::service::CallOutcome::Finished(moc_llm::FinishReason::Stop),
            },
            String::new(),
            at,
        ));
    }

    #[test]
    fn separates_paired_samples_from_closed_cycles_and_does_not_fill_gaps() {
        let mut scan = Scan::new();
        request(&mut scan, 1, "不进入报告", Some(96), Some(7));
        scan.visit(checkpoint(false));
        for (i, n) in [0, 90, 95].into_iter().enumerate() {
            request(&mut scan, 3 + i as u64, "不进入报告", Some(n), Some(10));
        }
        scan.visit(checkpoint(false));
        request(&mut scan, 6, "不进入报告", Some(1), Some(6));
        request(&mut scan, 7, "不进入报告", Some(99), Some(4));
        let report = scan.finish();
        assert_eq!((report.pairs, report.closed_cycles), (2, 1));
        let cycle = &report.cycles[0];
        assert_eq!(cycle.before.unwrap().uncached_input_tokens, 4);
        assert_eq!(cycle.first.unwrap().cache_hit_ratio, 0.0);
        assert_eq!(cycle.second.unwrap().cache_hit_ratio, 0.9);
        assert_eq!(cycle.after.uncached_input_tokens, 115);
        assert_eq!(cycle.after.ttft_ms, 30);
        assert_eq!(report.closed_totals.requests, 3);
        assert_eq!(report.closed_totals.uncached_input_tokens, 115);
        assert_eq!(report.closed_totals.ttft_ms, 30);
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("不进入报告")
        );

        for (at, model, cached, ttft, reason) in [
            (3, "m", None, Some(1), "缺少缓存用量"),
            (3, "m", Some(0), None, "缺少首 token 时延"),
            (3, "other", Some(0), Some(1), "模型变化"),
            (
                120_002,
                "m",
                Some(0),
                Some(1),
                "请求间隔超过 120 秒或时间倒退",
            ),
        ] {
            let mut scan = Scan::new();
            request(&mut scan, 1, "m", Some(80), Some(1));
            scan.visit(checkpoint(false));
            request(&mut scan, at, model, cached, ttft);
            request(&mut scan, at + 1, "m", Some(90), Some(2));
            request(&mut scan, at + 2, "m", Some(90), Some(2));
            scan.visit(checkpoint(true));
            let report = scan.finish();
            assert_eq!(report.pairs, 0);
            assert_eq!(report.cycles.len(), 1);
            assert_eq!(report.cycles[0].pair_excluded, Some(reason));
        }
    }
}
