use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use moc_llm::{ContentPart, Message};
use moc_protocol::methods::diff::DiffLineKind;

use super::{RESULT_PREVIEW_CHARS, preview_text};
use crate::session::SessionRecord;

/// 文件摘要有独立预算；完整清单随报告保留，模型通知只截在文件之间。
const CHANGES_PREVIEW_BYTES: usize = 4096;

#[derive(Default)]
struct LineCounts {
    added: usize,
    removed: usize,
    partial: bool,
}

/// 只用当前子会话已提交的 diff；共享工作区中其他代理的写入不属于它。
pub(super) async fn recorded_changes(record: &SessionRecord) -> String {
    let (transcript, child_calls) = {
        let state = record.state.lock().await;
        (
            Arc::clone(&state.transcript),
            Arc::clone(&state.child_calls),
        )
    };
    let diffs = transcript
        .iter()
        .filter_map(|entry| entry.tool.as_ref()?.diff.as_ref())
        .chain(child_calls.iter().filter_map(|call| call.diff.as_ref()));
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
    let mut changes = String::from("Recorded file changes:");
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
