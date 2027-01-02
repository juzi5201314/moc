//! 先按历史顺序确定本地摘录。辅助评分只能用同池的完整行替换其中一部分。

use super::{END_QUOTES, Evidence, QUOTES, evidence_row};
use crate::compact::{TokenCounter, guard, replay, shake, sparse};
use crate::session::{entries::ToolEvidence, state::SessionState};
use moc_llm::{ContentPart, Role, ToolResult};
use moc_protocol::TranscriptEntry;

mod ranking;
mod sources;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pool {
    Document,
    Failure,
    Observation,
    Exception,
}

struct Excerpt<'a> {
    pool: Pool,
    source: &'static str,
    text: &'a str,
}

impl<'a> Excerpt<'a> {
    fn from_result(result: &'a ToolResult) -> Option<Self> {
        let text = result.content.as_str();
        if let Some(text) = text.strip_prefix(sparse::EXCEPTIONS) {
            return Some(Self {
                pool: Pool::Exception,
                source: "atypical output",
                text,
            });
        }
        if shake::is_pruned(text) {
            return None;
        }
        let pool = if text.len() > 512 {
            if !result.images.is_empty() {
                return None;
            }
            Pool::Document
        } else if result.is_error {
            Pool::Failure
        } else {
            Pool::Observation
        };
        Some(Self {
            pool,
            source: if result.is_error { "error" } else { "output" },
            text,
        })
    }

    fn row(
        &self,
        counter: TokenCounter,
        remaining: &mut u64,
        index: usize,
        entry: &TranscriptEntry,
    ) -> Option<Row> {
        let before = *remaining;
        let line = evidence_row(
            counter,
            remaining,
            (index, self.source, &entry.id, self.text),
        )?;
        Some(Row {
            index,
            pool: self.pool,
            cost: before - *remaining,
            line,
        })
    }
}

struct Row {
    index: usize,
    pool: Pool,
    cost: u64,
    line: String,
}

#[derive(Default)]
pub(crate) struct Quotes {
    rows: Vec<Row>,
    revision: String,
    limits: [u64; 4],
    overflow: [bool; 4],
    first_failure: Option<usize>,
}

fn short_tool(state: &SessionState, i: usize, entry: &TranscriptEntry) -> bool {
    entry.message.role == Role::Tool
        && state.transcript_token_counts[i] <= 1024
        && !matches!(
            state.entries[state.log_index(i)].evidence(),
            Some(ToolEvidence::Ask(_))
        )
}

impl Evidence {
    pub(crate) fn quotes(
        &self,
        state: &SessionState,
        end: usize,
        recent: u32,
        summary: &str,
    ) -> Quotes {
        let Some(log) = &self.timeline else {
            return Quotes::default();
        };
        let counter = log.counter;
        let budget = u64::from(recent / 8).min(2048);
        let overhead = counter.count(QUOTES) + counter.count(END_QUOTES);
        if budget <= overhead {
            return Quotes::default();
        }
        let documents = (budget - overhead) / 2;
        let budget = budget - overhead - documents;
        let (cost, revision) = guard::revision_gap(state, summary)
            .map(|note| (counter.count(&note), note))
            .filter(|(cost, _)| *cost <= budget / 2)
            .unwrap_or_default();
        let budget = budget - cost;
        let mut left = [documents, budget / 4, budget / 4, budget / 2];
        let mut quotes = Quotes {
            revision,
            limits: left,
            ..Default::default()
        };
        let tools = || {
            replay::context_entries(state, state.reset_start..end)
                .filter(|(i, e)| short_tool(state, *i, e))
        };
        // 首条放不下的整行耗尽该池；不跳过大行继续填缝。异常摘录仍从近到远选。
        let mut visit = |i, entry: &TranscriptEntry, exceptions: bool, left: &mut [u64; 4]| {
            entry.message.content.with_parts(|parts| {
                for part in parts {
                    let ContentPart::ToolResult(r) = part else {
                        continue;
                    };
                    let Some(excerpt) = Excerpt::from_result(r) else {
                        continue;
                    };
                    if (excerpt.pool == Pool::Exception) != exceptions || excerpt.text.is_empty() {
                        continue;
                    }
                    let pool = excerpt.pool as usize;
                    if let Some(row) = excerpt.row(counter, &mut left[pool], i, entry) {
                        if r.is_error {
                            quotes.first_failure.get_or_insert(i);
                        }
                        quotes.rows.push(row);
                    }
                }
            });
        };
        for (i, entry) in tools() {
            if left[..3] == [0; 3] {
                break;
            }
            visit(i, entry, false, &mut left);
        }
        for (i, entry) in tools().rev() {
            if left[Pool::Exception as usize] == 0 {
                break;
            }
            visit(i, entry, true, &mut left);
        }
        // 放不下整行和恰好用尽都会把余额置零；两种情况都可能还有落选项。
        quotes.overflow = left.map(|remaining| remaining == 0);
        quotes.rows.sort_by_key(|row| row.index);
        quotes
    }
}

impl Quotes {
    pub(crate) fn append(&self, summary: &mut String) {
        if !self.revision.is_empty() || !self.rows.is_empty() {
            summary.push_str(QUOTES);
            summary.push_str(&self.revision);
            for row in &self.rows {
                summary.push_str(&row.line);
            }
            summary.push_str(END_QUOTES);
        }
    }
}
