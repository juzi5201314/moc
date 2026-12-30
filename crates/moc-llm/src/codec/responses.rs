//! OpenAI Responses 编解码。
//!
//! Responses 的 `input` 是一串 item（`message` / `function_call` /
//! `function_call_output` / `reasoning`），而不是角色化的消息数组；assistant
//! 历史因此按内容块拆成多个 item，`ReasoningBlock::Item` 原样往返。

use std::collections::BTreeSet;

use moc_i18n::t;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use super::echo::{self, ReasoningEchoPlan};
use super::openai;
use super::sse::SseEvent;
use super::{EncodedRequest, StreamDecoder, common_headers};
use crate::config::{CacheTtl, LlmConfig, ResponseFormatDialect, ToolChoiceDialect};
use crate::error::{ApiError, ApiErrorKind, LlmError};
use crate::types::{
    ChatRequest, ChatResponse, ContentPart, FinishReason, ImageDetail, ImageSource, Message,
    ReasoningBlock, ReasoningConfig, ReasoningSummary, ResponseFormat, Role, StreamEvent, ToolCall,
    ToolChoice, ToolDef,
};

mod persistent;
pub(crate) mod websocket;

/// 加密思维链条目的 include 值；`store:false` / ZDR 下回传必需。
const ENCRYPTED_REASONING_INCLUDE: &str = "reasoning.encrypted_content";

/// 编码请求。
#[cfg(test)]
pub(crate) fn encode(
    cfg: &LlmConfig,
    req: &ChatRequest,
    stream: bool,
) -> Result<EncodedRequest, LlmError> {
    encode_inspected(cfg, req, stream, None, crate::media::Blocks::Preview)?.into_wire("Responses")
}

pub(super) fn encode_inspected(
    cfg: &LlmConfig,
    req: &ChatRequest,
    stream: bool,
    mut sources: Option<&mut Vec<super::RequestSource>>,
    media: crate::media::Blocks<'_>,
) -> Result<EncodedRequest<Value>, LlmError> {
    let persistent = req
        .reasoning
        .as_ref()
        .is_some_and(ReasoningConfig::persistent);
    let breakpoints = cache_breakpoints(req, req.messages.len())?;
    let native = persistent && cfg.wire.persistent_protocol == crate::PersistentProtocol::Native;

    let mut body = cfg.extra_body.clone();
    if !cfg.wire.parallel_tool_calls {
        body.remove("parallel_tool_calls");
    }
    if cfg.wire.tool_choice_dialect == ToolChoiceDialect::Unsupported {
        body.remove("tool_choice");
    }
    if cfg.wire.response_format_dialect == ResponseFormatDialect::Unsupported
        && let Some(text) = body.get_mut("text").and_then(Value::as_object_mut)
    {
        text.remove("format");
    }
    body.insert("model".into(), Value::String(cfg.model.clone()));
    // WS 和降级后的 HTTP 使用同一个完整请求，只有 WS 帧会裁掉可续接的前缀。
    let codex = stream && cfg.uses_websocket();
    let system = req
        .messages
        .first()
        .filter(|msg| codex && msg.role == Role::System && !body.contains_key("instructions"));
    if let Some(message) = system {
        body.insert(
            "instructions".into(),
            Value::String(instruction_text(message)?),
        );
        if let Some(sources) = sources.as_deref_mut() {
            super::inspection::instruction_sources(sources, 0, message, "/instructions");
        }
    }
    let input = encode_input(
        cfg,
        native,
        req,
        &breakpoints,
        sources,
        media,
        system.is_some(),
    )?;
    body.insert("input".into(), Value::Array(input));
    if !req.tools.is_empty() {
        let mut tools = Vec::with_capacity(req.tools.len());
        let mut clock = Vec::new();
        for def in &req.tools {
            let mut tool = encode_tool_def(cfg, def);
            if persistent
                && !native
                && let Some(name) = persistent::clock_name(&def.name)
            {
                tool["name"] = json!(name);
                clock.push(tool);
            } else {
                tools.push(tool);
            }
        }
        if !clock.is_empty() {
            tools.push(json!({
                "type":"namespace", "name":"clock", "description":"Read UTC time or wait.", "tools":clock
            }));
        }
        body.insert("tools".into(), Value::Array(tools));
        if let Some(choice) = encode_tool_choice(cfg, req.tool_choice.as_ref()) {
            body.insert("tool_choice".into(), choice);
        }
    }
    if persistent {
        body.remove("truncation");
    }
    if native {
        let tools = body
            .entry("tools")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| LlmError::Encode(t!("llm.err.persistent_tools").into_owned()))?;
        if !tools.iter().any(|tool| tool["type"] == "clock") {
            tools.push(json!({"type": "clock"}));
        }
    }
    if let Some(max) = req.max_output_tokens {
        body.insert("max_output_tokens".into(), Value::from(max));
    }
    if let Some(temperature) = req.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = req.top_p {
        body.insert("top_p".into(), json!(top_p));
    }
    if let Some(reasoning) = &req.reasoning
        && let Some(value) = encode_reasoning(cfg, reasoning)
    {
        body.insert("reasoning".into(), value);
    }
    if cfg.wire.response_format_dialect != ResponseFormatDialect::Unsupported
        && let Some(format) = &req.response_format
    {
        let mut text = body
            .get("text")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        text.insert("format".into(), encode_format(format));
        body.insert("text".into(), Value::Object(text));
    }
    if let Some(parallel) = req.parallel_tool_calls
        && cfg.wire.parallel_tool_calls
    {
        body.insert("parallel_tool_calls".into(), Value::Bool(parallel));
    }
    if let Some(cache) = &req.options.cache
        && let Some(key) = &cache.key
    {
        body.insert("prompt_cache_key".into(), Value::String(key.clone()));
    }
    if !breakpoints.is_empty() {
        let ttl = req
            .options
            .cache
            .as_ref()
            .and_then(|cache| cache.ttl)
            .unwrap_or(CacheTtl::ThirtyMinutes);
        let mut options = body
            .get("prompt_cache_options")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        options.insert("mode".into(), json!("explicit"));
        options.insert("ttl".into(), json!(ttl.as_str()));
        body.insert("prompt_cache_options".into(), Value::Object(options));
    }
    if let Some(store) = req.options.store {
        body.insert("store".into(), Value::Bool(store));
    }
    if persistent || req.options.echo_reasoning != crate::types::ReasoningEcho::Never {
        body.insert(
            "include".into(),
            Value::Array(merge_include(body.get("include"))),
        );
    }
    if stream {
        body.insert("stream".into(), Value::Bool(true));
    }
    if codex {
        for key in [
            "type",
            "previous_response_id",
            "generate",
            "max_output_tokens",
        ] {
            body.remove(key);
        }
        body.insert("store".into(), Value::Bool(false));
        if cfg.wire.tool_choice_dialect != ToolChoiceDialect::Unsupported
            && body.contains_key("tools")
        {
            body.entry("tool_choice").or_insert_with(|| json!("auto"));
        }
    }

    Ok(EncodedRequest {
        url: cfg.endpoint_url(),
        headers: common_headers(cfg, req).into_vec(),
        body: Value::Object(body),
    })
}

/// 合并 `include` 列表：保留 `extra_body` 里已有的条目，追加加密思维链。
fn merge_include(existing: Option<&Value>) -> Vec<Value> {
    let mut out: Vec<Value> = existing
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !out.iter().any(|item| item == ENCRYPTED_REASONING_INCLUDE) {
        out.push(Value::String(ENCRYPTED_REASONING_INCLUDE.into()));
    }
    out
}

/// 显式缓存：校验 TTL 与断点下标。
fn cache_breakpoints(req: &ChatRequest, message_count: usize) -> Result<BTreeSet<usize>, LlmError> {
    let Some(cache) = &req.options.cache else {
        return Ok(BTreeSet::new());
    };
    if let Some(ttl) = cache.ttl
        && ttl != CacheTtl::ThirtyMinutes
    {
        return Err(LlmError::Encode(
            t!("llm.err.resp_cache_ttl", value = ttl.as_str()).into_owned(),
        ));
    }
    let mut breakpoints = BTreeSet::new();
    for &index in &cache.breakpoints {
        if index >= message_count {
            return Err(LlmError::Encode(
                t!(
                    "llm.err.cache_index_range",
                    index = index,
                    message_count = message_count
                )
                .into_owned(),
            ));
        }
        breakpoints.insert(index);
    }
    Ok(breakpoints)
}

fn encode_reasoning(cfg: &LlmConfig, reasoning: &ReasoningConfig) -> Option<Value> {
    let mut object = cfg
        .extra_body
        .get("reasoning")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(experimental) = object
        .get_mut("experimental")
        .and_then(Value::as_object_mut)
    {
        experimental.remove("persistent");
        if experimental.is_empty() {
            object.remove("experimental");
        }
    }
    if !reasoning.enabled {
        object.remove("summary");
        object.remove("generate_summary");
        // `none` 是 ReasoningEffort 的合法取值。
        object.insert("effort".into(), Value::String("none".into()));
        return Some(Value::Object(object));
    }
    if reasoning.persistent() && cfg.wire.persistent_protocol == crate::PersistentProtocol::Native {
        object.remove("effort");
        let mut experimental = object
            .remove("experimental")
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        experimental["persistent"] = json!({"deadline": "24h"});
        object.insert("experimental".into(), experimental);
    } else if let Some(effort) = cfg.wire_effort(Some(reasoning)) {
        object.insert("effort".into(), Value::String(effort));
    }
    if let Some(summary) = reasoning.summary {
        if let Some(value) = summary_value(summary) {
            object.insert("summary".into(), Value::String(value.into()));
        } else {
            object.remove("summary");
            object.remove("generate_summary");
        }
    }
    (!object.is_empty()).then_some(Value::Object(object))
}

/// Responses 没有「关闭摘要」的取值：`Omitted` / `None` 一律不发送 `summary`。
fn summary_value(summary: ReasoningSummary) -> Option<&'static str> {
    match summary {
        ReasoningSummary::Auto => Some("auto"),
        ReasoningSummary::Concise => Some("concise"),
        ReasoningSummary::Detailed => Some("detailed"),
        ReasoningSummary::Summarized => Some("auto"),
        ReasoningSummary::Omitted => None,
    }
}

fn encode_format(format: &ResponseFormat) -> Value {
    match format {
        ResponseFormat::Text => json!({"type": "text"}),
        ResponseFormat::JsonObject => json!({"type": "json_object"}),
        ResponseFormat::JsonSchema {
            name,
            description,
            schema,
            strict,
        } => {
            let mut object = Map::new();
            object.insert("type".into(), Value::String("json_schema".into()));
            object.insert("name".into(), Value::String(name.clone()));
            if let Some(description) = description {
                object.insert("description".into(), Value::String(description.clone()));
            }
            object.insert("schema".into(), schema.clone());
            if let Some(strict) = strict {
                object.insert("strict".into(), Value::Bool(*strict));
            }
            Value::Object(object)
        }
    }
}

fn encode_tool_def(cfg: &LlmConfig, def: &ToolDef) -> Value {
    let mut object = Map::new();
    object.insert("type".into(), Value::String("function".into()));
    object.insert("name".into(), Value::String(def.name.clone()));
    if let Some(description) = &def.description {
        object.insert("description".into(), Value::String(description.clone()));
    }
    object.insert(
        "parameters".into(),
        super::schema::encode_tool_schema(cfg, &def.parameters),
    );
    // Responses 省略 strict 会尝试把可选字段变为必填；None 保持非严格语义。
    object.insert("strict".into(), Value::Bool(def.strict.unwrap_or(false)));
    Value::Object(object)
}

fn encode_tool_choice(cfg: &LlmConfig, choice: Option<&ToolChoice>) -> Option<Value> {
    if cfg.wire.tool_choice_dialect == ToolChoiceDialect::Unsupported {
        return None;
    }
    Some(match choice? {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Tool(name) => json!({"type": "function", "name": name}),
    })
}

/// 编码 `input` 数组。
fn encode_input(
    cfg: &LlmConfig,
    persistent: bool,
    req: &ChatRequest,
    breakpoints: &BTreeSet<usize>,
    mut sources: Option<&mut Vec<super::RequestSource>>,
    mut media: crate::media::Blocks<'_>,
    separate_system: bool,
) -> Result<Vec<Value>, LlmError> {
    let mut items = Vec::with_capacity(req.messages.len());
    // 连续 `Role::Tool` 批次附带的图片延后到所有 `function_call_output` 之后合并为一条 `user` 消息补发，
    // 避免在并行工具回执之间插入 `user` 消息破坏工具配对。
    let mut pending_tool_images: Vec<(usize, Value)> = Vec::new();
    let mut video_pages = crate::media::video::VideoOutputs::new();
    let plan = if persistent {
        ReasoningEchoPlan::ItemsOnly
    } else {
        echo::plan(cfg, req)
    };
    for (index, message) in req
        .messages
        .iter()
        .enumerate()
        .skip(usize::from(separate_system))
    {
        if message.role != Role::Tool {
            flush_tool_images(&mut items, &mut pending_tool_images, sources.as_deref_mut());
        }
        let message = &*message.for_encoding();
        let first = items.len();
        let breakpoint = breakpoints.contains(&index);
        match message.role {
            Role::System | Role::Developer | Role::Custom | Role::User => {
                items.push(encode_message_item(message, breakpoint, &mut media)?);
            }
            Role::Assistant => {
                encode_assistant_items(plan, persistent, message, breakpoint, &mut items)?;
                // 只还原本批 video_view 回执；检查视图和复用调用 ID 的普通工具都不接收媒体。
                if !req.options.video_outputs.is_empty()
                    && matches!(media, crate::media::Blocks::Wire(_))
                {
                    video_pages.clear();
                    for call in message.tool_calls() {
                        if call.name == crate::media::video::NAME
                            && let Some(page) = req.options.video_outputs.get(&call.id)
                        {
                            video_pages.insert(call.id.clone(), page.clone());
                        }
                    }
                }
            }
            Role::Tool => items.push(encode_tool_result(
                &video_pages,
                message,
                breakpoint,
                index,
                &mut pending_tool_images,
            )?),
        }
        if let Some(sources) = sources.as_deref_mut() {
            super::inspection::openai_sources(
                sources,
                index,
                message,
                &items[first..],
                first,
                "input",
            );
        }
    }
    flush_tool_images(&mut items, &mut pending_tool_images, sources);
    Ok(items)
}

fn instruction_text(message: &Message) -> Result<String, LlmError> {
    for part in &message.content {
        if !matches!(part, ContentPart::Text(_)) {
            return Err(unsupported_part(message.role, part));
        }
    }
    Ok(message.instruction_text())
}

/// 系统 / 开发者 / 用户消息：都是 `input` 里的 `message` item。
fn encode_message_item(
    message: &Message,
    breakpoint: bool,
    media: &mut crate::media::Blocks<'_>,
) -> Result<Value, LlmError> {
    let (role, text_type) = match message.role {
        Role::System => ("system", "input_text"),
        Role::Developer | Role::Custom => ("developer", "input_text"),
        Role::User => ("user", "input_text"),
        other => {
            return Err(LlmError::Encode(
                t!("llm.err.resp_item_kind", role = other).into_owned(),
            ));
        }
    };
    let mut blocks = Vec::with_capacity(message.content.len());
    if matches!(message.role, Role::System | Role::Developer | Role::Custom) {
        // 指令消息拍平成单块：块边界只是本地缓存断点的坐标，不是线上结构。
        if !message.content.is_empty() {
            blocks.push(json!({"type": text_type, "text": instruction_text(message)?}));
        }
    } else {
        for part in &message.content {
            match part {
                ContentPart::Text(text) => blocks.push(json!({"type": text_type, "text": text})),
                ContentPart::Image { source, detail } => {
                    blocks.push(encode_image(source, *detail)?);
                }
                ContentPart::Media(item) => blocks.push(media.next(item)?),
                other => return Err(unsupported_part(message.role, other)),
            }
        }
    }
    if breakpoint {
        attach_breakpoint(&mut blocks, "input_text")?;
    }
    Ok(json!({"type": "message", "role": role, "content": blocks}))
}

fn encode_image(source: &ImageSource, detail: Option<ImageDetail>) -> Result<Value, LlmError> {
    let url = match source {
        ImageSource::Url(url) => url.clone(),
        ImageSource::Base64 { media_type, data } => format!("data:{media_type};base64,{data}"),
    };
    let mut block = Map::new();
    block.insert("type".into(), Value::String("input_image".into()));
    block.insert("image_url".into(), Value::String(url));
    if let Some(detail) = detail {
        block.insert("detail".into(), Value::String(detail.as_str().into()));
    }
    Ok(Value::Object(block))
}

/// assistant 历史：按内容块拆成 reasoning / message / function_call 三类 item。
///
/// `ReasoningBlock::Item` 原样输出，位置保持在它配对的 `function_call` 之前。
fn encode_assistant_items(
    plan: ReasoningEchoPlan,
    persistent: bool,
    message: &Message,
    breakpoint: bool,
    items: &mut Vec<Value>,
) -> Result<(), LlmError> {
    let mut pending_text = String::new();
    let mut phase = None;
    let mut last_text = None;
    for part in &message.content {
        match part {
            ContentPart::Text(text) => pending_text.push_str(text),
            ContentPart::ResponsePhase(value) => {
                flush_text(&mut pending_text, &mut phase, &mut last_text, items);
                phase = Some(value.as_str());
            }
            ContentPart::Reasoning(block) => {
                if !plan.keeps(block) {
                    continue;
                }
                if let ReasoningBlock::Item(item) = block {
                    if !persistent && persistent::is_timing(&item.raw) {
                        continue;
                    }
                    flush_text(&mut pending_text, &mut phase, &mut last_text, items);
                    items.push(item.raw.clone());
                }
            }
            ContentPart::ToolCall(call) => {
                flush_text(&mut pending_text, &mut phase, &mut last_text, items);
                let mut item = json!({
                    "type": "function_call", "call_id": call.id,
                    "name": call.name, "arguments": call.arguments,
                });
                if let Some(name) = persistent::clock_name(&call.name) {
                    item["namespace"] = json!("clock");
                    item["name"] = json!(name);
                }
                items.push(item);
            }
            other => return Err(unsupported_part(message.role, other)),
        }
    }
    flush_text(&mut pending_text, &mut phase, &mut last_text, items);

    if breakpoint {
        let position = last_text
            .ok_or_else(|| LlmError::Encode(t!("llm.err.resp_cache_assistant").into_owned()))?;
        let blocks = items[position]
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .expect("assistant message item 由本模块构造成内容块数组");
        attach_breakpoint(blocks, "output_text")?;
    }
    Ok(())
}

/// 把累积的文本写成一个 assistant message item。
fn flush_text(
    pending: &mut String,
    phase: &mut Option<&str>,
    last_text: &mut Option<usize>,
    items: &mut Vec<Value>,
) {
    if pending.is_empty() {
        return;
    }
    let mut item = json!({
        "type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": std::mem::take(pending)}],
    });
    if let Some(phase) = phase.take() {
        item["phase"] = json!(phase);
    }
    *last_text = Some(items.len());
    items.push(item);
}

fn encode_tool_result(
    video_outputs: &crate::media::video::VideoOutputs,
    message: &Message,
    breakpoint: bool,
    message_index: usize,
    pending_images: &mut Vec<(usize, Value)>,
) -> Result<Value, LlmError> {
    let Some(result) = message.tool_results().next() else {
        return Err(LlmError::Encode(
            t!("llm.err.tool_missing_result").into_owned(),
        ));
    };
    if breakpoint {
        return Err(LlmError::Encode(t!("llm.err.resp_cache_text").into_owned()));
    }
    let mut output_item = json!({
        "type": "function_call_output",
        "call_id": result.tool_call_id,
        "output": result.content,
    });
    if !result.is_error
        && let Some(page) = video_outputs.get(&result.tool_call_id)
    {
        output_item["output"] = page.output();
        return Ok(output_item);
    }
    if !result.images.is_empty() {
        // 普通工具的图片仍在整批结果之后合并补发。
        pending_images.reserve(result.images.len() + 1);
        pending_images.push((
            message_index,
            json!({
                "type": "input_text",
                "text": format!("[image returned by tool {}]", result.tool_call_id),
            }),
        ));
        for source in &result.images {
            pending_images.push((message_index, encode_image(source, None)?));
        }
    }
    Ok(output_item)
}

fn flush_tool_images(
    items: &mut Vec<Value>,
    pending: &mut Vec<(usize, Value)>,
    sources: Option<&mut Vec<super::RequestSource>>,
) {
    if pending.is_empty() {
        return;
    }
    let wire_index = items.len();
    let mut blocks = Vec::with_capacity(pending.len());
    if let Some(sources) = sources {
        for (block_index, (message_index, block)) in pending.drain(..).enumerate() {
            super::inspection::source(
                sources,
                message_index,
                0,
                format!("/input/{wire_index}/content/{block_index}"),
                None,
            );
            blocks.push(block);
        }
    } else {
        blocks.extend(pending.drain(..).map(|(_, block)| block));
    }
    items.push(json!({
        "type": "message",
        "role": "user",
        "content": blocks,
    }));
}

/// 给最后一个文本内容块打上显式缓存断点。
fn attach_breakpoint(blocks: &mut [Value], text_type: &str) -> Result<(), LlmError> {
    let last = blocks
        .last_mut()
        .ok_or_else(|| LlmError::Encode(t!("llm.err.cache_empty_msg").into_owned()))?;
    let object = last
        .as_object_mut()
        .expect("内容块由本模块构造成 JSON 对象");
    if object.get("type").and_then(Value::as_str) != Some(text_type) {
        return Err(LlmError::Encode(t!("llm.err.resp_cache_text").into_owned()));
    }
    object.insert(
        "prompt_cache_breakpoint".into(),
        json!({"mode": "explicit"}),
    );
    Ok(())
}

fn unsupported_part(role: Role, part: &ContentPart) -> LlmError {
    let kind = match part {
        ContentPart::Text(_) => "Text",
        ContentPart::ResponsePhase(_) => "ResponsePhase",
        ContentPart::Image { .. } => "Image",
        ContentPart::Media(_) => "Media",
        ContentPart::Reasoning(_) => "Reasoning",
        ContentPart::ToolCall(_) => "ToolCall",
        ContentPart::ToolResult(_) => "ToolResult",
    };
    LlmError::Encode(t!("llm.err.role_block_kind", role = role, kind = kind).into_owned())
}

/// 非流式响应解码。
pub(crate) fn decode_response(
    cfg: &LlmConfig,
    req: &ChatRequest,
    value: &Value,
) -> Result<ChatResponse, LlmError> {
    if value.get("status").and_then(Value::as_str) == Some("failed") {
        return Err(failed_error(value, false));
    }

    let mut confirmation = persistent::Confirmation::new(cfg, req);
    let mut content = Vec::new();
    for item in value
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        confirmation.observe(item);
        match item.get("type").and_then(Value::as_str) {
            _ if item["type"] == "reasoning" || persistent::is_timing(item) => {
                content.push(ContentPart::Reasoning(ReasoningBlock::Item(Box::new(
                    (item.clone()).into(),
                ))));
            }
            Some("message") => {
                for block in item
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some("output_text" | "refusal") =
                        block.get("type").and_then(Value::as_str)
                    {
                        if let Some(phase) = item.get("phase").and_then(Value::as_str) {
                            content.push(ContentPart::ResponsePhase(phase.to_owned()));
                        }
                        let key = if block.get("type").and_then(Value::as_str) == Some("refusal") {
                            "/refusal"
                        } else {
                            "/text"
                        };
                        content.push(ContentPart::Text(string_at(block, key)));
                    }
                }
            }
            Some("function_call") => content.push(ContentPart::ToolCall(ToolCall {
                id: item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("id").and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_owned(),
                name: persistent::call_name(item).unwrap_or_default(),
                arguments: string_at(item, "/arguments"),
            })),
            _ => {}
        }
    }

    confirmation.check(value)?;
    Ok(ChatResponse {
        id: value.get("id").and_then(Value::as_str).map(str::to_owned),
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        reasoning_effort: super::reported_effort(value),
        message: Message {
            role: Role::Assistant,
            content: content.into(),
        },
        content_indices: Vec::new(),
        finish_reason: finish_reason(value),
        finish_detail: None,
        usage: value.get("usage").map_or_default(openai::decode_usage),
        raw: None,
    })
}

/// `status` / `incomplete_details.reason` → [`FinishReason`]。
fn finish_reason(response: &Value) -> FinishReason {
    match response.get("status").and_then(Value::as_str) {
        Some("completed") => {
            let has_tool_call = response
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|item| item.get("type").and_then(Value::as_str) == Some("function_call"));
            if has_tool_call {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("incomplete") => match response
            .pointer("/incomplete_details/reason")
            .and_then(Value::as_str)
        {
            Some("max_output_tokens") => FinishReason::Length,
            Some("content_filter") => FinishReason::ContentFilter,
            Some(other) => FinishReason::Other(other.to_owned()),
            None => FinishReason::Other("incomplete".into()),
        },
        Some("cancelled") => FinishReason::Cancelled,
        Some(other) => FinishReason::Other(other.to_owned()),
        None => FinishReason::Other("unknown".into()),
    }
}

/// 事件中的 HTTP 头与真实响应头使用相同的校验和同名覆盖规则。
pub(crate) fn event_headers(event: &Value) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(map) = event["headers"].as_object() {
        for (name, value) in map {
            let value = match value {
                Value::String(s) => HeaderValue::from_str(s),
                Value::Number(_) | Value::Bool(_) => HeaderValue::from_str(&value.to_string()),
                Value::Array(items) if event["type"] == "response.metadata" => {
                    let Some(text) = items.first().and_then(Value::as_str) else {
                        continue;
                    };
                    HeaderValue::from_str(text)
                }
                _ => continue,
            };
            if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), value) {
                headers.insert(name, value);
            }
        }
    }
    headers
}

/// 兼容原生失败事件、扁平错误和中转直接返回的错误对象。
fn failed_error(response: &Value, codex: bool) -> LlmError {
    let fields = openai::parse_error_value(response);
    let code = fields.as_ref().and_then(|fields| fields.code.as_deref());
    let message = fields
        .as_ref()
        .map(|fields| fields.message.as_str())
        .filter(|message| !message.is_empty());
    let fallback = t!("llm.err.resp_failed");
    let message = message.unwrap_or(&fallback);
    let mut api_error = ApiError::new(
        None,
        ApiErrorKind::Unknown.refine(code, message),
        message,
        response.get("error").unwrap_or(response).to_string(),
    );
    api_error.code = fields.and_then(|fields| fields.code);
    if codex {
        api_error.set_responses_event_advice(response);
    }
    LlmError::Api(Box::new(api_error))
}

fn string_at(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Responses 流式状态机。
pub(crate) struct ResponsesStreamDecoder {
    /// 首个事件已发出 [`StreamEvent::Start`]。
    started: bool,
    /// 已到终态（`response.completed` / `failed` / `error` 或收尾完成）。
    terminated: bool,
    /// 文本通道最近一次的 `(output_index, content_index)`。
    text_part: Option<(usize, usize)>,
    /// 思维链通道最近一次的 `(output_index, summary_index / content_index)`。
    reasoning_part: Option<(usize, usize)>,
    codex: bool,
    confirmation: persistent::Confirmation,
}

impl ResponsesStreamDecoder {
    pub fn new(cfg: &LlmConfig, req: &ChatRequest) -> Self {
        Self {
            started: false,
            terminated: false,
            text_part: None,
            reasoning_part: None,
            codex: cfg.uses_websocket(),
            confirmation: persistent::Confirmation::new(cfg, req),
        }
    }

    fn start(&mut self, response: &Value, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        if !self.started {
            self.started = true;
            out.push(Ok(StreamEvent::Start {
                id: optional_string_at(response, "/id"),
                model: optional_string_at(response, "/model"),
                effort: super::reported_effort(response),
            }));
        }
    }

    /// 同一输出项内的子块（`summary_index` / `content_index`）是独立段落，delta
    /// 自身不带边界；同输出项内子块前进时在增量前补段落分隔，否则 `**A**` + `**B**`
    /// 会拼成 `**A****B**` 这类坏 Markdown。跨 `output_index` 对应不同输出项，各自
    /// 从空前缀起算，不能给新输出项补前导空行。
    fn part_delta(last: &mut Option<(usize, usize)>, value: &Value, sub_key: &str) -> String {
        let part = (index_of(value), index_at(value, sub_key));
        let boundary = last
            .replace(part)
            .is_some_and(|(prev_output, prev_sub)| prev_output == part.0 && prev_sub != part.1);
        let delta = delta_text(value);
        if boundary {
            format!("\n\n{delta}")
        } else {
            delta
        }
    }

    /// 完整字段覆盖增量；终态只给出部分字段的兼容网关不得清空已收内容。
    fn output_item(
        &mut self,
        index: usize,
        item: &Value,
        complete: bool,
        out: &mut Vec<Result<StreamEvent, LlmError>>,
    ) {
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => out.push(Ok(StreamEvent::ToolCallSnapshot {
                index,
                id: optional_string_at(item, "/call_id"),
                name: persistent::call_name(item),
                arguments: item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })),
            _ if (complete && (item["type"] == "reasoning" || persistent::is_timing(item)))
                || crate::ReasoningItem::deadline(item).is_some() =>
            {
                self.confirmation.observe(item);
                out.push(Ok(StreamEvent::ReasoningItem {
                    index,
                    item: Box::new(item.clone()),
                }));
            }
            Some("message") => {
                if let Some(phase) = item.get("phase").and_then(Value::as_str) {
                    out.push(Ok(StreamEvent::ResponsePhase {
                        index,
                        phase: phase.to_owned(),
                    }));
                }
                if let Some(blocks) = item.get("content").and_then(Value::as_array) {
                    let text: String = blocks
                        .iter()
                        .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                            Some("output_text") => block.get("text").and_then(Value::as_str),
                            Some("refusal") => block.get("refusal").and_then(Value::as_str),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    if !text.is_empty() {
                        out.push(Ok(StreamEvent::TextSnapshot { index, text }));
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn decode_payload(
        &mut self,
        value: &Value,
        out: &mut Vec<Result<StreamEvent, LlmError>>,
    ) {
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            // WS 带状态码的错误已由传输层处理。未知的无状态码通知不终止响应。
            "error"
                if self.codex
                    && value["error"]["code"]
                        .as_str()
                        .and_then(|code| ApiError::responses_kind(code, None))
                        .is_none() => {}
            _ if !value["error"].is_null() => {
                self.terminated = true;
                out.push(Err(failed_error(value, self.codex)));
            }
            "response.created" => {
                if let Some(response) = value.get("response") {
                    self.start(response, out);
                    if let Err(error) = self.confirmation.check_effort(response) {
                        self.terminated = true;
                        out.push(Err(error));
                    }
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                out.push(Ok(StreamEvent::TextDelta {
                    index: index_of(value),
                    text: Self::part_delta(&mut self.text_part, value, "content_index"),
                }));
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let sub_key = if kind == "response.reasoning_summary_text.delta" {
                    "summary_index"
                } else {
                    "content_index"
                };
                out.push(Ok(StreamEvent::ReasoningDelta {
                    index: index_of(value),
                    text: Self::part_delta(&mut self.reasoning_part, value, sub_key),
                }));
            }
            "response.function_call_arguments.delta" => {
                out.push(Ok(StreamEvent::ToolCallArgumentsDelta {
                    index: index_of(value),
                    json: string_at(value, "/delta"),
                }));
            }
            "response.function_call_arguments.done" => {
                out.push(Ok(StreamEvent::ToolCallSnapshot {
                    index: index_of(value),
                    id: None,
                    name: None,
                    arguments: value
                        .get("arguments")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }));
            }
            "response.output_item.added" | "response.output_item.done" => {
                if let Some(item) = value.get("item") {
                    self.output_item(
                        index_of(value),
                        item,
                        kind == "response.output_item.done",
                        out,
                    );
                }
            }
            "response.completed" | "response.incomplete" => {
                self.terminated = true;
                let response = value.get("response").unwrap_or(&Value::Null);
                self.start(response, out);
                if response["status"] == "failed" || !response["error"].is_null() {
                    out.push(Err(failed_error(response, self.codex)));
                    return;
                }
                if let Some(items) = response.get("output").and_then(Value::as_array) {
                    for (index, item) in items.iter().enumerate() {
                        self.output_item(index, item, true, out);
                    }
                }
                if let Some(usage) = response.get("usage").filter(|usage| !usage.is_null()) {
                    out.push(Ok(StreamEvent::Usage(openai::decode_usage(usage))));
                }
                if let Err(error) = self.confirmation.check(response) {
                    out.push(Err(error));
                    return;
                }
                out.push(Ok(StreamEvent::Done {
                    finish_reason: finish_reason(response),
                }));
            }
            "response.failed" | "error" => {
                self.terminated = true;
                out.push(Err(failed_error(
                    value.get("response").unwrap_or(value),
                    self.codex,
                )));
            }
            // 不承载客户端内容的进度、注解与冗余子块结束事件不产生增量。
            _ => {}
        }
    }
}

impl StreamDecoder for ResponsesStreamDecoder {
    fn decode(&mut self, event: SseEvent, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        if self.terminated {
            return;
        }
        let data = event.data.trim();
        if data.is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(data) {
            Ok(value) => self.decode_payload(&value, out),
            Err(err) if self.codex => {
                tracing::debug!(%err, bytes = data.len(), "忽略无法解析的 SSE 事件");
            }
            Err(err) => {
                self.terminated = true;
                out.push(Err(LlmError::Stream(
                    t!("llm.err.resp_stream_json", err = err).into_owned(),
                )));
            }
        }
    }

    fn finish(&mut self, out: &mut Vec<Result<StreamEvent, LlmError>>) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        out.push(Ok(StreamEvent::Done {
            finish_reason: FinishReason::Other("unknown".into()),
        }));
    }

    fn is_terminated(&self) -> bool {
        self.terminated
    }
}

/// 增量文本：`output_text` / `refusal` / reasoning 摘要共用 `delta` 字段。
fn delta_text(value: &Value) -> String {
    value
        .get("delta")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn index_of(value: &Value) -> usize {
    index_at(value, "output_index")
}

fn index_at(value: &Value, key: &str) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .unwrap_or(0)
}

/// 空串表示字段缺失。
fn optional_string_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests;
