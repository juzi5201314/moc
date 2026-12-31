//! 转发正文、思考与用量；工具生成预览由相邻 preview 模块按流内身份投影。
//! 正式执行参数仍只来自 ToolStarted / ToolFinished。

use moc_llm::StreamEvent;
use moc_protocol::TextSpan;
use moc_protocol::methods::{AssistantDelta, SessionUpdate};
use std::time::Duration;
use tokio::time::Instant;

/// 后端流式文本/思考增量合批窗口：保持首包零延迟的同时，将逐 token 高频事件合并为 ≤42Hz 帧，
/// 显著降低 `SessionEventHub` 锁争用、JSON 序列化、WebSocket 帧数与前端解析压力。
pub(super) const DELTA_BATCH_INTERVAL: Duration = Duration::from_millis(24);
/// 单批合流字节上限，达到后立即下发避免大块输出积压。
const DELTA_BATCH_MAX_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeltaKind {
    Text,
    Reasoning,
}

struct PendingDelta {
    kind: DeltaKind,
    index: usize,
    buf: String,
    deadline: Instant,
}

/// 服务端流式增量合批器：
/// - 首条非空正文/思考立即透传，保持 TTFT 零额外延迟；
/// - 后续同 `(kind, index)` 增量在 `DELTA_BATCH_INTERVAL` / `DELTA_BATCH_MAX_BYTES` 内合并；
/// - 通道切换、索引变化、`Usage`、工具预览、流结束或取消前严格先 flush，保证事件序与 `seq` 连续。
#[derive(Default)]
pub(super) struct DeltaBatcher {
    pending: Option<PendingDelta>,
    emitted_any: bool,
}

impl DeltaBatcher {
    /// 返回当前待发缓冲的刷新截止时刻；无待发内容时为 `None`，避免空闲定时唤醒。
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.deadline)
    }

    /// 接入上游事件：按顺序合并文本/思考增量，或立即冲刷后转发 `Usage`。
    pub(super) fn push(
        &mut self,
        op: &crate::service::operation::OperationContext,
        prompt_id: &str,
        response_id: &str,
        event: StreamEvent,
    ) {
        self.push_with(
            Instant::now(),
            event,
            |update| {
                let _ = op.emit(update);
            },
            prompt_id,
            response_id,
        );
    }

    pub(super) fn flush(
        &mut self,
        op: &crate::service::operation::OperationContext,
        prompt_id: &str,
        response_id: &str,
    ) {
        self.flush_with(prompt_id, response_id, |update| {
            let _ = op.emit(update);
        });
    }

    /// 丢弃尚未下发的增量（用于思维链循环重定向丢弃整段流时）。
    pub(super) fn clear(&mut self) {
        self.pending = None;
    }

    fn push_with(
        &mut self,
        now: Instant,
        event: StreamEvent,
        mut emit: impl FnMut(SessionUpdate),
        prompt_id: &str,
        response_id: &str,
    ) {
        let (kind, index, text) = match event {
            StreamEvent::TextDelta { index, text } => (DeltaKind::Text, index, text),
            StreamEvent::ReasoningDelta { index, text } => (DeltaKind::Reasoning, index, text),
            StreamEvent::Usage(usage) => {
                self.flush_with(prompt_id, response_id, &mut emit);
                emit(SessionUpdate::AssistantDelta {
                    prompt_id: prompt_id.to_owned(),
                    delta: AssistantDelta::Usage { usage },
                    block_id: None,
                });
                return;
            }
            _ => return,
        };
        if text.is_empty() {
            return;
        }
        // 首包直接透传，保证首字延迟不受合批影响。
        if !self.emitted_any {
            self.emitted_any = true;
            emit(build_delta_update(
                prompt_id,
                response_id,
                kind,
                index,
                text,
            ));
            return;
        }
        if let Some(pending) = &mut self.pending {
            if pending.kind == kind && pending.index == index {
                pending.buf.push_str(&text);
                if pending.buf.len() >= DELTA_BATCH_MAX_BYTES || now >= pending.deadline {
                    self.flush_with(prompt_id, response_id, emit);
                }
                return;
            }
            // 通道或块索引变化：先按序冲刷旧块，再立刻发出新块首片保持边界响应灵敏。
            self.flush_with(prompt_id, response_id, &mut emit);
            emit(build_delta_update(
                prompt_id,
                response_id,
                kind,
                index,
                text,
            ));
            return;
        }
        if text.len() >= DELTA_BATCH_MAX_BYTES {
            emit(build_delta_update(
                prompt_id,
                response_id,
                kind,
                index,
                text,
            ));
            return;
        }
        self.pending = Some(PendingDelta {
            kind,
            index,
            buf: text,
            deadline: now + DELTA_BATCH_INTERVAL,
        });
    }

    fn flush_with(
        &mut self,
        prompt_id: &str,
        response_id: &str,
        mut emit: impl FnMut(SessionUpdate),
    ) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if pending.buf.is_empty() {
            return;
        }
        emit(build_delta_update(
            prompt_id,
            response_id,
            pending.kind,
            pending.index,
            pending.buf,
        ));
    }
}

fn build_delta_update(
    prompt_id: &str,
    response_id: &str,
    kind: DeltaKind,
    index: usize,
    text: String,
) -> SessionUpdate {
    let (delta, suffix) = match kind {
        DeltaKind::Text => (AssistantDelta::Text { delta: text }, "text"),
        DeltaKind::Reasoning => (AssistantDelta::Reasoning { delta: text }, "reasoning"),
    };
    SessionUpdate::AssistantDelta {
        prompt_id: prompt_id.to_owned(),
        delta,
        block_id: Some(format!("{response_id}:{suffix}:{index}")),
    }
}

/// 本次生成中各正文块的流式时间窗，随响应落库供前端划分工作段。
///
/// 块按首个正文事件（增量或阶段）登记，与累加器建块顺序相同；没有非空增量的块
/// 不会折叠成 Text 部分，也就不产出时间窗，所以结果与响应里的 Text 部分按序一一对应。
/// 一次响应只有寥寥几个正文块，线性查找即可。
#[derive(Default)]
pub(super) struct TextSpans(Vec<(usize, Option<TextSpan>)>);

impl TextSpans {
    pub(super) fn observe(&mut self, event: &StreamEvent, now: u64) {
        let (index, text) = match event {
            StreamEvent::TextDelta { index, text } => (*index, text.as_str()),
            StreamEvent::ResponsePhase { index, .. } => (*index, ""),
            _ => return,
        };
        let slot = match self.0.iter().position(|(seen, _)| *seen == index) {
            Some(slot) => slot,
            None => {
                self.0.push((index, None));
                self.0.len() - 1
            }
        };
        if text.is_empty() {
            return;
        }
        self.0[slot]
            .1
            .get_or_insert(TextSpan {
                start_ms: now,
                end_ms: now,
            })
            .end_ms = now;
    }

    pub(super) fn into_spans(self) -> Vec<TextSpan> {
        self.0.into_iter().filter_map(|(_, span)| span).collect()
    }
}

/// 本次生成中思考阶段的墙钟耗时，随响应落库供前后端历史回放还原。
///
/// 首个非空 `ReasoningDelta` 启动计时，正文、工具调用或响应结束时停止；
/// 若响应内有多段思考，累加各段时长。未收到非空思考增量时返回 `None`。
#[derive(Default)]
pub(super) struct ReasoningTiming {
    started_at: Option<u64>,
    elapsed_ms: u64,
    observed: bool,
}

impl ReasoningTiming {
    pub(super) fn observe(&mut self, event: &StreamEvent, now: u64) {
        match event {
            StreamEvent::ReasoningDelta { text, .. } if !text.is_empty() => {
                self.observed = true;
                if self.started_at.is_none() {
                    self.started_at = Some(now);
                }
            }
            StreamEvent::TextDelta { text, .. } if !text.is_empty() => self.close(now),
            StreamEvent::ToolCallStart { .. }
            | StreamEvent::ToolCallArgumentsDelta { .. }
            | StreamEvent::ToolCallSnapshot { .. }
            | StreamEvent::Done { .. } => self.close(now),
            _ => {}
        }
    }

    fn close(&mut self, now: u64) {
        if let Some(started) = self.started_at.take() {
            self.elapsed_ms = self.elapsed_ms.saturating_add(now.saturating_sub(started));
        }
    }

    pub(super) fn into_duration_ms(mut self, now: u64) -> Option<u64> {
        self.close(now);
        self.observed.then_some(self.elapsed_ms)
    }
}

pub(super) fn forward_event(
    op: &crate::service::operation::OperationContext,
    prompt_id: &str,
    response_id: &str,
    event: StreamEvent,
) {
    let (delta, block_id) = match event {
        StreamEvent::TextDelta { index, text } => (
            Some(AssistantDelta::Text { delta: text }),
            Some(format!("{response_id}:text:{index}")),
        ),
        StreamEvent::ReasoningDelta { index, text } => (
            Some(AssistantDelta::Reasoning { delta: text }),
            Some(format!("{response_id}:reasoning:{index}")),
        ),
        StreamEvent::Usage(usage) => (Some(AssistantDelta::Usage { usage }), None),
        StreamEvent::Start { .. }
        | StreamEvent::Done { .. }
        | StreamEvent::ToolCallStart { .. }
        | StreamEvent::ToolCallArgumentsDelta { .. }
        | StreamEvent::ToolCallSnapshot { .. }
        | StreamEvent::TextSnapshot { .. }
        | StreamEvent::ResponsePhase { .. }
        | StreamEvent::ReasoningSignature { .. }
        | StreamEvent::ThoughtSignature { .. }
        | StreamEvent::ReasoningItem { .. } => (None, None),
    };
    if let Some(delta) = delta {
        op.emit(SessionUpdate::AssistantDelta {
            prompt_id: prompt_id.to_owned(),
            delta,
            block_id,
        });
    }
}

/// 并行交接时只补发确定包含工具调用的过程块。复用上游已累积的完整响应，
/// 不额外缓存逐 token 事件，块 ID 与普通流式转发保持一致。
pub(super) fn forward_deferred(
    op: &crate::service::operation::OperationContext,
    prompt_id: &str,
    response_id: &str,
    response: &moc_llm::ChatResponse,
) {
    for (part, &index) in response
        .message
        .content
        .iter()
        .zip(&response.content_indices)
    {
        let event = match part {
            moc_llm::ContentPart::Text(text) => StreamEvent::TextDelta {
                index,
                text: text.clone(),
            },
            moc_llm::ContentPart::Reasoning(block) => {
                let Some(text) = block.display_text() else {
                    continue;
                };
                StreamEvent::ReasoningDelta { index, text }
            }
            _ => continue,
        };
        forward_event(op, prompt_id, response_id, event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(index: usize, text: &str) -> StreamEvent {
        StreamEvent::TextDelta {
            index,
            text: text.into(),
        }
    }

    #[test]
    fn text_spans_follow_block_registration_and_skip_empty_blocks() {
        let mut spans = TextSpans::default();
        let phase = StreamEvent::ResponsePhase {
            index: 1,
            phase: "commentary".into(),
        };
        spans.observe(&phase, 1);
        spans.observe(&text(0, "a"), 2);
        spans.observe(&text(2, ""), 3);
        spans.observe(&text(1, "b"), 4);
        spans.observe(&text(0, "c"), 5);
        spans.observe(&text(1, "d"), 6);
        let span = |start_ms, end_ms| TextSpan { start_ms, end_ms };
        assert_eq!(spans.into_spans(), [span(4, 6), span(2, 5)]);
    }

    #[test]
    fn reasoning_timing_tracks_streaming_window_and_skips_empty_responses() {
        let mut empty = ReasoningTiming::default();
        empty.observe(&text(0, "hi"), 10);
        assert_eq!(empty.into_duration_ms(20), None);

        let mut timing = ReasoningTiming::default();
        timing.observe(
            &StreamEvent::ReasoningDelta {
                index: 0,
                text: "step 1".into(),
            },
            100,
        );
        timing.observe(
            &StreamEvent::ToolCallStart {
                index: 1,
                id: "c1".into(),
                name: "bash".into(),
            },
            1_350,
        );
        assert_eq!(timing.into_duration_ms(2_000), Some(1_250));
    }

    #[test]
    fn delta_batcher_passes_first_token_immediately_and_coalesces_same_block() {
        let mut batcher = DeltaBatcher::default();
        let mut emitted = Vec::new();
        let t0 = Instant::now();

        // 首包立即直发（TTFT 零等待）
        batcher.push_with(t0, text(0, "hel"), |u| emitted.push(u), "p1", "r1");
        assert_eq!(emitted.len(), 1);
        assert!(batcher.deadline().is_none());

        // 同块连续增量在窗口内合并
        batcher.push_with(
            t0 + Duration::from_millis(5),
            text(0, "lo "),
            |u| emitted.push(u),
            "p1",
            "r1",
        );
        batcher.push_with(
            t0 + Duration::from_millis(10),
            text(0, "world"),
            |u| emitted.push(u),
            "p1",
            "r1",
        );
        assert_eq!(emitted.len(), 1);
        assert!(batcher.deadline().is_some());

        // 切通道时先按序冲刷旧块，再立发新通道首片
        batcher.push_with(
            t0 + Duration::from_millis(12),
            StreamEvent::ReasoningDelta {
                index: 1,
                text: "think".into(),
            },
            |u| emitted.push(u),
            "p1",
            "r1",
        );
        assert_eq!(emitted.len(), 3);
        match &emitted[1] {
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Text { delta },
                block_id,
                ..
            } => {
                assert_eq!(delta, "lo world");
                assert_eq!(block_id.as_deref(), Some("r1:text:0"));
            }
            other => panic!("预期合并后的文本增量，实际为 {other:?}"),
        }
        match &emitted[2] {
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Reasoning { delta },
                block_id,
                ..
            } => {
                assert_eq!(delta, "think");
                assert_eq!(block_id.as_deref(), Some("r1:reasoning:1"));
            }
            other => panic!("预期新通道思考首片，实际为 {other:?}"),
        }

        // Usage 前必须先冲刷挂起增量
        batcher.push_with(
            t0 + Duration::from_millis(15),
            StreamEvent::ReasoningDelta {
                index: 1,
                text: " more".into(),
            },
            |u| emitted.push(u),
            "p1",
            "r1",
        );
        batcher.push_with(
            t0 + Duration::from_millis(16),
            StreamEvent::Usage(moc_llm::Usage::default()),
            |u| emitted.push(u),
            "p1",
            "r1",
        );
        assert_eq!(emitted.len(), 5);
        assert!(matches!(
            emitted[3],
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Reasoning { .. },
                ..
            }
        ));
        assert!(matches!(
            emitted[4],
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Usage { .. },
                ..
            }
        ));
    }

    #[test]
    fn delta_batcher_flushes_when_max_bytes_exceeded() {
        let mut batcher = DeltaBatcher::default();
        let mut emitted = Vec::new();
        let t0 = Instant::now();
        batcher.push_with(t0, text(0, "a"), |u| emitted.push(u), "p1", "r1");
        let chunk = "x".repeat(DELTA_BATCH_MAX_BYTES / 2 + 16);
        batcher.push_with(t0, text(0, &chunk), |u| emitted.push(u), "p1", "r1");
        assert_eq!(emitted.len(), 1);
        batcher.push_with(t0, text(0, &chunk), |u| emitted.push(u), "p1", "r1");
        assert_eq!(emitted.len(), 2);
        assert!(batcher.deadline().is_none());
    }
}
