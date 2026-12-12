//! 只为已有收尾正文的工作段生成摘要，不读取归档的工具结果正文。
use super::FrozenPageRefs;
use super::preview::file_stats;
use moc_llm::{ContentPart, ReasoningBlock, Role, ToolCall};
use moc_protocol::methods::{
    HistoryViewTarget, HistoryWork, HistoryWorkChange, ToolDiff, TranscriptEntry,
};
use std::collections::HashMap;

fn starts_turn(entry: &TranscriptEntry) -> bool {
    entry.bash.is_some()
        || (entry.message.role == Role::User
            && entry.agent.is_none()
            && entry.agent_result.is_none()
            && entry.compaction.is_none()
            && entry.goal_round.is_none()
            && entry.job_notice.is_none()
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
        .find(|entry| entry.message.role != Role::Custom || entry.bash.is_some())
        .is_some_and(|entry| !starts_turn(entry))
    {
        return None;
    }
    let boundary = frozen.transcript[..end]
        .iter()
        .rposition(|entry| starts_turn(entry));
    if boundary.is_some_and(|i| frozen.transcript[i].bash.is_some()) {
        return None;
    }
    let start = boundary.map_or(0, |i| i + 1);
    let range = &frozen.transcript[start..end];
    let first = &frozen.transcript[start];
    let mut summary = HistoryWork {
        first_id: first.id.clone(),
        last_id: reply.id.clone(),
        at_ms: first.at_ms,
        has_text: false,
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
    for (position, entry) in frozen.transcript[start..=end].iter().enumerate() {
        if entry.message.role != Role::Assistant {
            visible |= entry.compaction.is_some()
                || entry.agent.is_some()
                || entry.agent_result.is_some()
                || entry.goal_round.is_some();
            continue;
        }
        let is_reply = position == range.len();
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
    if !visible {
        return None;
    }
    if reply_index > 0 {
        // 保留原始 part 下标供 block_ids 和全文定位使用，正文时间窗仅对非空 Text 计数。
        reply.message.content = reply.message.content.with_parts(|parts| {
            let mut content = vec![ContentPart::ResponsePhase(String::new()); reply_index];
            content.push(parts[reply_index].clone());
            content.into()
        });
        if let Some(response) = &mut reply.response {
            response
                .text_spans
                .drain(..skipped_texts.min(response.text_spans.len()));
        }
    }
    Some((start, summary))
}
