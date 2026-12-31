//! 把压缩前的历史分段归档，供模型之后回读。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use moc_protocol::TranscriptEntry;
use tempfile::NamedTempFile;

use crate::error::CoreError;
use crate::session::state::SessionState;
use crate::session::store::SessionPaths;

use super::images::strip_images;
use super::replay::visible_history_start;

const MAX_SEGMENT_BYTES: usize = 5 * 1024 * 1024;
pub(super) const INDEX_URI: &str = "history://compaction/INDEX.md";
const TABLE: &str = "## Message locations\n\n\
Search for an entry ID or the call ID of a pruned tool result. Read the listed segments in order from the indicated line. \
Join consecutive parts without a separator. Images are omitted.\n\n\
| Entry ID | Segment | Timestamp (ms) | Line | End byte |\n";
const ROW_MARKER: &str = "|---|---|---:|---:|---:|\n";

pub async fn write(
    paths: &SessionPaths,
    state: &SessionState,
) -> Result<Option<String>, CoreError> {
    let directory = paths.compaction();
    let start = visible_history_start(state);
    let transcript = Arc::clone(&state.transcript);
    let wrapped = Arc::clone(&state.wrapped_context_messages);
    let suspended = if state.has_fusion {
        (start..transcript.len())
            .filter(|&index| state.suspended_wait_at(index))
            .collect()
    } else {
        HashSet::new()
    };
    let indexed = moc_shared::task::spawn_blocking(move || {
        write_indexed(
            &directory,
            &transcript[start..],
            start,
            &wrapped,
            &suspended,
            MAX_SEGMENT_BYTES,
        )
    })
    .await
    .map_err(|error| CoreError::Session(error.to_string()))??;
    Ok(indexed.then(|| INDEX_URI.to_owned()))
}

/// 旧版索引只列首尾 ID，且可能中途截断，不能据此跳过任何消息。
/// 新版逐条记录位置；所有分片都存在且长度足够时，才复用已归档的原文。
fn indexed_entries<'a>(
    index: &'a str,
    sizes: &HashMap<String, u64>,
) -> io::Result<HashSet<(&'a str, u64)>> {
    let mut archived = HashSet::new();
    let Some((_, rows)) = index.split_once(ROW_MARKER) else {
        return Ok(archived);
    };
    for row in rows.lines() {
        let mut fields = row.split('|').map(str::trim);
        let [
            Some(""),
            Some(id),
            Some(file),
            Some(timestamp),
            Some(_),
            Some(end),
            Some(""),
        ] = std::array::from_fn(|_| fields.next())
        else {
            return Err(io::Error::other("压缩归档索引格式不完整"));
        };
        let end = end.parse::<u64>().map_err(io::Error::other)?;
        if sizes.get(file).is_none_or(|&size| size < end) {
            return Err(io::Error::other(format!(
                "压缩归档分段缺失或不完整：{file}"
            )));
        }
        archived.insert((
            // 旧索引只有条目 ID；回执的调用 ID 仅用于查找，不参与去重。
            id.split_once(" for ")
                .map_or(id, |(entry, _)| entry)
                .trim_matches('`'),
            timestamp.parse().map_err(io::Error::other)?,
        ));
    }
    Ok(archived)
}

fn message_block(entry: &TranscriptEntry, mut message: moc_llm::Message) -> io::Result<String> {
    strip_images(&mut message);
    let mut block = Vec::new();
    writeln!(block, "## {} ({})\n\n```json", entry.id, entry.at_ms)?;
    serde_json::to_writer_pretty(&mut block, &message)?;
    block.extend_from_slice(b"\n```\n");
    if let Some(tool) = &entry.tool {
        block.extend_from_slice(b"Tool execution: `");
        serde_json::to_writer(&mut block, tool)?;
        block.extend_from_slice(b"`\n");
    }
    block.push(b'\n');
    String::from_utf8(block).map_err(io::Error::other)
}

fn write_indexed(
    directory: &Path,
    entries: &[Arc<TranscriptEntry>],
    start: usize,
    wrapped: &HashMap<usize, moc_llm::Message>,
    suspended: &HashSet<usize>,
    limit: usize,
) -> io::Result<bool> {
    let index_path = directory.join("INDEX.md");
    if !entries.iter().any(|entry| entry.in_context()) {
        return index_path.try_exists();
    }
    fs::create_dir_all(directory)?;
    let index = match fs::read_to_string(&index_path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut sizes = HashMap::new();
    let mut next = 0;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let disk_name = entry.file_name().to_string_lossy().into_owned();
        let name = crate::session::packed::logical(directory, &disk_name).to_owned();
        if let Some(number) = name
            .strip_prefix("segment-")
            .and_then(|s| s.strip_suffix(".md"))
            .and_then(|s| s.parse::<usize>().ok())
        {
            next = next.max(number.saturating_add(1));
            let meta = entry.metadata()?;
            if meta.is_file() {
                sizes.insert(name, crate::session::packed::size(&entry.path(), &meta)?);
            }
        }
    }
    let archived = indexed_entries(&index, &sizes)?;
    // 先写入所有分段，最后原子发布索引。失败时清理本批新段，调用方不会提交裁剪。
    let mut created = Vec::new();
    let result = (|| {
        let mut rows = Vec::new();
        let mut segment = Vec::new();
        let mut line = 1;
        let mut flush = |data: &mut Vec<u8>, number: usize| -> io::Result<()> {
            let path = directory.join(format!("segment-{number:04}.md"));
            created.push(crate::session::packed::create(&path, data)?);
            data.clear();
            Ok(())
        };
        let mut number = next;
        for (offset, entry) in entries.iter().enumerate() {
            if archived.contains(&(entry.id.as_str(), entry.at_ms)) {
                continue;
            }
            let Some(message) = crate::session::state::sanitize_context_message(
                entry,
                wrapped.get(&(start + offset)),
                suspended.contains(&(start + offset)),
            ) else {
                continue;
            };
            let mut key = format!("`{}`", entry.id);
            for call in message.content.tool_result_ids() {
                // 调用 ID 来自上游，不能让分隔符和换行破坏下一次读取索引。
                key.push_str(" for `");
                key.push_str(&call.replace(['|', '`', '\n', '\r'], "_"));
                key.push('`');
            }
            let block = message_block(entry, message)?;
            let mut rest = block.as_str();
            while !rest.is_empty() {
                if !segment.is_empty() && segment.len() + rest.len() > limit {
                    flush(&mut segment, number)?;
                    number = number
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("压缩归档分段编号已用尽"))?;
                    line = 1;
                }
                // 普通消息不拆；单条超限时只在 UTF-8 字符边界切分，拼回后仍是原始 JSON。
                let mut cut = rest.len().min(limit);
                while !rest.is_char_boundary(cut) {
                    cut -= 1;
                }
                debug_assert!(limit >= 4 && cut > 0);
                let part = &rest[..cut];
                segment.extend_from_slice(part.as_bytes());
                writeln!(
                    rows,
                    "| {key} | segment-{number:04}.md | {} | {line} | {} |",
                    entry.at_ms,
                    segment.len()
                )?;
                line += memchr::memchr_iter(b'\n', part.as_bytes()).count();
                rest = &rest[cut..];
            }
        }
        if segment.is_empty() {
            return Ok(!index.is_empty());
        }
        flush(&mut segment, number)?;
        let mut tmp = NamedTempFile::new_in(directory)?;
        if index.is_empty() {
            tmp.write_all(b"# Compaction history\n\n")?;
        } else {
            tmp.write_all(index.as_bytes())?;
        }
        if !index.contains(ROW_MARKER) {
            write!(tmp, "\n{TABLE}{ROW_MARKER}")?;
        }
        tmp.write_all(&rows)?;
        tmp.persist(index_path).map_err(|e| e.error)?;
        Ok(true)
    })();
    if result.is_err() {
        for path in created {
            let _ = fs::remove_file(path);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_llm::Message;
    use moc_protocol::methods::{SessionEngine, SessionPermission};
    use tempfile::tempdir;

    use crate::session::entries::SessionOrigin;

    #[tokio::test]
    async fn writes_index_and_segment_for_visible_history() {
        let root = tempdir().unwrap();
        let paths = SessionPaths::new(
            root.path().join("transcript.jsonl"),
            root.path().join("sidecar"),
        );
        let header = crate::session::entries::Entry::header(
            "ses_archive123".into(),
            "/tmp".into(),
            "p/m".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "default".into(),
            1,
        );
        let message = crate::session::entries::Entry::from_payload(
            crate::session::entries::EntryPayload::Message {
                message: Message::user_text("preserve this exact detail"),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            header.id().into(),
            2,
        );
        let state = SessionState::from_entries(vec![header, message]).unwrap();
        let uri = write(&paths, &state).await.unwrap();
        assert_eq!(uri.as_deref(), Some("history://compaction/INDEX.md"));
        let index = tokio::fs::read_to_string(paths.compaction().join("INDEX.md"))
            .await
            .unwrap();
        assert!(index.contains("segment-0000.md"));
        let segment = tokio::fs::read_to_string(paths.compaction().join("segment-0000.md"))
            .await
            .unwrap();
        assert!(segment.contains("preserve this exact detail"));
    }

    #[test]
    fn rotates_on_message_boundaries_and_indexes_every_oversize_part_before_pruning() {
        use crate::session::entries::{Entry, EntryPayload};

        let root = tempdir().unwrap();
        let header = Entry::header(
            "ses_multisegment".into(),
            "/tmp".into(),
            "p/m".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "test".into(),
            1,
        );
        let mut state = SessionState::from_entries(vec![header]).unwrap();
        let long = "唯一的原文🦀".repeat(120);
        for text in ["前缀", long.as_str(), "跨段后的原文"] {
            state.apply_entry(Entry::from_payload(
                EntryPayload::Message {
                    message: Message::tool_result("call", text, false),
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
                state.last_entry_id.clone(),
                2,
            ));
        }
        let dir = root.path();
        let index = dir.join("INDEX.md");
        std::fs::write(&index, "# Compaction history\n\n旧索引\n").unwrap();
        write_indexed(
            dir,
            &state.transcript[..2],
            0,
            &HashMap::new(),
            &HashSet::new(),
            512,
        )
        .unwrap();
        write_indexed(
            dir,
            &state.transcript,
            0,
            &HashMap::new(),
            &HashSet::new(),
            512,
        )
        .unwrap();
        let locations = std::fs::read_to_string(&index).unwrap();
        assert!(locations.contains("旧索引"));
        let mut combined = String::new();
        for entry in state.transcript.iter() {
            let mut found = false;
            for row in locations.lines().filter(|row| row.contains(&entry.id)) {
                let name = row.split('|').nth(2).unwrap().trim();
                let content = std::fs::read_to_string(dir.join(name)).unwrap();
                assert!(content.len() <= 512);
                combined.push_str(&content);
                found = true;
            }
            assert!(found, "每个消息 ID 都必须能定位到分段");
        }
        for text in ["前缀", long.as_str(), "跨段后的原文"] {
            assert_eq!(combined.matches(text).count(), 1);
        }
        // 已归档分段被截断时，不能把旧索引当作原文已完整写入的证明。
        std::fs::write(dir.join("segment-0000.md"), "").unwrap();
        assert!(
            write_indexed(
                dir,
                &state.transcript,
                0,
                &HashMap::new(),
                &HashSet::new(),
                512
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(index).unwrap(), locations);
    }
}
