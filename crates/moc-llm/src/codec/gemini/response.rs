use moc_i18n::t;
use serde_json::Value;

use super::super::ErrorFields;
use super::SYNTHETIC_CALL_ID_PREFIX;
use crate::config::LlmConfig;
use crate::error::{ApiErrorKind, LlmError};
use crate::types::{
    ChatRequest, ChatResponse, ContentPart, FinishReason, Message, ReasoningBlock, Role, ToolCall,
    Usage,
};

/// 非流式响应解码。
pub(crate) fn decode_response(
    _cfg: &LlmConfig,
    _req: &ChatRequest,
    value: &Value,
) -> Result<ChatResponse, LlmError> {
    let mut content = Vec::new();
    let mut call_seq = 0usize;
    let mut has_tool_call = false;

    let candidate = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    if let Some(parts) = candidate
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            let signature = non_empty_str(part.get("thoughtSignature"));
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !text.is_empty() || signature.is_some() {
                    content.push(ContentPart::Reasoning(ReasoningBlock::Text {
                        text,
                        signature,
                    }));
                }
                continue;
            }
            if let Some(fc) = part.get("functionCall").and_then(Value::as_object) {
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let id = non_empty_str(fc.get("id")).unwrap_or_else(|| {
                    let id = format!("{SYNTHETIC_CALL_ID_PREFIX}{call_seq}");
                    call_seq += 1;
                    id
                });
                let args = fc
                    .get("args")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let arguments = serde_json::to_string(&args).map_err(|err| LlmError::Decode {
                    message: t!("llm.err.tool_args_serialize", err = err).into_owned(),
                    body: None,
                })?;
                content.push(ContentPart::ToolCall(ToolCall {
                    id,
                    name,
                    arguments,
                }));
                has_tool_call = true;
                if let Some(signature) = signature {
                    content.push(ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                        signature,
                    }));
                }
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    content.push(ContentPart::Text(text.to_owned()));
                }
                if let Some(signature) = signature {
                    content.push(ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                        signature,
                    }));
                }
                continue;
            }
            if let Some(signature) = signature {
                content.push(ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                    signature,
                }));
            }
        }
    }

    let prompt_block_reason = non_empty_str(value.pointer("/promptFeedback/blockReason"));
    let prompt_block_message = non_empty_str(value.pointer("/promptFeedback/blockReasonMessage"));
    let finish_message = candidate.and_then(|c| non_empty_str(c.get("finishMessage")));
    let mut blocked_categories = Vec::new();
    collect_blocked_safety_categories(
        value.pointer("/promptFeedback/safetyRatings"),
        &mut blocked_categories,
    );
    if let Some(candidate) = candidate {
        collect_blocked_safety_categories(candidate.get("safetyRatings"), &mut blocked_categories);
    }
    let prompt_blocked = prompt_block_reason.is_some();
    let raw_finish = candidate
        .and_then(|c| c.get("finishReason"))
        .and_then(Value::as_str);
    let finish_reason = resolve_finish_reason(raw_finish, prompt_blocked, has_tool_call);
    let finish_detail = format_finish_detail(
        prompt_block_reason.as_deref(),
        prompt_block_message.as_deref(),
        finish_message.as_deref(),
        &blocked_categories,
    );

    Ok(ChatResponse {
        id: non_empty_str(value.get("responseId")),
        model: non_empty_str(value.get("modelVersion")),
        reasoning_effort: None,
        message: Message {
            role: Role::Assistant,
            content: content.into(),
        },
        content_indices: Vec::new(),
        finish_reason,
        finish_detail,
        usage: decode_usage(value.get("usageMetadata")),
        raw: None,
    })
}

/// 从 `promptFeedback`、`candidate.finishMessage` 与被拦截的 `safetyRatings` 合成上游诊断摘要。
pub(super) fn format_finish_detail(
    block_reason: Option<&str>,
    block_reason_message: Option<&str>,
    finish_message: Option<&str>,
    blocked_categories: &[String],
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(reason) = block_reason.filter(|s| !s.is_empty()) {
        match block_reason_message.filter(|s| !s.is_empty()) {
            Some(msg) => parts.push(format!("blockReason={reason}: {msg}")),
            None => parts.push(format!("blockReason={reason}")),
        }
    } else if let Some(msg) = block_reason_message.filter(|s| !s.is_empty()) {
        parts.push(msg.to_owned());
    }
    if let Some(msg) = finish_message.filter(|s| !s.is_empty()) {
        parts.push(msg.to_owned());
    }
    if !blocked_categories.is_empty() {
        parts.push(format!("blocked=[{}]", blocked_categories.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

pub(super) fn collect_blocked_safety_categories(value: Option<&Value>, out: &mut Vec<String>) {
    let Some(ratings) = value.and_then(Value::as_array) else {
        return;
    };
    for rating in ratings {
        if rating.get("blocked").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(category) = non_empty_str(rating.get("category")) else {
            continue;
        };
        if !out.contains(&category) {
            out.push(category);
        }
    }
}

/// 将 Gemini `finishReason` 与工具调用/提示词拦截状态归一化为协议无关的 [`FinishReason`]。
///
/// Gemini 产出 `functionCall` 时线上 `finishReason` 仍常为 `"STOP"`，必须结合
/// `has_tool_call` 归一化为 [`FinishReason::ToolCalls`] 才能驱动 Agent 工具循环。
pub(super) fn resolve_finish_reason(
    raw: Option<&str>,
    prompt_blocked: bool,
    has_tool_call: bool,
) -> FinishReason {
    if has_tool_call && matches!(raw, None | Some("STOP" | "FINISH_REASON_UNSPECIFIED")) {
        return FinishReason::ToolCalls;
    }
    match raw {
        Some("STOP") => FinishReason::Stop,
        Some("MAX_TOKENS") => FinishReason::Length,
        Some(
            "SAFETY"
            | "RECITATION"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION",
        ) => FinishReason::ContentFilter,
        Some(other) if !other.is_empty() => FinishReason::Other(other.to_owned()),
        _ if prompt_blocked => FinishReason::ContentFilter,
        _ => FinishReason::default(),
    }
}

/// 解码 `usageMetadata`：
/// - `promptTokenCount` 已包含 `cachedContentTokenCount`，加上可选 `toolUsePromptTokenCount` 得完整输入量；
/// - `candidatesTokenCount` 不含 `thoughtsTokenCount`，折合二者作为完整输出量以对齐其余三协议与计费口径。
pub(super) fn decode_usage(usage: Option<&Value>) -> Usage {
    let Some(usage) = usage.filter(|v| v.is_object()) else {
        return Usage::default();
    };
    let num = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = num("promptTokenCount")
        .unwrap_or(0)
        .saturating_add(num("toolUsePromptTokenCount").unwrap_or(0));
    let thoughts = num("thoughtsTokenCount");
    let output = num("candidatesTokenCount")
        .unwrap_or(0)
        .saturating_add(thoughts.unwrap_or(0));
    Usage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: num("totalTokenCount"),
        cached_input_tokens: num("cachedContentTokenCount"),
        cache_creation_input_tokens: None,
        reasoning_tokens: thoughts,
    }
}

/// 解析非 2xx Google RPC 错误体（支持对象 `{"error":{...}}` 与数组 `[{"error":{...}}]`），
/// 并结合可选 HTTP 状态码返回细化后的 [`ApiErrorKind`]。
pub(crate) fn parse_error_body_with_kind(
    body: &[u8],
    http_status: Option<u16>,
) -> Option<(ErrorFields, ApiErrorKind)> {
    let value: Value = serde_json::from_slice(body).ok()?;
    parse_error_value_with_kind_and_status(&value, http_status)
}

/// 解析已反序列化的 Google RPC 错误对象并返回细化后的 [`ApiErrorKind`]。
pub(crate) fn parse_error_value_with_kind(value: &Value) -> Option<(ErrorFields, ApiErrorKind)> {
    parse_error_value_with_kind_and_status(value, None)
}

fn parse_error_value_with_kind_and_status(
    value: &Value,
    http_status: Option<u16>,
) -> Option<(ErrorFields, ApiErrorKind)> {
    let root = value
        .as_array()
        .and_then(|arr| arr.first())
        .unwrap_or(value);
    let error = root.get("error")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let status_str = error
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let detail_reason = error
        .get("details")
        .and_then(Value::as_array)
        .and_then(|details| {
            details
                .iter()
                .find_map(|item| item.get("reason").and_then(Value::as_str))
        })
        .filter(|s| !s.is_empty());
    let numeric_code = error.get("code").and_then(Value::as_u64);
    let code = status_str
        .map(str::to_owned)
        .or_else(|| detail_reason.map(str::to_owned))
        .or_else(|| numeric_code.map(|n| n.to_string()));

    if message.is_empty() && code.is_none() {
        return None;
    }

    let kind = kind_from_google_error(
        status_str,
        detail_reason,
        numeric_code,
        http_status,
        message,
    );
    Some((
        ErrorFields {
            message: message.to_owned(),
            code,
            request_id: None,
        },
        kind,
    ))
}

fn kind_from_google_error(
    status: Option<&str>,
    reason: Option<&str>,
    numeric_code: Option<u64>,
    http_status: Option<u16>,
    message: &str,
) -> ApiErrorKind {
    let base = match status {
        Some("UNAUTHENTICATED") => ApiErrorKind::Auth,
        Some("PERMISSION_DENIED") => ApiErrorKind::Permission,
        Some("NOT_FOUND") => ApiErrorKind::NotFound,
        Some("RESOURCE_EXHAUSTED") => ApiErrorKind::RateLimit,
        Some("UNAVAILABLE") => ApiErrorKind::Overloaded,
        Some("DEADLINE_EXCEEDED") => ApiErrorKind::Timeout,
        Some("INTERNAL" | "DATA_LOSS") => ApiErrorKind::ServerError,
        Some("INVALID_ARGUMENT" | "FAILED_PRECONDITION" | "OUT_OF_RANGE" | "UNIMPLEMENTED") => {
            ApiErrorKind::InvalidRequest
        }
        Some("ABORTED" | "ALREADY_EXISTS") => ApiErrorKind::Conflict,
        _ => numeric_code
            .and_then(|n| u16::try_from(n).ok())
            .or(http_status)
            .map_or(ApiErrorKind::Unknown, ApiErrorKind::from_status),
    };
    base.refine(reason.or(status), message)
}

pub(super) fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
