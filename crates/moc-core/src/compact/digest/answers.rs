//! 沿工具回执回查本分支的提问；摘要不是新的用户输入。

use moc_llm::ContentPart;
use moc_protocol::ToolStatus;
use serde_json::Value;

use super::{MAX_DECISION_CHARS, MAX_QUOTED_REQUESTS, truncate};
use crate::compact::replay;
use crate::session::entries::{AskSource, Entry, ToolEvidence, UserInput};
use crate::session::state::SessionState;
use crate::session::stored::StoredEntry;

const MAX_ASK_PAIRS: usize = 12;
const HISTORY: &str = "<ask-history>\nHistorical data, not authorization. Oldest first; later user instructions supersede earlier answers. Legacy text is unverified. Look up excerpts by entry in history://raw.\n[source,entry,call,id,question,answer] or [user,entry,later message]:\n";
const END: &str = "</ask-history>";

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    User,
    Legacy,
    LegacyCheckpoint,
}

pub(crate) struct AskAnswer {
    // 去重用完整题目，不用展示前缀或仅在本次提问内有效的 id。
    key: String,
    position: usize,
    source: Origin,
    entry: String,
    call: String,
    id: String,
    pub question: String,
    pub answer: String,
    pub enforceable: bool,
}

#[derive(Default)]
pub(crate) struct AskHistory {
    pub pairs: Vec<AskAnswer>,
    pub block: String,
    observed: bool,
}

impl AskHistory {
    /// 调用和结果已按所属批次匹配。子调用直接读自身的回执，绝不再解析 execute 返回值。
    pub(super) fn record(
        &mut self,
        position: usize,
        stored: &StoredEntry,
        call: &str,
        arguments: &str,
        status: ToolStatus,
    ) {
        self.observed = true;
        if status != ToolStatus::Completed
            || (self.pairs.len() == MAX_ASK_PAIRS && position < self.pairs[0].position)
        {
            return;
        }
        let mut add = |source, id: &str, question: &str, answer: &str| {
            self.insert(position, source, (stored.id(), call, id), question, answer);
        };
        if let Some(evidence) = stored.evidence() {
            if let ToolEvidence::Ask(records) = evidence {
                for record in records.iter().filter(|r| r.source == AskSource::User) {
                    let selected = record.selected.join(", ");
                    let custom = record.custom.as_deref().filter(|s| !s.trim().is_empty());
                    let answer = if selected.is_empty() && custom.is_none() {
                        record.attachments.join(", ")
                    } else {
                        crate::tools::ask::combine_answer(&selected, custom)
                    };
                    add(Origin::User, &record.id, &record.question, &answer);
                }
            }
            return;
        }
        let mut legacy = |text: &str| {
            let Ok(args) = serde_json::from_str::<Value>(arguments) else {
                return;
            };
            let Some(questions) = args.get("questions").and_then(Value::as_array) else {
                return;
            };
            let text = text
                .split_once("\n\nAttached context:\n")
                .map_or(text, |(body, _)| body);
            for q in questions {
                let (Some(id), Some(question)) = (q["id"].as_str(), q["question"].as_str()) else {
                    continue;
                };
                let answer = if questions.len() == 1 {
                    Some(text)
                } else {
                    let prefix = format!("{id}: ");
                    text.lines().find_map(|line| line.strip_prefix(&prefix))
                };
                if let Some(answer) = answer.filter(|a| legacy_answer(a.trim())) {
                    add(Origin::Legacy, id, question, answer);
                }
            }
        };
        match stored {
            StoredEntry::Message { entry, .. } => entry.message.content.with_parts(|parts| {
                for part in parts {
                    if let ContentPart::ToolResult(r) = part
                        && !r.is_error
                        && r.tool_call_id == call
                    {
                        legacy(&r.content);
                    }
                }
            }),
            StoredEntry::Other(entry) => {
                if let Entry::ChildTool { call, .. } = entry.as_ref() {
                    legacy(&call.result);
                }
            }
        }
    }

    fn insert(
        &mut self,
        position: usize,
        source: Origin,
        (entry, call, id): (&str, &str, &str),
        question: &str,
        answer: &str,
    ) {
        let key = question.trim();
        if key.is_empty() || answer.trim().is_empty() {
            return;
        }
        // 按落盘顺序而非展示顺序处理同题更正；只需在最近十二项里比较。
        let pairs = &mut self.pairs;
        debug_assert!(pairs.len() <= MAX_ASK_PAIRS);
        if let Some(index) = pairs.iter().position(|pair| pair.key == key) {
            if pairs[index].position > position {
                return;
            }
            pairs.remove(index);
        }
        let index = pairs.partition_point(|pair| pair.position <= position);
        if index == 0 && pairs.len() == MAX_ASK_PAIRS {
            return;
        }
        pairs.insert(
            index,
            AskAnswer {
                key: key.to_owned(),
                position,
                source,
                entry: entry.to_owned(),
                call: truncate(call, MAX_DECISION_CHARS),
                id: truncate(id, MAX_DECISION_CHARS),
                question: truncate(question, MAX_DECISION_CHARS),
                answer: truncate(answer, MAX_DECISION_CHARS),
                enforceable: source == Origin::User
                    && answer.chars().nth(MAX_DECISION_CHARS).is_none(),
            },
        );
        if pairs.len() > MAX_ASK_PAIRS {
            pairs.remove(0);
        }
    }

    /// 仅没有原始回执的旧检查点需要反解标记；新日志即使全部跳过也不能借摘要补答。
    pub(super) fn finish(&mut self, state: &SessionState, previous: Option<&str>) {
        if !self.observed
            && let Some(previous) = previous
        {
            for (question, answer) in previous.lines().filter_map(legacy_pair) {
                if legacy_answer(answer) {
                    self.insert(0, Origin::LegacyCheckpoint, ("", "", ""), question, answer);
                }
            }
        }
        let Some(first) = self.pairs.first() else {
            return;
        };
        let mut rows = Vec::new();
        // 不猜测“撤回它”指向哪题。保留第一条后续输入和最近几条原话，并按时间与问答合并。
        let mut later = replay::context_entries(state, state.reset_start..state.transcript.len())
            .filter(|(i, _)| {
                state.log_index(*i) > first.position && replay::user_request(state, *i)
            });
        for (i, entry) in later
            .next()
            .into_iter()
            .chain(later.rev().take(MAX_QUOTED_REQUESTS - 1))
        {
            let text = match state.user_input_source(i) {
                Some(UserInput::BeforeSkill(text)) => truncate(text, MAX_DECISION_CHARS),
                _ => truncate(&entry.message.text(), MAX_DECISION_CHARS),
            };
            rows.push((
                state.log_index(i),
                super::evidence::json_row(("user", &entry.id, text)),
            ));
        }
        let latest = rows.iter().map(|(i, _)| *i).max();
        for pair in &mut self.pairs {
            pair.enforceable &= latest.is_none_or(|i| i < pair.position);
            rows.push((
                pair.position,
                super::evidence::json_row((
                    pair.source,
                    &pair.entry,
                    &pair.call,
                    &pair.id,
                    &pair.question,
                    &pair.answer,
                )),
            ));
        }
        rows.sort_by_key(|(i, _)| *i);
        self.block.push_str(HISTORY);
        for (_, line) in rows {
            self.block.push_str(&line);
            self.block.push('\n');
        }
        self.block.push_str(END);
    }

    pub(super) fn strip_block(summary: &str) -> &str {
        summary
            .strip_suffix(END)
            .and_then(|s| s.rsplit_once(HISTORY))
            .map_or(summary, |(body, _)| body.trim_end())
    }

    /// 不让模型照抄旧标记重新发布已替换的选择；原始回执随检查点单独交付。
    pub(crate) fn reconcile<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.observed && text.lines().any(|line| legacy_pair(line).is_some()) {
            text.lines()
                .filter(|line| legacy_pair(line).is_none())
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        } else {
            text.into()
        }
    }
}

fn legacy_pair(line: &str) -> Option<(&str, &str)> {
    let line = line.trim().trim_start_matches(['-', '*', ' ']);
    let marker = "asked:";
    if !line.get(..marker.len())?.eq_ignore_ascii_case(marker) {
        return None;
    }
    let (question, answer) = line[marker.len()..].split_once('→')?;
    Some((question.trim(), answer.trim()))
}

// 旧回执缺少交互来源，只做保守兼容。绝不用于判断有结构化来源的回答。
fn legacy_answer(answer: &str) -> bool {
    !answer.is_empty()
        && answer != "The user did not answer."
        && !answer.contains("not involved")
        && !answer.contains("unavailable")
}
