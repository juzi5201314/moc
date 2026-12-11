//! Web 对话的轻量投影。原始条目与补丁仍由同一个只读历史入口获取。

use super::{FrozenPageRefs, serialized_bytes, truncate_text};
use crate::error::CoreError;
use moc_i18n::t;
use moc_llm::{ContentPart, ReasoningBlock};
use moc_protocol::methods::{
    DiffLineKind, HistoryChildChange, HistoryChildGroup, HistoryChildPreview, HistoryFileStat,
    HistoryView, HistoryViewTarget, ToolDiff, TranscriptChildCall, TranscriptEntry,
};
use std::collections::HashSet;

pub(super) const PAGE_BYTES: usize = 512 * 1024;
const ENTRY_CONTENT_BYTES: usize = 64 * 1024;
const ARGUMENT_BYTES: usize = 8 * 1024;
const TOOL_RESULT_BYTES: usize = 4 * 1024;
const CHILD_PAGE_BYTES: usize = 192 * 1024;
const CHILD_PAGE_ROWS: usize = 24;

/// 保留 part 顺序；省略的图片用不参与展示的 phase 占位，避免错配已落盘的 block id。
pub(super) fn project_entry(entry: &mut TranscriptEntry) -> Vec<u32> {
    let mut deferred = Vec::new();
    let mut remaining = ENTRY_CONTENT_BYTES;
    let message = &mut entry.message;
    let parts = message.content.with_parts(|parts| {
        let mut preview = Vec::with_capacity(parts.len());
        for (index, part) in parts.iter().enumerate() {
            let (part, changed) = match part {
                ContentPart::Text(text) => {
                    if let Some(stub) = crate::resources::attach::stub_attachment(text) {
                        // 引用正文与附件分别显示；保留可解析的附件标记，不发送注入的全文。
                        (ContentPart::Text(stub), false)
                    } else {
                        let limit = remaining.clamp(128, ENTRY_CONTENT_BYTES);
                        let (text, changed) = truncate_text(text, limit);
                        (ContentPart::Text(text), changed)
                    }
                }
                ContentPart::Image { .. } if serialized_bytes(part) > remaining => {
                    (ContentPart::ResponsePhase(String::new()), true)
                }
                ContentPart::Reasoning(reasoning) if serialized_bytes(part) > remaining => {
                    let text = reasoning.display_text().unwrap_or_default();
                    let (text, _) = truncate_text(&text, remaining.max(128));
                    (ContentPart::Reasoning(ReasoningBlock::text(text)), true)
                }
                ContentPart::ToolCall(call) if call.arguments.len() > ARGUMENT_BYTES => {
                    let mut call = call.clone();
                    call.arguments = arguments_preview(&call.arguments);
                    (ContentPart::ToolCall(call), true)
                }
                ContentPart::ToolResult(result) => {
                    let (content, changed) = output_preview(&result.content);
                    let keep_images = serialized_bytes(&result.images) <= remaining;
                    (
                        ContentPart::ToolResult(moc_llm::ToolResult {
                            tool_call_id: result.tool_call_id.clone(),
                            content,
                            is_error: result.is_error,
                            images: if keep_images {
                                result.images.clone()
                            } else {
                                Vec::new()
                            },
                        }),
                        changed || !keep_images && !result.images.is_empty(),
                    )
                }
                _ => (part.clone(), false),
            };
            remaining = remaining.saturating_sub(serialized_bytes(&part));
            if changed {
                deferred.push(index as u32);
            }
            preview.push(part);
        }
        preview
    });
    message.content = parts.into();
    deferred
}

pub(super) fn project_diff(entry: &mut TranscriptEntry) -> Vec<HistoryFileStat> {
    let Some(diff) = entry.tool.as_mut().and_then(|tool| tool.diff.as_mut()) else {
        return Vec::new();
    };
    let (preview, deferred) = diff_preview(diff);
    if !deferred {
        return Vec::new();
    }
    let stats = file_stats(diff);
    *diff = preview;
    stats
}

fn output_preview(output: &str) -> (String, bool) {
    if output.len() <= TOOL_RESULT_BYTES {
        return (output.to_owned(), false);
    }
    // 分页、导流和执行状态提示通常在输出末尾，省略中间的正文。
    let tail = output.trim_end_matches('\n');
    let mut start = tail.len().saturating_sub(TOOL_RESULT_BYTES / 4);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    let suffix = tail[start..]
        .split_once('\n')
        .map_or(&tail[start..], |(_, rest)| rest);
    let (mut head, _) = truncate_text(output, TOOL_RESULT_BYTES - suffix.len() - 2);
    if !suffix.is_empty() {
        head.push('\n');
        head.push_str(suffix);
    }
    (head, true)
}
fn arguments_preview(arguments: &str) -> String {
    let Ok(mut object) =
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(arguments)
    else {
        return truncate_text(arguments, ARGUMENT_BYTES).0;
    };
    // 保住短参数（路径、计数、动作等）；大正文、脚本和批量参数只在详情中返回。
    let mut remaining = ARGUMENT_BYTES.saturating_sub(2);
    object.retain(|key, value| {
        if let serde_json::Value::String(text) = value {
            if text.len() > 1024 {
                *text = truncate_text(text, 1024).0;
            }
        }
        let size = serialized_bytes(key) + serialized_bytes(value) + 2;
        if size > remaining {
            return false;
        }
        remaining -= size;
        true
    });
    serde_json::Value::Object(object).to_string()
}

pub(super) fn child_groups(
    frozen: &FrozenPageRefs,
    entry: &TranscriptEntry,
    seen: &HashSet<String>,
) -> Vec<HistoryChildGroup> {
    let parents: HashSet<&str> = entry.message.content.tool_call_ids().collect();
    let mut groups = Vec::new();
    for parent in parents {
        if seen.contains(parent) {
            continue;
        }
        let Some(indexes) = frozen.child_calls_by_parent.get(parent) else {
            continue;
        };
        groups.push(HistoryChildGroup {
            parent_tool_call_id: parent.to_owned(),
            count: indexes.len().try_into().expect("子工具数量可编码为游标"),
            changes: indexes
                .iter()
                .filter_map(|&index| {
                    let call = &frozen.child_calls[index];
                    let diff = call.diff.as_ref()?;
                    Some(HistoryChildChange {
                        id: call.id.clone(),
                        files: file_stats(diff),
                    })
                })
                .collect(),
        });
    }
    groups
}

fn file_stats(diff: &ToolDiff) -> Vec<HistoryFileStat> {
    diff.files
        .iter()
        .map(|file| {
            let mut stat = HistoryFileStat {
                path: file.path.clone(),
                added: 0,
                removed: 0,
            };
            for line in file.hunks.iter().flat_map(|hunk| &hunk.lines) {
                match line.kind {
                    DiffLineKind::Insert => stat.added += 1,
                    DiffLineKind::Delete => stat.removed += 1,
                    DiffLineKind::Equal => {}
                }
            }
            stat
        })
        .collect()
}
fn diff_preview(diff: &ToolDiff) -> (ToolDiff, bool) {
    let mut changed = false;
    let preview = ToolDiff {
        truncated: diff.truncated,
        files: diff
            .files
            .iter()
            .map(|file| {
                let mut remaining = 6;
                let mut preview = moc_protocol::methods::ToolFileDiff {
                    path: file.path.clone(),
                    hunks: Vec::new(),
                };
                for hunk in &file.hunks {
                    if remaining == 0 {
                        changed = true;
                        break;
                    }
                    changed |= hunk.lines.len() > remaining;
                    let lines: Vec<_> = hunk
                        .lines
                        .iter()
                        .take(remaining)
                        .map(|line| {
                            let (text, cropped) = truncate_text(&line.text, 512);
                            changed |= cropped;
                            moc_protocol::methods::DiffLine {
                                text,
                                ..line.clone()
                            }
                        })
                        .collect();
                    remaining -= lines.len();
                    preview.hunks.push(moc_protocol::methods::DiffHunk {
                        old_start: hunk.old_start,
                        new_start: hunk.new_start,
                        lines,
                    });
                }
                preview
            })
            .collect(),
    };
    (preview, changed)
}

fn child_preview(call: &TranscriptChildCall) -> HistoryChildPreview {
    let (result, result_deferred) = output_preview(&call.result);
    let arguments_deferred = call.arguments.len() > ARGUMENT_BYTES;
    let (diff, diff_deferred) = call.diff.as_ref().map_or((None, false), |diff| {
        let (preview, deferred) = diff_preview(diff);
        (Some(preview), deferred)
    });
    HistoryChildPreview {
        preview: TranscriptChildCall {
            id: call.id.clone(),
            parent_tool_call_id: call.parent_tool_call_id.clone(),
            name: call.name.clone(),
            arguments: if arguments_deferred {
                arguments_preview(&call.arguments)
            } else {
                call.arguments.clone()
            },
            result,
            status: call.status,
            duration_ms: call.duration_ms,
            diff,
        },
        deferred: result_deferred || arguments_deferred || diff_deferred,
    }
}

fn not_found(id: &str) -> CoreError {
    CoreError::Session(t!("core.err.transcript_msg_missing", id = id).into_owned())
}

pub(super) fn view(
    frozen: &FrozenPageRefs,
    target: HistoryViewTarget,
) -> Result<HistoryView, CoreError> {
    Ok(match target {
        HistoryViewTarget::Entry { id } => {
            let index = frozen
                .transcript_position(&id)
                .ok_or_else(|| not_found(&id))?;
            HistoryView::Entry {
                entry: (*frozen.transcript[index]).clone(),
            }
        }
        HistoryViewTarget::Child {
            parent_tool_call_id,
            id,
        } => {
            let call = frozen
                .child_calls_by_parent
                .get(&parent_tool_call_id)
                .into_iter()
                .flatten()
                .map(|&index| &frozen.child_calls[index])
                .find(|call| call.id == id)
                .ok_or_else(|| not_found(&id))?;
            HistoryView::Child { call: call.clone() }
        }
        HistoryViewTarget::Children {
            parent_tool_call_id,
            offset,
        } => {
            let indexes = frozen
                .child_calls_by_parent
                .get(&parent_tool_call_id)
                .ok_or_else(|| not_found(&parent_tool_call_id))?;
            let start = offset as usize;
            let suffix = indexes
                .get(start..)
                .ok_or_else(|| not_found(&parent_tool_call_id))?;
            let rows = CHILD_PAGE_ROWS - start % CHILD_PAGE_ROWS;
            let mut items = Vec::with_capacity(suffix.len().min(rows));
            let mut size = 2;
            for &index in suffix.iter().take(rows) {
                let item = child_preview(&frozen.child_calls[index]);
                let bytes = serialized_bytes(&item) + 1;
                if !items.is_empty() && size + bytes > CHILD_PAGE_BYTES {
                    break;
                }
                size += bytes;
                items.push(item);
            }
            let end = start + items.len();
            let next_offset =
                (end < indexes.len()).then(|| u32::try_from(end).expect("子工具数量可编码为游标"));
            HistoryView::Children { items, next_offset }
        }
    })
}
