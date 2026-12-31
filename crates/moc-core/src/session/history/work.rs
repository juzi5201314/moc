//! 只为已有收尾正文的工作段生成摘要，不读取归档的工具结果正文。
use super::FrozenPageRefs;
use super::preview::file_stats;
use moc_llm::{ContentPart, FinishReason, ReasoningBlock, Role, ToolCall};
use moc_protocol::methods::{
    HistoryTurnOutline, HistoryViewTarget, HistoryWork, HistoryWorkChange, ToolDiff,
    TranscriptEntry,
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

const OUTLINE_PROMPT_CHARS: usize = 140;
const OUTLINE_REPLY_CHARS: usize = 180;

/// 起点严格递增，只有已封闭的轮次缓存摘要。仍在追加的末轮不复用旧投影。
#[derive(Debug, Clone)]
pub(in crate::session) struct TurnMark {
    pub(super) start: usize,
    fold: OnceLock<Option<Arc<Fold>>>,
    outline: OnceLock<Option<Arc<TurnOutline>>>,
    changes: OnceLock<Arc<[HistoryWorkChange]>>,
}

impl TurnMark {
    pub(in crate::session) fn new(start: usize, entry: &TranscriptEntry) -> Option<Self> {
        (start == 0 || starts_turn(entry)).then(|| Self {
            start,
            fold: OnceLock::new(),
            outline: OnceLock::new(),
            changes: OnceLock::new(),
        })
    }
}

#[derive(Debug)]
struct Fold {
    summary: HistoryWork,
    reply_index: usize,
    skipped_texts: usize,
}

#[derive(Debug)]
struct TurnOutline {
    entry_id: String,
    at_ms: u64,
    prompt: String,
    reply: String,
}

fn starts_turn(entry: &TranscriptEntry) -> bool {
    entry.bash.is_some() || entry.is_user_bubble()
}

fn visible_reasoning(reasoning: &ReasoningBlock) -> bool {
    match reasoning {
        ReasoningBlock::Text { text, .. } => !text.is_empty(),
        _ => reasoning
            .display_text()
            .is_some_and(|text| !text.is_empty()),
    }
}

fn final_text(parts: &[ContentPart]) -> Option<usize> {
    let index = parts.iter().rposition(|part| match part {
        ContentPart::Text(text) => !text.trim().is_empty(),
        ContentPart::Reasoning(reasoning) => visible_reasoning(reasoning),
        _ => false,
    })?;
    matches!(parts[index], ContentPart::Text(_)).then_some(index)
}

/// 回复本身也可能夹带思考或中间正文。展开时只补回最终正文以前的部分。
pub(super) fn reply_prefix(reply: &TranscriptEntry) -> Option<TranscriptEntry> {
    let prefix = reply.message.content.with_parts(|parts| {
        let end = final_text(parts)?;
        (end > 0).then(|| parts[..end].to_vec())
    })?;
    let mut entry = reply.clone();
    entry.message.content = prefix.into();
    entry.finish_reason = None;
    Some(entry)
}

fn collect_changes(
    frozen: &FrozenPageRefs,
    call: &ToolCall,
    at_ms: u64,
    result: Option<(&str, &ToolDiff)>,
    changes: &mut Vec<HistoryWorkChange>,
) {
    // 与 Web 的改动列表一致，子调用先于父调用。
    if let Some(indices) = frozen.child_calls_by_parent.get(&call.id) {
        for &index in indices {
            let child = &frozen.child_calls[index];
            let Some(diff) = &child.diff else { continue };
            changes.push(HistoryWorkChange {
                tool_call_id: child.id.clone(),
                name: call.name.clone(),
                at_ms,
                target: HistoryViewTarget::ChildDiff {
                    parent_tool_call_id: call.id.clone(),
                    id: child.id.clone(),
                },
                files: file_stats(diff),
            });
        }
    }
    if let Some((id, diff)) = result {
        changes.push(HistoryWorkChange {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            at_ms,
            target: HistoryViewTarget::EntryDiff { id: id.to_owned() },
            files: file_stats(diff),
        });
    }
}

fn change_results(entries: &[Arc<TranscriptEntry>]) -> HashMap<&str, (&str, &ToolDiff)> {
    entries
        .iter()
        .filter_map(|entry| {
            let tool = entry.tool.as_ref()?;
            let diff = tool.diff.as_ref()?;
            Some((tool.tool_call_id.as_str(), (entry.id.as_str(), diff)))
        })
        .collect()
}

/// 仅索引首屏未包含的前缀；已封闭的整轮可复用，末轮和截断轮不缓存。
pub(super) fn earlier_changes(frozen: &FrozenPageRefs, cursor: usize) -> Vec<HistoryWorkChange> {
    let mut changes = Vec::new();
    for (index, mark) in frozen.turns.iter().enumerate() {
        if mark.start >= cursor {
            break;
        }
        let next = frozen.turns.get(index + 1);
        let end = next.map_or(cursor, |mark| mark.start.min(cursor));
        let collect = || {
            let entries = &frozen.transcript[mark.start..end];
            let mut diffs = change_results(entries);
            let mut records = Vec::new();
            for entry in entries {
                // 归档消息的调用 ID 常驻内存；没有改动的调用无需还原参数和正文。
                if !entry.message.content.tool_call_ids().any(|id| {
                    diffs.contains_key(id) || frozen.child_calls_by_parent.contains_key(id)
                }) {
                    continue;
                }
                entry.message.content.with_parts(|parts| {
                    for part in parts {
                        if let ContentPart::ToolCall(call) = part {
                            collect_changes(
                                frozen,
                                call,
                                entry.at_ms,
                                diffs.remove(call.id.as_str()),
                                &mut records,
                            );
                        }
                    }
                });
            }
            records
        };
        if next.is_some_and(|next| next.start <= cursor) {
            changes.extend_from_slice(mark.changes.get_or_init(|| collect().into()));
        } else {
            changes.extend(collect());
        }
    }
    changes
}

pub(super) fn before_reply(
    frozen: &FrozenPageRefs,
    end: usize,
    reply: &mut TranscriptEntry,
) -> Option<(usize, HistoryWork)> {
    if reply.message.role != Role::Assistant
        || !matches!(
            reply.finish_reason,
            None | Some(FinishReason::Stop | FinishReason::StopSequence)
        )
        || reply.message.content.tool_call_ids().next().is_some()
        || !frozen.transcript_ids_unique
    {
        return None;
    }
    // 旧日志的正文可能没有结束原因。后续活动或单独补写的提示终态可能使正文成为中间回复，
    // 此时保留各段原文，交给 Web 根据完整轮次判断。
    if frozen.transcript[end + 1..]
        .iter()
        .find(|entry| {
            entry.message.role != Role::Custom
                || entry.bash.is_some()
                || entry.finish_reason.is_some()
                || entry.compaction.is_some()
                || entry.agent.is_some()
                || entry.agent_result.is_some()
                || entry.goal_round.is_some()
                || entry.swarm_wake.is_some()
        })
        .is_some_and(|entry| !starts_turn(entry))
    {
        return None;
    }
    let next = frozen.turns.partition_point(|mark| mark.start <= end);
    let mark = &frozen.turns[next - 1];
    let head = &frozen.transcript[mark.start];
    if head.bash.is_some() {
        return None;
    }
    let start = mark.start + usize::from(starts_turn(head));
    let create = || summarize(frozen, start, end).map(Arc::new);
    let fold = if next == frozen.turns.len() {
        create()?
    } else {
        mark.fold.get_or_init(create).clone()?
    };
    debug_assert_eq!(reply.id, fold.summary.last_id);
    if fold.reply_index > 0 {
        // 保留原始 part 下标供 block_ids 和全文定位使用，正文时间窗仅对非空 Text 计数。
        reply.message.content = reply.message.content.with_parts(|parts| {
            let mut content = vec![ContentPart::ResponsePhase(String::new()); fold.reply_index];
            content.push(parts[fold.reply_index].clone());
            content.into()
        });
        if let Some(response) = &mut reply.response {
            response
                .text_spans
                .drain(..fold.skipped_texts.min(response.text_spans.len()));
        }
    }
    Some((start, fold.summary.clone()))
}

fn summarize(frozen: &FrozenPageRefs, start: usize, end: usize) -> Option<Fold> {
    let range = &frozen.transcript[start..end];
    let first = &frozen.transcript[start];
    let mut summary = HistoryWork {
        first_id: first.id.clone(),
        last_id: frozen.transcript[end].id.clone(),
        at_ms: first.at_ms,
        has_text: false,
        page_starts: Vec::new(),
        changes: Vec::new(),
    };
    let mut diffs = change_results(range);
    let mut visible = false;
    let mut skipped_texts = 0;
    let mut reply_index = 0;
    let mut page_start = 0;
    let mut legacy_reply = false;
    for (position, entry) in frozen.transcript[start..=end].iter().enumerate() {
        if entry.message.role != Role::Assistant {
            // 旧记录没有结束原因，明确的唤醒才足以确认上一条正文已交付。
            if legacy_reply
                && (entry.goal_round.is_some()
                    || entry.swarm_wake.is_some()
                    || entry.agent.as_ref().is_some_and(|meta| {
                        meta.delivery == moc_protocol::AgentMessageOutcome::Woken
                    }))
            {
                return None;
            }
            // 未静音的疑似降智提醒必须常显在时间线上，不能被收入折叠工作段。
            if entry
                .degradation
                .as_ref()
                .is_some_and(|notice| !notice.dismissed)
            {
                return None;
            }
            visible |= entry.compaction.is_some()
                || entry.agent.is_some()
                || entry.agent_result.is_some()
                || entry.goal_round.is_some()
                || entry.swarm_wake.is_some();
            continue;
        }
        let is_reply = position == range.len();
        // 摘要只有一个最终正文槽，不能吞掉同一条提问下先前的正式答复。
        if !is_reply {
            let text_only = entry.message.content.has_text()
                && entry.message.content.tool_call_ids().next().is_none();
            if text_only
                && matches!(
                    entry.finish_reason,
                    Some(FinishReason::Stop | FinishReason::StopSequence)
                )
            {
                return None;
            }
            legacy_reply = text_only && entry.finish_reason.is_none();
        }
        // 在下一次模型响应之前分页，单次并行调用对应的结果不会落到另一页。
        if !is_reply && position - page_start >= 24 {
            summary.page_starts.push(position.try_into().ok()?);
            page_start = position;
        }
        entry.message.content.with_parts(|parts| {
            let parts = if is_reply {
                reply_index = final_text(parts)?;
                &parts[..reply_index]
            } else {
                parts
            };
            for part in parts {
                match part {
                    ContentPart::Text(text) if !text.is_empty() => {
                        skipped_texts += usize::from(is_reply);
                        summary.has_text |= !text.trim().is_empty();
                        visible |= summary.has_text;
                    }
                    ContentPart::Reasoning(reasoning) if !visible => {
                        visible = visible_reasoning(reasoning);
                    }
                    ContentPart::ToolCall(call) => {
                        // 计划与子代理交付始终常显，不能被收入工作段。
                        if matches!(call.name.as_str(), "exit_plan" | "yield") {
                            return None;
                        }
                        visible = true;
                        collect_changes(
                            frozen,
                            call,
                            entry.at_ms,
                            diffs.remove(call.id.as_str()),
                            &mut summary.changes,
                        );
                    }
                    _ => {}
                }
            }
            Some(())
        })?;
    }
    visible.then_some(Fold {
        summary,
        reply_index,
        skipped_texts,
    })
}

/// 生成 `frozen.turns[0..count]` 中各用户消息轮的轻量导航索引；所有目标轮均已封闭，复用 `TurnMark` 缓存。
pub(super) fn earlier_outline(frozen: &FrozenPageRefs, count: usize) -> Vec<HistoryTurnOutline> {
    debug_assert!(count < frozen.turns.len());
    let mut items = Vec::with_capacity(count);
    for offset in 0..count {
        let mark = &frozen.turns[offset];
        let end = frozen.turns[offset + 1].start;
        let cached = mark
            .outline
            .get_or_init(|| summarize_outline(frozen, mark.start, end).map(Arc::new));
        if let Some(outline) = cached {
            items.push(HistoryTurnOutline {
                turn_offset: u32::try_from(offset).expect("轮次下标可编码为 u32"),
                entry_id: outline.entry_id.clone(),
                at_ms: outline.at_ms,
                prompt: outline.prompt.clone(),
                reply: outline.reply.clone(),
            });
        }
    }
    items
}

fn summarize_outline(frozen: &FrozenPageRefs, start: usize, end: usize) -> Option<TurnOutline> {
    let head = &frozen.transcript[start];
    if !head.is_user_bubble() {
        return None;
    }
    let prompt = extract_user_prompt(head);
    let reply = extract_reply_preview(&frozen.transcript[start + 1..end]);
    Some(TurnOutline {
        entry_id: head.id.clone(),
        at_ms: head.at_ms,
        prompt,
        reply,
    })
}

fn extract_user_prompt(entry: &TranscriptEntry) -> String {
    let mut acc = PreviewAccumulator::new(OUTLINE_PROMPT_CHARS);
    let mut fallback_attachment: Option<String> = None;
    let mut has_image = false;
    entry.message.content.with_parts(|parts| {
        for (index, part) in parts.iter().enumerate() {
            match part {
                ContentPart::Image { .. } => has_image = true,
                ContentPart::Text(text) => {
                    if moc_shared::attach::is_attachment(text) {
                        if text.starts_with("<moc-attachment kind=\"image\" ") {
                            has_image = true;
                        } else if fallback_attachment.is_none()
                            && let Some(att) = moc_shared::attach::parse_attachment(text)
                            && let Some(label) = att.reference.or_else(|| {
                                att.path.map(|path| {
                                    path.rsplit('/').find(|seg| !seg.is_empty()).unwrap_or(path)
                                })
                            })
                        {
                            fallback_attachment = Some(label.to_owned());
                        }
                        continue;
                    }
                    if text == "[image omitted]"
                        && let Some(ContentPart::Text(prev)) =
                            index.checked_sub(1).and_then(|i| parts.get(i))
                        && moc_shared::attach::is_attachment(prev)
                        && prev.starts_with("<moc-attachment kind=\"image\" ")
                    {
                        has_image = true;
                        continue;
                    }
                    if acc.push_plain(text) {
                        break;
                    }
                }
                _ => {}
            }
        }
    });
    let text = acc.finish();
    if !text.is_empty() {
        return text;
    }
    if let Some(label) = fallback_attachment {
        return compact_preview(&label, OUTLINE_PROMPT_CHARS, false);
    }
    if has_image {
        return "[Image]".to_owned();
    }
    String::new()
}

fn extract_reply_preview(entries: &[Arc<TranscriptEntry>]) -> String {
    for entry in entries.iter().rev() {
        if entry.message.role != Role::Assistant || !entry.message.content.has_text() {
            continue;
        }
        let found = entry.message.content.with_parts(|parts| {
            for part in parts.iter().rev() {
                if let ContentPart::Text(text) = part
                    && !text.trim().is_empty()
                {
                    return Some(compact_preview(text, OUTLINE_REPLY_CHARS, true));
                }
            }
            None
        });
        if let Some(preview) = found
            && !preview.is_empty()
        {
            return preview;
        }
    }
    String::new()
}

fn compact_preview(raw: &str, max_chars: usize, strip_md: bool) -> String {
    let mut acc = PreviewAccumulator::new(max_chars);
    if !strip_md {
        acc.push_plain(raw);
        return acc.finish();
    }
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            continue;
        }
        let cleaned = strip_line_prefix(trimmed);
        if acc.push_markdown_inline(cleaned) {
            break;
        }
        acc.pending_space = !acc.out.is_empty();
    }
    acc.finish()
}

fn strip_line_prefix(mut line: &str) -> &str {
    loop {
        if let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
            continue;
        }
        let hashes = line.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && hashes <= 6 && line.as_bytes().get(hashes) == Some(&b' ') {
            line = line[hashes + 1..].trim_start();
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        {
            line = rest.trim_start();
            continue;
        }
        return line;
    }
}

struct PreviewAccumulator {
    out: String,
    chars: usize,
    max_chars: usize,
    pending_space: bool,
    truncated: bool,
}

impl PreviewAccumulator {
    fn new(max_chars: usize) -> Self {
        Self {
            out: String::with_capacity(max_chars.min(256)),
            chars: 0,
            max_chars,
            pending_space: false,
            truncated: false,
        }
    }

    fn push_char(&mut self, ch: char) -> bool {
        if ch.is_whitespace() {
            if !self.out.is_empty() {
                self.pending_space = true;
            }
            return false;
        }
        if self.chars >= self.max_chars {
            self.truncated = true;
            return true;
        }
        if self.pending_space {
            self.out.push(' ');
            self.chars += 1;
            self.pending_space = false;
            if self.chars >= self.max_chars {
                self.truncated = true;
                return true;
            }
        }
        self.out.push(ch);
        self.chars += 1;
        false
    }

    fn push_plain(&mut self, text: &str) -> bool {
        for ch in text.chars() {
            if self.push_char(ch) {
                return true;
            }
        }
        false
    }

    /// 剥离行内 Markdown 链接与常见强调标记，不破坏标识符内的单下划线。
    fn push_markdown_inline(&mut self, line: &str) -> bool {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let rest = &line[i..];
            if rest.starts_with("**") || rest.starts_with("__") || rest.starts_with("~~") {
                i += 2;
                continue;
            }
            if bytes[i] == b'`' {
                i += 1;
                continue;
            }
            if (bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[')) || bytes[i] == b'[' {
                let label_start = i + usize::from(bytes[i] == b'!') + 1;
                if let Some(rel_close) = line[label_start..].find("](") {
                    let url_start = label_start + rel_close + 2;
                    if let Some(rel_end) = line[url_start..].find(')') {
                        let label = &line[label_start..label_start + rel_close];
                        if self.push_markdown_inline(label) {
                            return true;
                        }
                        i = url_start + rel_end + 1;
                        continue;
                    }
                }
            }
            let ch = rest.chars().next().unwrap();
            if self.push_char(ch) {
                return true;
            }
            i += ch.len_utf8();
        }
        false
    }

    fn finish(mut self) -> String {
        if self.truncated {
            while self.out.ends_with(' ') {
                self.out.pop();
            }
            self.out.push('…');
        }
        self.out
    }
}
