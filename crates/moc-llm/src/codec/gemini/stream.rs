use moc_i18n::t;
use serde_json::Value;

use super::super::StreamDecoder;
use super::super::sse::SseEvent;
use super::response::{
    collect_blocked_safety_categories, decode_usage, format_finish_detail, non_empty_str,
    parse_error_value_with_kind, resolve_finish_reason,
};
use super::{GeminiStreamDecoder, SYNTHETIC_CALL_ID_PREFIX};
use crate::config::LlmConfig;
use crate::error::{ApiError, LlmError};
use crate::types::{ChatRequest, StreamEvent};

impl GeminiStreamDecoder {
    pub fn new(_cfg: &LlmConfig, _req: &ChatRequest) -> Self {
        Self {
            started: false,
            terminated: false,
            terminal_signal: false,
            raw_finish_reason: None,
            prompt_block_reason: None,
            prompt_block_message: None,
            finish_message: None,
            blocked_categories: Vec::new(),
            has_tool_call: false,
            next_index: 0,
            active_thought_index: None,
            active_text_index: None,
            call_seq: 0,
        }
    }

    fn alloc_index(&mut self) -> usize {
        let idx = self.next_index;
        self.next_index += 1;
        idx
    }

    fn decode_payload(&mut self, value: &Value, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        let root = value
            .as_array()
            .and_then(|arr| arr.first())
            .unwrap_or(value);
        if root.get("error").is_some_and(|error| !error.is_null()) {
            self.terminated = true;
            if let Some((fields, kind)) = parse_error_value_with_kind(root) {
                let mut error = ApiError::new(None, kind, fields.message, root.to_string());
                error.code = fields.code;
                error.request_id = fields.request_id;
                out.push(Err(LlmError::Api(Box::new(error))));
            } else {
                out.push(Err(LlmError::Api(Box::new(ApiError::new(
                    None,
                    crate::error::ApiErrorKind::Unknown,
                    t!("llm.err.gemini_stream_nomsg").into_owned(),
                    root.to_string(),
                )))));
            }
            return;
        }

        if !self.started {
            self.started = true;
            out.push(Ok(StreamEvent::Start {
                id: non_empty_str(root.get("responseId")),
                model: non_empty_str(root.get("modelVersion")),
                effort: None,
            }));
        }

        if let Some(reason) = non_empty_str(root.pointer("/promptFeedback/blockReason")) {
            self.prompt_block_reason = Some(reason);
            self.terminal_signal = true;
        }
        if let Some(msg) = non_empty_str(root.pointer("/promptFeedback/blockReasonMessage")) {
            self.prompt_block_message = Some(msg);
        }
        collect_blocked_safety_categories(
            root.pointer("/promptFeedback/safetyRatings"),
            &mut self.blocked_categories,
        );

        if let Some(candidate) = root
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    self.decode_part(part, out);
                }
            }
            if let Some(reason) = non_empty_str(candidate.get("finishReason"))
                && reason != "FINISH_REASON_UNSPECIFIED"
            {
                self.raw_finish_reason = Some(reason);
                self.terminal_signal = true;
            }
            if let Some(msg) = non_empty_str(candidate.get("finishMessage")) {
                self.finish_message = Some(msg);
            }
            collect_blocked_safety_categories(
                candidate.get("safetyRatings"),
                &mut self.blocked_categories,
            );
        }

        if let Some(usage) = root.get("usageMetadata").filter(|v| v.is_object()) {
            out.push(Ok(StreamEvent::Usage(decode_usage(Some(usage)))));
        }
    }

    fn decode_part(&mut self, part: &Value, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        let signature = non_empty_str(part.get("thoughtSignature"));

        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            self.active_text_index = None;
            let text = part
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if text.is_empty() && signature.is_none() {
                return;
            }
            let index = match self.active_thought_index {
                Some(idx) => idx,
                None => {
                    let idx = self.alloc_index();
                    self.active_thought_index = Some(idx);
                    idx
                }
            };
            if !text.is_empty() {
                out.push(Ok(StreamEvent::ReasoningDelta {
                    index,
                    text: text.to_owned(),
                }));
            }
            if let Some(signature) = signature {
                out.push(Ok(StreamEvent::ReasoningSignature { index, signature }));
                // 签名收尾当前思考块，避免后续独立思考段混入同一签名。
                self.active_thought_index = None;
            }
            return;
        }

        if let Some(fc) = part.get("functionCall").and_then(Value::as_object) {
            self.active_thought_index = None;
            self.active_text_index = None;
            let index = self.alloc_index();
            let name = fc
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = non_empty_str(fc.get("id")).unwrap_or_else(|| {
                let id = format!("{SYNTHETIC_CALL_ID_PREFIX}{}", self.call_seq);
                self.call_seq += 1;
                id
            });
            let args = fc
                .get("args")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            let arguments = match serde_json::to_string(&args) {
                Ok(json) => json,
                Err(err) => {
                    self.terminated = true;
                    out.push(Err(LlmError::Decode {
                        message: t!("llm.err.tool_args_serialize", err = err).into_owned(),
                        body: None,
                    }));
                    return;
                }
            };
            self.has_tool_call = true;
            out.push(Ok(StreamEvent::ToolCallStart {
                index,
                id: id.clone(),
                name: name.clone(),
            }));
            out.push(Ok(StreamEvent::ToolCallSnapshot {
                index,
                id: Some(id),
                name: Some(name),
                arguments: Some(arguments),
            }));
            if let Some(signature) = signature {
                let sig_index = self.alloc_index();
                out.push(Ok(StreamEvent::ThoughtSignature {
                    index: sig_index,
                    signature,
                }));
            }
            return;
        }

        if let Some(text) = part.get("text").and_then(Value::as_str) {
            self.active_thought_index = None;
            if !text.is_empty() {
                let index = match self.active_text_index {
                    Some(idx) => idx,
                    None => {
                        let idx = self.alloc_index();
                        self.active_text_index = Some(idx);
                        idx
                    }
                };
                out.push(Ok(StreamEvent::TextDelta {
                    index,
                    text: text.to_owned(),
                }));
            }
            if let Some(signature) = signature {
                let sig_index = self.alloc_index();
                out.push(Ok(StreamEvent::ThoughtSignature {
                    index: sig_index,
                    signature,
                }));
                // 收到签名后关闭当前正文块，防止后续新段落文本合并到已签名块之后导致签名错位。
                self.active_text_index = None;
            }
            return;
        }

        if let Some(signature) = signature {
            self.active_thought_index = None;
            self.active_text_index = None;
            let sig_index = self.alloc_index();
            out.push(Ok(StreamEvent::ThoughtSignature {
                index: sig_index,
                signature,
            }));
        }
    }

    fn emit_done(&mut self, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        let finish_reason = resolve_finish_reason(
            self.raw_finish_reason.as_deref(),
            self.prompt_block_reason.is_some(),
            self.has_tool_call,
        );
        out.push(Ok(StreamEvent::Done { finish_reason }));
    }
}

impl StreamDecoder for GeminiStreamDecoder {
    fn decode(&mut self, event: SseEvent, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        if self.terminated {
            return;
        }
        let data = event.data.trim();
        if data.is_empty() {
            return;
        }
        // 兼容部分第三方代理在 Gemini SSE 末尾追加 `[DONE]`。
        if data == "[DONE]" {
            self.terminated = true;
            self.terminal_signal = true;
            self.emit_done(out);
            return;
        }
        match serde_json::from_str::<Value>(data) {
            Ok(value) => self.decode_payload(&value, out),
            Err(err) => {
                self.terminated = true;
                out.push(Err(LlmError::Stream(
                    t!("llm.err.gemini_stream_json", err = err).into_owned(),
                )));
            }
        }
    }

    fn finish(&mut self, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        self.emit_done(out);
    }

    fn is_terminated(&self) -> bool {
        self.terminated
    }

    fn has_terminal_signal(&self) -> bool {
        self.terminated || self.terminal_signal
    }

    fn finish_detail(&self) -> Option<String> {
        format_finish_detail(
            self.prompt_block_reason.as_deref(),
            self.prompt_block_message.as_deref(),
            self.finish_message.as_deref(),
            &self.blocked_categories,
        )
    }
}
