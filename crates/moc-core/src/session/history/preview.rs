//! Web 对话的轻量投影。原始条目与补丁仍由同一个只读历史入口获取。

use super::result_stat::result_stat;
use super::{FrozenPageRefs, serialized_bytes, truncate_text};
use crate::error::CoreError;
use moc_i18n::t;
use moc_llm::{ContentPart, ReasoningBlock};
use moc_protocol::methods::{
    ChatHistoryPreview, DiffLineKind, HistoryChildChange, HistoryChildGroup, HistoryChildPreview,
    HistoryFileStat, HistoryResultStat, HistoryView, HistoryViewTarget, HistoryWork, ToolDiff,
    TranscriptChildCall, TranscriptEntry,
};
use std::collections::HashSet;

pub(super) const PAGE_BYTES: usize = 512 * 1024;
const ENTRY_CONTENT_BYTES: usize = 64 * 1024;
const ARGUMENT_BYTES: usize = 8 * 1024;
const TOOL_RESULT_BYTES: usize = 4 * 1024;
const CHILD_PAGE_BYTES: usize = 192 * 1024;
const CHILD_PAGE_ROWS: usize = 24;
/// 与 `truncate_text` 的省略标记相同，前端按同一文本识别截断。
const OMITTED: &str = "…[truncated]…";

/// 从窗口末尾向前投影。返回实际读到的最早位置，跨传输页仍以完整工作段为单位。
pub(super) fn chat_page(
    frozen: &FrozenPageRefs,
    start: usize,
    mut end: usize,
    limit: usize,
    mut remaining: usize,
    chat: &mut ChatHistoryPreview,
) -> (Vec<TranscriptEntry>, usize, usize) {
    let mut entries = Vec::with_capacity(limit.min(end - start));
    let mut seen = HashSet::new();
    while end > start && entries.len() < limit && remaining > 0 {
        let index = end - 1;
        let mut entry = (*frozen.transcript[index]).clone();
        let work = super::work::before_reply(frozen, index, &mut entry);
        let next = work.as_ref().map_or(index, |(start, _)| *start);
        let Some(size) = push_entry(
            frozen,
            entry,
            &mut seen,
            &mut entries,
            chat,
            work.map(|(_, summary)| summary),
            remaining,
        ) else {
            break;
        };
        end = next;
        remaining = remaining.saturating_sub(size);
    }
    entries.reverse();
    (entries, end, remaining)
}

/// 消息列表与展开的工作段使用同一预览规则，整条放得下才提交关联的统计和定位符。
fn push_entry(
    frozen: &FrozenPageRefs,
    mut entry: TranscriptEntry,
    seen: &mut HashSet<String>,
    entries: &mut Vec<TranscriptEntry>,
    chat: &mut ChatHistoryPreview,
    work: Option<HistoryWork>,
    remaining: usize,
) -> Option<usize> {
    super::fusion::bind_result(&mut entry);
    let omitted = project_entry(&mut entry);
    let changes = project_diff(&mut entry);
    let groups = child_groups(frozen, &entry, seen);
    let mut size = serialized_bytes(&entry) + 1 + serialized_bytes(&groups);
    if let Some(work) = &work {
        size += serialized_bytes(&entry.id) + serialized_bytes(work) + 2;
    }
    if !omitted.deferred.is_empty() {
        size += serialized_bytes(&entry.id) + serialized_bytes(&omitted.deferred) + 2;
    }
    if !changes.is_empty() {
        size += serialized_bytes(&entry.id) + serialized_bytes(&changes) + 2;
    }
    for (id, stat) in &omitted.stats {
        size += serialized_bytes(id) + serialized_bytes(stat) + 2;
    }
    if !entries.is_empty() && size > remaining {
        return None;
    }
    chat.preview_bytes = chat
        .preview_bytes
        .saturating_add(u32::try_from(size).unwrap_or(u32::MAX));
    if let Some(work) = work {
        chat.folded_work.insert(entry.id.clone(), work);
    }
    if !omitted.deferred.is_empty() {
        chat.deferred_entries
            .insert(entry.id.clone(), omitted.deferred);
    }
    if !changes.is_empty() {
        chat.entry_changes.insert(entry.id.clone(), changes);
    }
    chat.result_stats.extend(omitted.stats);
    seen.extend(groups.iter().map(|group| group.parent_tool_call_id.clone()));
    chat.child_groups.extend(groups);
    entries.push(entry);
    Some(size)
}

/// 单个条目的预览投影结果。
#[derive(Default)]
pub(super) struct EntryPreview {
    /// 省略了全文的内容块下标。
    pub deferred: Vec<u32>,
    /// 工具调用 ID → 被省略结果的计数。
    pub stats: Vec<(String, HistoryResultStat)>,
}

/// 保留 part 顺序；省略的图片用不参与展示的 phase 占位，避免错配已持久化的 block id。
///
/// 工具的展示原文与对应的结果块按同一规则截断；任一被截断，该块就记为省略，详情里取全文。
pub(super) fn project_entry(entry: &mut TranscriptEntry) -> EntryPreview {
    let mut projection = EntryPreview::default();
    let mut remaining = ENTRY_CONTENT_BYTES;
    let bash = entry.bash.is_some();
    let mut display = entry.tool.as_mut().and_then(|tool| tool.display.take());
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
                        let (text, mut changed) = truncate_text(text, limit);
                        if bash && let Some(display) = display.as_mut() {
                            let (preview, cropped) = truncate_text(display, limit);
                            *display = preview;
                            changed |= cropped;
                        }
                        (ContentPart::Text(text), changed)
                    }
                }
                ContentPart::Image { .. } if serialized_bytes(part) > remaining => {
                    (ContentPart::ResponsePhase(String::new()), true)
                }
                // 签名、加密推理和不透明数据只供上游回放；网页只展示文本，不计为省略。
                ContentPart::Reasoning(reasoning) => {
                    let text = reasoning.display_text().unwrap_or_default();
                    let limit = remaining.clamp(128, ENTRY_CONTENT_BYTES);
                    let (text, changed) = truncate_text(&text, limit);
                    (ContentPart::Reasoning(ReasoningBlock::text(text)), changed)
                }
                ContentPart::ToolCall(call) if call.arguments.len() > ARGUMENT_BYTES => {
                    let mut call = call.clone();
                    call.arguments = arguments_preview(&call.arguments);
                    (ContentPart::ToolCall(call), true)
                }
                ContentPart::ToolResult(result) => {
                    let (content, mut changed) = output_preview(&result.content);
                    if let Some(display) = display.as_mut() {
                        let (preview, cropped) = output_preview(display);
                        *display = preview;
                        changed |= cropped;
                    }
                    if changed {
                        projection
                            .stats
                            .push((result.tool_call_id.clone(), result_stat(&result.content)));
                    }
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
                projection.deferred.push(index as u32);
            }
            preview.push(part);
        }
        preview
    });
    message.content = parts.into();
    if let Some(tool) = entry.tool.as_mut() {
        tool.display = display;
    }
    if let Some(error) = entry.error.as_mut() {
        const ERROR_PREVIEW_BYTES: usize = 4 * 1024;
        if error.len() > ERROR_PREVIEW_BYTES {
            *error = truncate_text(error, ERROR_PREVIEW_BYTES).0;
        }
    }
    projection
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
    // 开头只截头部：末尾已由 suffix 保留，头尾截断会让同一段输出出现两次。
    let mut end =
        (TOOL_RESULT_BYTES - suffix.len() - OMITTED.len() - 1).min(tail.len() - suffix.len());
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    let mut head = String::with_capacity(end + OMITTED.len() + 1 + suffix.len());
    head.push_str(&output[..end]);
    head.push_str(OMITTED);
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

pub(super) fn file_stats(diff: &ToolDiff) -> Vec<HistoryFileStat> {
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
    let (result, result_cropped) = output_preview(&call.result);
    let (display, display_cropped) = call.display.as_deref().map_or((None, false), |display| {
        let (preview, cropped) = output_preview(display);
        (Some(preview), cropped)
    });
    let result_deferred = result_cropped || display_cropped;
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
            display,
        },
        deferred: result_deferred || arguments_deferred || diff_deferred,
        stat: result_deferred.then(|| result_stat(&call.result)),
    }
}

fn not_found(id: &str) -> CoreError {
    CoreError::Session(t!("core.err.transcript_msg_missing", id = id).into_owned())
}

fn entry<'a>(frozen: &'a FrozenPageRefs, id: &str) -> Result<&'a TranscriptEntry, CoreError> {
    let index = frozen
        .transcript_position(id)
        .ok_or_else(|| not_found(id))?;
    Ok(&frozen.transcript[index])
}

fn child<'a>(
    frozen: &'a FrozenPageRefs,
    parent_tool_call_id: &str,
    id: &str,
) -> Result<&'a TranscriptChildCall, CoreError> {
    frozen
        .child_calls_by_parent
        .get(parent_tool_call_id)
        .into_iter()
        .flatten()
        .map(|&index| &frozen.child_calls[index])
        .find(|call| call.id == id)
        .ok_or_else(|| not_found(id))
}

pub(super) fn view(
    frozen: &FrozenPageRefs,
    target: HistoryViewTarget,
) -> Result<HistoryView, CoreError> {
    Ok(match target {
        HistoryViewTarget::Turns {
            before_id,
            offset,
            count,
            cursor,
        } => {
            let boundary = frozen
                .transcript_position(&before_id)
                .ok_or_else(|| not_found(&before_id))?;
            let before = frozen
                .turns
                .binary_search_by_key(&boundary, |mark| mark.start)
                .map_err(|_| not_found(&before_id))?;
            let offset = offset as usize;
            if !frozen.transcript_ids_unique || offset >= before || count == 0 {
                return Err(not_found(&before_id));
            }
            let start = frozen.turns[offset].start;
            let through = offset.saturating_add(count as usize).min(before);
            let end = frozen.turns[through].start;
            let end = if let Some(id) = cursor {
                frozen
                    .transcript_position(&id)
                    .filter(|&position| start < position && position <= end)
                    .ok_or_else(|| not_found(&id))?
            } else {
                end
            };
            let mut chat = ChatHistoryPreview::default();
            let (entries, next, _) = chat_page(
                frozen,
                start,
                end,
                super::MAX_PAGE_ENTRIES,
                PAGE_BYTES,
                &mut chat,
            );
            HistoryView::Turns {
                entries,
                chat,
                next_cursor: (next > start).then(|| frozen.transcript[next].id.clone()),
            }
        }
        HistoryViewTarget::Work {
            first_id,
            last_id,
            offset,
            end_offset,
        } => {
            let start = frozen
                .transcript_position(&first_id)
                .ok_or_else(|| not_found(&first_id))?;
            let end = frozen
                .transcript_position(&last_id)
                .ok_or_else(|| not_found(&last_id))?;
            let range = frozen
                .transcript
                .get(start..=end)
                .ok_or_else(|| not_found(&last_id))?;
            let range = match end_offset {
                Some(limit) => range
                    .get(..limit as usize)
                    .ok_or_else(|| not_found(&last_id))?,
                None => range,
            };
            let mut entries = Vec::new();
            let mut chat = ChatHistoryPreview::default();
            let mut seen = HashSet::new();
            let mut remaining = PAGE_BYTES;
            let offset = offset as usize;
            let suffix = range.get(offset..).ok_or_else(|| not_found(&first_id))?;
            let mut next = offset;
            for entry in suffix.iter().take(super::MAX_PAGE_ENTRIES) {
                let projected = if entry.id == last_id {
                    let Some(prefix) = super::work::reply_prefix(entry) else {
                        next += 1;
                        break;
                    };
                    prefix
                } else {
                    (**entry).clone()
                };
                let Some(size) = push_entry(
                    frozen,
                    projected,
                    &mut seen,
                    &mut entries,
                    &mut chat,
                    None,
                    remaining,
                ) else {
                    break;
                };
                next += 1;
                remaining = remaining.saturating_sub(size);
            }
            HistoryView::Work {
                entries,
                chat,
                next_offset: (next < range.len())
                    .then(|| u32::try_from(next).expect("工作段偏移可编码为游标")),
            }
        }
        HistoryViewTarget::Entry { id } => {
            let mut row = entry(frozen, &id)?.clone();
            super::fusion::bind_result(&mut row);
            HistoryView::Entry { entry: row }
        }
        HistoryViewTarget::EntryDiff { id } => HistoryView::Diff {
            diff: entry(frozen, &id)?
                .tool
                .as_ref()
                .and_then(|tool| tool.diff.clone()),
        },
        HistoryViewTarget::Child {
            parent_tool_call_id,
            id,
        } => HistoryView::Child {
            call: child(frozen, &parent_tool_call_id, &id)?.clone(),
        },
        HistoryViewTarget::ChildDiff {
            parent_tool_call_id,
            id,
        } => HistoryView::Diff {
            diff: child(frozen, &parent_tool_call_id, &id)?.diff.clone(),
        },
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
