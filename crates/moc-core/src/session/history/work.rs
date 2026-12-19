//! 只为已有收尾正文的工作段生成摘要，不读取归档的工具结果正文。
use super::FrozenPageRefs;
use super::preview::file_stats;
use moc_llm::{ContentPart, ReasoningBlock, Role, ToolCall};
use moc_protocol::methods::{
    HistoryViewTarget, HistoryWork, HistoryWorkChange, ToolDiff, TranscriptEntry,
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// 起点严格递增，只有已封闭的轮次缓存摘要。仍在追加的末轮不复用旧投影。
#[derive(Debug, Clone)]
pub(in crate::session) struct TurnMark {
    pub(super) start: usize,
    fold: OnceLock<Option<Arc<Fold>>>,
}

impl TurnMark {
    pub(in crate::session) fn new(start: usize, entry: &TranscriptEntry) -> Option<Self> {
        (start == 0 || starts_turn(entry)).then(|| Self {
            start,
            fold: OnceLock::new(),
        })
    }
}

#[derive(Debug)]
struct Fold {
    summary: HistoryWork,
    reply_index: usize,
    skipped_texts: usize,
}

fn starts_turn(entry: &TranscriptEntry) -> bool {
    entry.bash.is_some()
        || (entry.message.role == Role::User
            && entry.agent.is_none()
            && entry.agent_result.is_none()
            && entry.compaction.is_none()
            && entry.goal_round.is_none()
            && entry.job_notice.is_none()
            && entry.swarm_wake.is_none()
            && entry.reminder.is_none())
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

pub(super) fn before_reply(
    frozen: &FrozenPageRefs,
    end: usize,
    reply: &mut TranscriptEntry,
) -> Option<(usize, HistoryWork)> {
    if reply.message.role != Role::Assistant
        || reply.message.content.tool_call_ids().next().is_some()
        || !frozen.transcript_ids_unique
    {
        return None;
    }
    // 只有本轮最后一条回复能收拢前文，续跑中的中间回复不能截断工作段。
    if frozen.transcript[end + 1..]
        .iter()
        .find(|entry| {
            entry.message.role != Role::Custom
                || entry.bash.is_some()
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
    let mut diffs: HashMap<_, _> = range
        .iter()
        .filter_map(|entry| {
            let tool = entry.tool.as_ref()?;
            let diff = tool.diff.as_ref()?;
            Some((tool.tool_call_id.as_str(), (entry.id.as_str(), diff)))
        })
        .collect();
    let mut visible = false;
    let mut skipped_texts = 0;
    let mut reply_index = 0;
    let mut page_start = 0;
    for (position, entry) in frozen.transcript[start..=end].iter().enumerate() {
        if entry.message.role != Role::Assistant {
            visible |= entry.compaction.is_some()
                || entry.agent.is_some()
                || entry.agent_result.is_some()
                || entry.goal_round.is_some()
                || entry.swarm_wake.is_some();
            continue;
        }
        let is_reply = position == range.len();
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
