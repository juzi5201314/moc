//! 模型流到临时工具预览的投影；执行参数始终由 LLM 累加器提供。
mod json;
mod script;

pub(crate) fn script_calls(code: &str, matches: impl Fn(&str) -> bool) -> bool {
    script::ScriptPreview::calls_matching(code, matches)
}

use crate::service::operation::OperationContext;
use json::JsonPreview;
use moc_llm::StreamEvent;
use moc_protocol::{SessionUpdate, ToolPreviewContent, ToolPreviewResolution};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::time::Instant;

/// 预览推送自适应最小间隔：按单帧载荷体积阶梯退避，防止 32 KiB 长文件/脚本预览以 20Hz 全量重发引发带宽平方级放大。
const PACE_SMALL: Duration = Duration::from_millis(100);
const PACE_MEDIUM: Duration = Duration::from_millis(180);
const PACE_LARGE: Duration = Duration::from_millis(300);
const PACE_HUGE: Duration = Duration::from_millis(500);

fn preview_payload_bytes(content: &ToolPreviewContent) -> usize {
    let mut bytes = content.target.len() + content.summary.len() + content.body.len();
    if let Some(diff) = &content.diff {
        for file in &diff.files {
            bytes += file.path.len();
            for hunk in &file.hunks {
                for line in &hunk.lines {
                    bytes += 24 + line.text.len();
                }
            }
        }
    }
    for call in &content.calls {
        bytes += 32 + call.name.len() + call.target.len() + call.arguments.len();
    }
    for entry in &content.entries {
        bytes += 16 + entry.label.len() + entry.text.len();
    }
    bytes
}

fn pace_for_payload(bytes: usize) -> Duration {
    if bytes <= 1024 {
        PACE_SMALL
    } else if bytes <= 4 * 1024 {
        PACE_MEDIUM
    } else if bytes <= 16 * 1024 {
        PACE_LARGE
    } else {
        PACE_HUGE
    }
}

struct Pending {
    preview_id: String,
    id: Option<String>,
    name: Option<String>,
    json: JsonPreview,
    dirty: bool,
    last: Option<(Option<String>, Option<String>, ToolPreviewContent)>,
    next_emit_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Previews {
    // 上游 index 稀疏，按 index 确定批量刷新顺序；元素数受 LLM 流预算约束。
    blocks: BTreeMap<usize, Pending>,
}

impl Previews {
    /// 返回是否需要立即刷新：首个预览或切换到正文/思考时必须保持到达顺序。
    pub(super) fn apply(&mut self, event: &StreamEvent) -> bool {
        let index = match event {
            StreamEvent::ToolCallStart { index, .. }
            | StreamEvent::ToolCallArgumentsDelta { index, .. }
            | StreamEvent::ToolCallSnapshot { index, .. } => *index,
            _ => return true,
        };
        let block = self.blocks.entry(index).or_insert_with(|| Pending {
            preview_id: format!("preview_{}", crate::ids::entry_id()),
            id: None,
            name: None,
            json: JsonPreview::default(),
            dirty: false,
            last: None,
            next_emit_at: None,
        });
        match event {
            StreamEvent::ToolCallStart { id, name, .. } => {
                block.id = Some(id.clone());
                block.name = Some(name.clone());
            }
            StreamEvent::ToolCallArgumentsDelta { json, .. } => block.json.feed(json),
            StreamEvent::ToolCallSnapshot {
                id,
                name,
                arguments,
                ..
            } => {
                if let Some(id) = id {
                    block.id = Some(id.clone());
                }
                if let Some(name) = name {
                    block.name = Some(name.clone());
                }
                if let Some(arguments) = arguments {
                    block.json = JsonPreview::default();
                    block.json.feed(arguments);
                }
            }
            _ => unreachable!(),
        }
        block.dirty = true;
        block.last.is_none()
    }

    pub(super) fn has_dirty(&self) -> bool {
        self.blocks.values().any(|block| block.dirty)
    }

    /// 返回最早待发脏块的刷新时刻；无脏块时为 `None`，避免正文/思考流式期空闲唤醒。
    pub(super) fn deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for block in self.blocks.values().filter(|block| block.dirty) {
            let due = block.next_emit_at.unwrap_or_else(Instant::now);
            earliest = Some(earliest.map_or(due, |prev| prev.min(due)));
        }
        earliest
    }

    /// 常规按需刷新：仅刷新已到达自适应节流窗口的脏块，跳过未到期块避免无谓构建 diff/body。
    pub(super) fn flush_due(&mut self, op: &OperationContext, prompt: &str) {
        self.flush_with(
            Instant::now(),
            false,
            |update| {
                op.emit(update);
            },
            prompt,
        );
    }

    /// 强制刷新全部脏块（首包、通道切换与流结束解析前调用，确保不丢尾帧）。
    pub(super) fn flush(&mut self, op: &OperationContext, prompt: &str) {
        self.flush_with(
            Instant::now(),
            true,
            |update| {
                op.emit(update);
            },
            prompt,
        );
    }

    fn flush_with(
        &mut self,
        now: Instant,
        force: bool,
        mut emit: impl FnMut(SessionUpdate),
        prompt: &str,
    ) {
        for block in self.blocks.values_mut().filter(|block| block.dirty) {
            if !force
                && let Some(due) = block.next_emit_at
                && now < due
            {
                continue;
            }
            block.dirty = false;
            let current = (
                block.id.clone(),
                block.name.clone(),
                block
                    .json
                    .content(block.name.as_deref().unwrap_or_default()),
            );
            if block.last.as_ref() == Some(&current) {
                continue;
            }
            let pace = pace_for_payload(preview_payload_bytes(&current.2));
            block.next_emit_at = Some(now + pace);
            emit(SessionUpdate::ToolPreview {
                prompt_id: prompt.to_owned(),
                preview_id: block.preview_id.clone(),
                tool_call_id: block.id.clone(),
                name: block.name.clone(),
                preview: current.2.clone(),
            });
            block.last = Some(current);
        }
    }

    pub(super) fn block_id(&self, index: usize) -> Option<String> {
        self.blocks
            .get(&index)
            .map(|block| block.preview_id.clone())
    }

    pub(super) fn resolve(
        &mut self,
        op: &OperationContext,
        prompt: &str,
        identities: &[(usize, String)],
    ) {
        if self.blocks.is_empty() {
            return;
        }
        if !identities.is_empty() {
            self.flush(op, prompt);
        }
        let calls = identities
            .iter()
            .filter_map(|(index, id)| {
                self.blocks.get(index).map(|block| ToolPreviewResolution {
                    preview_id: block.preview_id.clone(),
                    tool_call_id: id.clone(),
                })
            })
            .collect();
        op.emit(SessionUpdate::ToolPreviewsResolved {
            prompt_id: prompt.to_owned(),
            calls,
        });
        self.blocks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_identity_and_snapshot_override() {
        let mut p = Previews::default();
        p.apply(&StreamEvent::ToolCallArgumentsDelta {
            index: 9,
            json: r#"{"command":"old"}"#.into(),
        });
        let key = p.blocks[&9].preview_id.clone();
        p.apply(&StreamEvent::ToolCallStart {
            index: 9,
            id: "late".into(),
            name: "bash".into(),
        });
        p.apply(&StreamEvent::ToolCallSnapshot {
            index: 9,
            id: Some("final".into()),
            name: None,
            arguments: Some(r#"{"command":"new"}"#.into()),
        });
        p.apply(&StreamEvent::ToolCallStart {
            index: 2,
            id: "other".into(),
            name: "write".into(),
        });
        assert_eq!(p.blocks[&9].preview_id, key);
        assert_eq!(p.blocks[&9].json.content("bash").body, "new");
        assert_eq!(p.blocks[&9].id.as_deref(), Some("final"));
        let mut retry = Previews::default();
        retry.apply(&StreamEvent::ToolCallStart {
            index: 9,
            id: "final".into(),
            name: "bash".into(),
        });
        assert_ne!(retry.blocks[&9].preview_id, key);
    }

    #[test]
    fn read_metadata_streaming_does_not_emit_per_character_frames_and_large_write_paces() {
        let mut p = Previews::default();
        let mut emitted = Vec::new();
        let t0 = Instant::now();

        // 1) read 逐字符流式参数仅在首次 ToolCallStart 与 path 闭合后各发 1 帧，不逐字狂发。
        p.apply(&StreamEvent::ToolCallStart {
            index: 0,
            id: "c1".into(),
            name: "read".into(),
        });
        p.flush_with(t0, true, |u| emitted.push(u), "p1");
        let payload = r#"{"path":"crates/moc-core/src/lib.rs","offset":1,"limit":100}"#;
        let mut now = t0;
        for ch in payload.chars() {
            p.apply(&StreamEvent::ToolCallArgumentsDelta {
                index: 0,
                json: ch.to_string(),
            });
            now += Duration::from_millis(200);
            p.flush_with(now, false, |u| emitted.push(u), "p1");
        }
        assert_eq!(emitted.len(), 2, "read 仅首包与 path 闭合后各发 1 帧");

        // 2) 长 write 预览按载荷体积自动退避至 PACE_LARGE/PACE_HUGE，跳过未到期刷新，force 立即补发。
        let mut w = Previews::default();
        let mut w_emitted = Vec::new();
        w.apply(&StreamEvent::ToolCallStart {
            index: 1,
            id: "c2".into(),
            name: "write".into(),
        });
        // 200 行 × ~100B ≈ 20 KiB（未触及 256 行与 32 KiB 上限），载荷 > 16 KiB 应触发 PACE_HUGE。
        let line = format!("const payload_line = '{}';\\n", "a".repeat(72));
        w.apply(&StreamEvent::ToolCallArgumentsDelta {
            index: 1,
            json: format!(r#"{{"path":"a.ts","content":"{}"#, line.repeat(200)),
        });
        w.flush_with(t0, true, |u| w_emitted.push(u), "p1");
        assert_eq!(w_emitted.len(), 1);

        w.apply(&StreamEvent::ToolCallArgumentsDelta {
            index: 1,
            json: "const y = 2;\\n".into(),
        });
        // 100ms 时大载荷（>16KiB body+diff）尚未到 500ms 间隔，不应提前重发。
        w.flush_with(
            t0 + Duration::from_millis(100),
            false,
            |u| w_emitted.push(u),
            "p1",
        );
        assert_eq!(w_emitted.len(), 1);
        assert!(w.has_dirty(), "跳过刷新后脏标记应保留供后续到点发送");

        // 500ms 后自动发出。
        w.flush_with(t0 + PACE_HUGE, false, |u| w_emitted.push(u), "p1");
        assert_eq!(w_emitted.len(), 2);
        assert!(!w.has_dirty());
    }
}
