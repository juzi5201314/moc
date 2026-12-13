//! 复用每秒一次的尾部采样判断停滞，日志写入路径不做逐行分析。

use super::{JobLog, LIVE_TAIL_LINE_CHARS, LIVE_TAIL_LINES};
use std::time::{Duration, Instant};

pub(super) struct Warning {
    pub reason: &'static str,
    pub message: String,
}

pub(super) enum Change {
    Stalled(Warning),
    Resumed,
}

struct Repetition {
    fingerprint: u64,
    since: Instant,
    offset: u64,
}

pub(super) struct Monitor {
    threshold: Duration,
    last_growth: Instant,
    seen: u64,
    repetition: Option<Repetition>,
    stalled: bool,
}

impl Monitor {
    pub fn new(threshold: Duration, now: Instant) -> Self {
        // 配置已校验为正整数秒，触发时可以直接按整秒计算速率。
        debug_assert!(threshold.as_secs() > 0);
        Self {
            threshold,
            last_growth: now,
            seen: 0,
            repetition: None,
            stalled: false,
        }
    }

    pub fn sample(&mut self, log: &JobLog, now: Instant) -> (Option<String>, Option<Change>) {
        if log.bytes_seen() == self.seen {
            let silent = now.duration_since(self.last_growth);
            if silent < self.threshold {
                return (None, None);
            }
            self.repetition = None;
            if self.stalled {
                return (None, None);
            }
            self.stalled = true;
            let last = log.live_tail(1, LIVE_TAIL_LINE_CHARS);
            let message = format!(
                "has produced no output for {}s (0 B/s). Last line: {}. Check for blocked input, network or lock contention.",
                silent.as_secs(),
                sample_text(&last)
            );
            let warning = Warning {
                reason: "no_output",
                message,
            };
            return (None, Some(Change::Stalled(warning)));
        }

        let (seen, bytes, tail) = log.live_sample(LIVE_TAIL_LINES, LIVE_TAIL_LINE_CHARS);
        self.last_growth = now;
        let pattern = repeated_pattern(&bytes, seen, seen - self.seen);
        self.seen = seen;
        if pattern != self.repetition.as_ref().map(|r| r.fingerprint) {
            self.repetition = pattern.map(|fingerprint| Repetition {
                fingerprint,
                since: now,
                offset: seen,
            });
        }
        let repeated = self
            .repetition
            .as_ref()
            .filter(|r| now.duration_since(r.since) >= self.threshold);
        let change = match (self.stalled, repeated) {
            (false, Some(r)) => {
                self.stalled = true;
                let seconds = now.duration_since(r.since).as_secs();
                let rate = (seen - r.offset) / seconds;
                let message = format!(
                    "has produced repetitive output for {seconds}s ({rate} B/s). Sample: {}. Check whether the command is making progress.",
                    sample_text(&tail)
                );
                Some(Change::Stalled(Warning {
                    reason: "repeated_output",
                    message,
                }))
            }
            (true, None) => {
                self.stalled = false;
                Some(Change::Resumed)
            }
            _ => None,
        };
        (Some(tail), change)
    }
}

fn sample_text(tail: &str) -> String {
    let text = crate::tools::terminal::model_text(tail);
    if text.is_empty() {
        return "(no visible output)".into();
    }
    text.chars().take(LIVE_TAIL_LINE_CHARS).collect()
}

/// 采样窗口中本次新增的字节必须都符合周期，且尾部至少连续重复八次。
/// 按累计输出位置对齐周期边界，写入恰好截在一行中间也能认出同一模式。
fn repeated_pattern(bytes: &[u8], seen: u64, growth: u64) -> Option<u64> {
    let growth = usize::try_from(growth)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    for period in 1..=512.min(bytes.len() / 8) {
        let window = &bytes[bytes.len() - growth.max(period * 8)..];
        if window[period..] == window[..window.len() - period] {
            let end = bytes.len() - (seen % period as u64) as usize;
            return Some(xxhash_rust::xxh3::xxh3_64(&bytes[end - period..end]));
        }
    }
    None
}
