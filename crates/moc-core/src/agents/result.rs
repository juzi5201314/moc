use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use moc_llm::{ContentPart, Message};
use moc_protocol::methods::diff::DiffLineKind;

use super::{RESULT_PREVIEW_CHARS, preview_text};
use crate::session::SessionRecord;
use crate::session::entries::Entry;
use crate::session::stored::StoredEntry;

const CHANGES_HEADER: &str = "Recorded file changes:";

/// 文件摘要有独立预算；完整清单随报告保留，模型通知只截在文件之间。
const CHANGES_PREVIEW_BYTES: usize = 4096;

#[derive(Default)]
struct LineCounts {
    added: usize,
    removed: usize,
    partial: bool,
}

/// 按提交次序逆扫，原生工具与 PTC 子调用共用同一个交接边界。运行中注入和
/// 原地重试都属于本次交接；唤醒持久 Sidekick 才开启下一次，不能累计旧 diff。
pub(super) async fn recorded_changes(record: &SessionRecord) -> String {
    let (entries, sidekick) = {
        let state = record.state.lock().await;
        (
            Arc::clone(&state.entries),
            super::roles::is_sidekick(state.session.agent_preset.as_deref()),
        )
    };
    let diffs = entries
        .iter()
        .rev()
        .take_while(|item| {
            !sidekick
                || match item {
                    StoredEntry::Message { entry, .. } => {
                        !entry.agent.as_ref().is_some_and(|meta| {
                            meta.delivery == moc_protocol::methods::AgentMessageOutcome::Woken
                        })
                    }
                    StoredEntry::Other(entry) => !matches!(
                        entry.as_ref(),
                        Entry::AgentYield { .. } | Entry::ResetBoundary { .. }
                    ),
                }
        })
        .filter_map(|item| match item {
            StoredEntry::Message { entry, .. } => entry.tool.as_ref()?.diff.as_ref(),
            StoredEntry::Other(entry) => match entry.as_ref() {
                Entry::ChildTool { call, .. } => call.diff.as_ref(),
                _ => None,
            },
        });
    let mut files = BTreeMap::<&str, LineCounts>::new();
    for diff in diffs {
        for file in &diff.files {
            let counts = files.entry(&file.path).or_default();
            counts.partial |= diff.truncated;
            for line in file.hunks.iter().flat_map(|hunk| &hunk.lines) {
                match line.kind {
                    DiffLineKind::Insert => counts.added += 1,
                    DiffLineKind::Delete => counts.removed += 1,
                    DiffLineKind::Equal => {}
                }
            }
        }
    }
    if files.is_empty() {
        return String::new();
    }
    let mut changes = String::from(CHANGES_HEADER);
    for (path, counts) in files {
        changes.push('\n');
        for ch in path.chars() {
            // 保持路径单行，并避免文件名闭合模型提醒的标签。
            match ch {
                '<' | '>' | '\u{2028}' | '\u{2029}' => changes.extend(ch.escape_unicode()),
                ch if ch.is_control() => changes.extend(ch.escape_debug()),
                ch => changes.push(ch),
            }
        }
        let LineCounts {
            added,
            removed,
            partial,
        } = counts;
        write!(changes, " +{added},-{removed}").expect("写入 String 不会失败");
        if partial {
            changes.push_str(" (partial diff)");
        }
    }
    changes
}

pub(super) fn change_summary(lines: &[String]) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        format!("{CHANGES_HEADER}\n{}", lines.join("\n"))
    }
}
/// 持久化时正文和清单分开存；恢复时还原为实时交付的同一份报告。
pub(super) fn restored_report(yielded: &crate::session::state::PersistedYield) -> Message {
    let mut text = yielded.report.clone();
    if !yielded.changes.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&change_summary(&yielded.changes));
    }
    Message::assistant_text(text)
}

/// 在保留消息其余内容块的前提下追加清单，同时从原报告独立生成模型通知预览。
pub(super) fn prepare_result(
    message: &mut Option<Message>,
    changes: &str,
    awaited: bool,
) -> (Option<String>, Option<String>) {
    let mut text = message.as_ref().map_or_else(String::new, Message::text);
    let notice = (!awaited).then(|| notice_suffix(&text, changes));
    if !changes.is_empty() {
        let suffix = if text.is_empty() {
            changes.to_owned()
        } else {
            format!("\n\n{changes}")
        };
        text.push_str(&suffix);
        message
            .get_or_insert_with(Message::default)
            .content
            .push(ContentPart::Text(suffix));
    }
    if let Some((end, _)) = text.char_indices().nth(2_000) {
        text.truncate(end);
    }
    (message.is_some().then_some(text), notice)
}

fn notice_suffix(report: &str, changes: &str) -> String {
    let mut notice = String::new();
    if !report.trim().is_empty() {
        let (preview, truncated) = preview_text(report, RESULT_PREVIEW_CHARS);
        write!(notice, ". Result preview:\n{preview}").expect("写入 String 不会失败");
        if truncated {
            notice.push_str("\n(truncated; wait_agent returns the full result)");
        }
    }
    if changes.is_empty() {
        return notice;
    }
    notice.push_str("\n\n");
    if changes.len() <= CHANGES_PREVIEW_BYTES {
        notice.push_str(changes);
    } else {
        let end = changes.as_bytes()[..CHANGES_PREVIEW_BYTES]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .expect("文件摘要标题之后必有换行");
        notice.push_str(&changes[..end]);
        let omitted = changes[end..].bytes().filter(|&byte| byte == b'\n').count();
        write!(
            notice,
            "\n({omitted} more files; see wait_agent for the full list)"
        )
        .expect("写入 String 不会失败");
    }
    notice
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_shortens_only_the_preview_and_keeps_whole_paths() {
        let first = "Recorded file changes:\na.txt +1,-0";
        let changes = format!("{first}\n{} +0,-1\nz.txt +1,-1", "长".repeat(1500));
        let mut message = None;
        let (_, notice) = prepare_result(&mut message, &changes, false);
        assert_eq!(message.unwrap().text(), changes);
        assert_eq!(
            notice.unwrap(),
            format!("\n\n{first}\n(2 more files; see wait_agent for the full list)")
        );
    }
}
