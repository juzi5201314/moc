use moc_i18n::t;
use serde_json::{Map, Value, json};

use super::super::echo::{self, ReasoningEchoPlan};
use super::super::{EncodedRequest, RequestSource, common_headers};
use super::{SKIP_THOUGHT_SIGNATURE_VALIDATOR, SYNTHETIC_CALL_ID_PREFIX};
use crate::config::{EndpointStyle, LlmConfig, ResponseFormatDialect, ToolChoiceDialect};
use crate::error::LlmError;
use crate::types::{
    ChatRequest, ContentPart, ImageSource, Message, ReasoningBlock, ReasoningConfig,
    ReasoningSummary, ResponseFormat, Role, ToolCall, ToolChoice, ToolDef, ToolResult,
};

/// 编码请求。
pub(crate) fn encode(
    cfg: &LlmConfig,
    req: &ChatRequest,
    stream: bool,
) -> Result<EncodedRequest, LlmError> {
    encode_inspected(cfg, req, stream, None)?.into_wire("Gemini")
}

/// 编码请求并按需收集检查来源坐标。
pub(in super::super) fn encode_inspected(
    cfg: &LlmConfig,
    req: &ChatRequest,
    stream: bool,
    mut sources: Option<&mut Vec<RequestSource>>,
) -> Result<EncodedRequest<Value>, LlmError> {
    let plan = echo::plan(cfg, req);
    let include_call_ids = !matches!(cfg.endpoint, EndpointStyle::VertexAi { .. });
    let allow_signature_bypass = req.reasoning.is_some();

    let (system_parts, contents) = encode_contents(
        req,
        plan,
        include_call_ids,
        allow_signature_bypass,
        sources.as_deref_mut(),
    )?;

    let mut body = cfg.extra_body.clone();
    // Gemini 原生不支持 OpenAI 风格的顶层扩展键，防止误透传触发 400。
    body.remove("parallel_tool_calls");

    if !system_parts.is_empty() {
        let parts: Vec<Value> = system_parts
            .into_iter()
            .map(|text| json!({"text": text}))
            .collect();
        body.insert("systemInstruction".into(), json!({"parts": parts}));
    }
    body.insert("contents".into(), Value::Array(contents));

    if !req.tools.is_empty() {
        let declarations: Vec<Value> = req
            .tools
            .iter()
            .map(|def| encode_tool_def(cfg, def))
            .collect();
        body.insert(
            "tools".into(),
            Value::Array(vec![json!({"functionDeclarations": declarations})]),
        );
    }
    apply_tool_config(cfg, req, &mut body);
    apply_generation_config(cfg, req, &mut body);

    Ok(EncodedRequest {
        url: cfg.endpoint_url_for(stream),
        headers: common_headers(cfg, req).into_vec(),
        body: Value::Object(body),
    })
}

/// 递归清理 Gemini 后端拒绝的 JSON Schema 元字段（如 `$schema`、`$id`、`propertyNames`），
/// 并在根对象缺失 `type` 时补 `"type": "object"`（`parametersJsonSchema` 要求描述 object）。
pub(crate) fn clean_json_schema(schema: &Value) -> Value {
    let mut cleaned = strip_unsupported_schema_keys(schema);
    if let Some(obj) = cleaned.as_object_mut()
        && !obj.contains_key("type")
        && !obj.contains_key("anyOf")
        && !obj.contains_key("oneOf")
        && !obj.contains_key("allOf")
        && !obj.contains_key("$ref")
    {
        obj.insert("type".into(), Value::String("object".into()));
    }
    cleaned
}

fn strip_unsupported_schema_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, val) in map {
                if matches!(key.as_str(), "$schema" | "$id" | "propertyNames") {
                    continue;
                }
                if key == "properties" || key == "$defs" || key == "definitions" {
                    // `properties` / `$defs` 的键是用户参数名，递归清洗其值而不误删同名参数。
                    if let Value::Object(children) = val {
                        let mut mapped = Map::with_capacity(children.len());
                        for (child_k, child_v) in children {
                            mapped.insert(child_k.clone(), strip_unsupported_schema_keys(child_v));
                        }
                        out.insert(key.clone(), Value::Object(mapped));
                        continue;
                    }
                }
                out.insert(key.clone(), strip_unsupported_schema_keys(val));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(strip_unsupported_schema_keys).collect())
        }
        other => other.clone(),
    }
}

fn encode_tool_def(cfg: &LlmConfig, def: &ToolDef) -> Value {
    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(def.name.clone()));
    if let Some(description) = &def.description {
        obj.insert("description".into(), Value::String(description.clone()));
    }
    let lowered = super::super::schema::encode_tool_schema(cfg, &def.parameters);
    obj.insert("parametersJsonSchema".into(), clean_json_schema(&lowered));
    Value::Object(obj)
}

fn apply_tool_config(cfg: &LlmConfig, req: &ChatRequest, body: &mut Map<String, Value>) {
    if cfg.wire.tool_choice_dialect == ToolChoiceDialect::Unsupported {
        if let Some(tc) = body.get_mut("toolConfig").and_then(Value::as_object_mut) {
            tc.remove("functionCallingConfig");
            if tc.is_empty() {
                body.remove("toolConfig");
            }
        }
        return;
    }
    if req.tools.is_empty() {
        return;
    }
    let Some(choice) = &req.tool_choice else {
        return;
    };
    let mut fcc = Map::new();
    match choice {
        ToolChoice::Auto => {
            fcc.insert("mode".into(), json!("AUTO"));
        }
        ToolChoice::None => {
            fcc.insert("mode".into(), json!("NONE"));
        }
        ToolChoice::Required => {
            fcc.insert("mode".into(), json!("ANY"));
        }
        ToolChoice::Tool(name) => {
            fcc.insert("mode".into(), json!("ANY"));
            fcc.insert("allowedFunctionNames".into(), json!([name]));
        }
    }
    let mut tool_config = body
        .get("toolConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    tool_config.insert("functionCallingConfig".into(), Value::Object(fcc));
    body.insert("toolConfig".into(), Value::Object(tool_config));
}

fn apply_generation_config(cfg: &LlmConfig, req: &ChatRequest, body: &mut Map<String, Value>) {
    let mut gen_cfg = body
        .get("generationConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if !cfg.wire.supports_stop {
        gen_cfg.remove("stopSequences");
    }
    if cfg.wire.response_format_dialect == ResponseFormatDialect::Unsupported {
        gen_cfg.remove("responseMimeType");
        gen_cfg.remove("responseSchema");
        gen_cfg.remove("responseJsonSchema");
    }

    if let Some(max) = req.max_output_tokens {
        gen_cfg.insert("maxOutputTokens".into(), Value::from(max));
    }
    if let Some(temperature) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = req.top_p {
        gen_cfg.insert("topP".into(), json!(top_p));
    }
    if let Some(top_k) = req.top_k {
        gen_cfg.insert("topK".into(), Value::from(top_k));
    }
    if !req.stop.is_empty() && cfg.wire.supports_stop {
        gen_cfg.insert(
            "stopSequences".into(),
            Value::Array(req.stop.iter().map(|s| Value::String(s.clone())).collect()),
        );
    }

    if cfg.wire.response_format_dialect != ResponseFormatDialect::Unsupported
        && let Some(format) = &req.response_format
    {
        match format {
            ResponseFormat::Text => {
                gen_cfg.remove("responseMimeType");
                gen_cfg.remove("responseSchema");
                gen_cfg.remove("responseJsonSchema");
            }
            ResponseFormat::JsonObject => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
                gen_cfg.remove("responseSchema");
                gen_cfg.remove("responseJsonSchema");
            }
            ResponseFormat::JsonSchema { schema, .. } => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
                gen_cfg.remove("responseSchema");
                gen_cfg.insert("responseJsonSchema".into(), clean_json_schema(schema));
            }
        }
    }

    if let Some(reasoning) = &req.reasoning {
        encode_thinking_config(cfg, reasoning, &mut gen_cfg);
    }

    if gen_cfg.is_empty() {
        body.remove("generationConfig");
    } else {
        body.insert("generationConfig".into(), Value::Object(gen_cfg));
    }
}

/// 写入 `generationConfig.thinkingConfig`：
/// - 若已显式配置 `thinkingBudget`（Gemini 2.5 预算模式），不注入互斥的 `thinkingLevel`，
///   关闭思考时写入 `thinkingBudget = 0`；
/// - 否则使用新版 `thinkingLevel`（Gemini 3+），关闭思考时移除整个 `thinkingConfig`
///   以避免不支持 `thinkingBudget: 0` 的模型报 400。
fn encode_thinking_config(
    cfg: &LlmConfig,
    reasoning: &ReasoningConfig,
    gen_cfg: &mut Map<String, Value>,
) {
    let mut thinking = gen_cfg
        .get("thinkingConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let budget_mode = thinking
        .get("thinkingBudget")
        .is_some_and(|value| !value.is_null());

    if !reasoning.enabled {
        if budget_mode {
            thinking.clear();
            thinking.insert("thinkingBudget".into(), json!(0));
            gen_cfg.insert("thinkingConfig".into(), Value::Object(thinking));
        } else {
            gen_cfg.remove("thinkingConfig");
        }
        return;
    }

    if budget_mode {
        thinking.remove("thinkingLevel");
    } else if let Some(level) = cfg.wire_effort(Some(reasoning)) {
        thinking.remove("thinkingBudget");
        thinking.insert("thinkingLevel".into(), Value::String(level));
    }

    if let Some(summary) = reasoning.summary {
        let include = !matches!(summary, ReasoningSummary::Omitted);
        thinking.insert("includeThoughts".into(), Value::Bool(include));
    }

    if thinking.is_empty() {
        gen_cfg.remove("thinkingConfig");
    } else {
        gen_cfg.insert("thinkingConfig".into(), Value::Object(thinking));
    }
}

/// 规整对话历史：`system`/`developer` 上提，相邻 `user`/`tool`/`custom` 合并为 `user`，
/// 相邻 `assistant` 合并为 `model`，连续 `Role::Tool` 按前一条 assistant 的调用顺序重排。
fn encode_contents(
    req: &ChatRequest,
    plan: ReasoningEchoPlan,
    include_call_ids: bool,
    allow_signature_bypass: bool,
    mut sources: Option<&mut Vec<RequestSource>>,
) -> Result<(Vec<String>, Vec<Value>), LlmError> {
    let mut system_parts: Vec<String> = Vec::new();
    let mut contents: Vec<Value> = Vec::with_capacity(req.messages.len());
    // 记录最近一条已编码 `Role::Assistant` 的 `(tool_call_id, name)` 顺序表，
    // 供紧随其后的连续 `Role::Tool` 消息按位置对齐重排并查回工具名。
    let mut last_assistant_calls: Vec<(String, String)> = Vec::new();

    let mut index = 0;
    while index < req.messages.len() {
        let message = &req.messages[index];
        let temporary;
        let message = if message.content.is_archived() {
            temporary = Message {
                role: message.role,
                content: message.content.detached_archive(),
            };
            &temporary
        } else {
            message
        };

        match message.role {
            Role::System | Role::Developer => {
                let first_block = system_parts.len();
                for (part_index, part) in message.content.iter().enumerate() {
                    match part {
                        ContentPart::Text(text) => {
                            let wire_part = first_block + part_index;
                            system_parts.push(text.clone());
                            if let Some(out) = sources.as_deref_mut() {
                                super::super::inspection::source(
                                    out,
                                    index,
                                    part_index,
                                    format!("/systemInstruction/parts/{wire_part}/text"),
                                    Some(0..text.len()),
                                );
                            }
                        }
                        other => return Err(unsupported_part(message.role, other)),
                    }
                }
                index += 1;
            }
            Role::Assistant => {
                let (parts, calls) = encode_assistant_parts(
                    plan,
                    message,
                    include_call_ids,
                    allow_signature_bypass,
                )?;
                if !parts.is_empty() {
                    let merged_into_model = open_role_len(&contents, "model") > 0;
                    let wire_index = push_content_parts(&mut contents, "model", parts);
                    if merged_into_model {
                        last_assistant_calls.extend(calls);
                    } else {
                        last_assistant_calls = calls;
                    }
                    if let Some(out) = sources.as_deref_mut() {
                        super::super::inspection::source(
                            out,
                            index,
                            0,
                            format!("/contents/{wire_index}"),
                            None,
                        );
                    }
                }
                index += 1;
            }
            Role::Tool => {
                // 收集紧跟在同一条 assistant 后的连续 `Role::Tool` 消息，按调用声明顺序重排。
                let run_start = index;
                let mut run_end = index;
                while run_end < req.messages.len() && req.messages[run_end].role == Role::Tool {
                    run_end += 1;
                }
                let mut results: Vec<(usize, ToolResult)> = Vec::with_capacity(run_end - run_start);
                for (offset, msg) in req.messages[run_start..run_end].iter().enumerate() {
                    let msg_idx = run_start + offset;
                    let result = msg.content.with_parts(|parts| {
                        let mut found = None;
                        for part in parts {
                            match part {
                                ContentPart::ToolResult(r) if found.is_none() => {
                                    found = Some(r.clone());
                                }
                                other => return Err(unsupported_part(Role::Tool, other)),
                            }
                        }
                        found.ok_or_else(|| {
                            LlmError::Encode(t!("llm.err.tool_missing_result").into_owned())
                        })
                    })?;
                    results.push((msg_idx, result));
                }

                // 按 `last_assistant_calls` 的位置排序（未找到的保持相对顺序在后；前面 validate_tool_history 已保真）。
                results.sort_by_key(|(_, result)| {
                    last_assistant_calls
                        .iter()
                        .position(|(id, _)| id == &result.tool_call_id)
                        .unwrap_or(usize::MAX)
                });

                let mut parts = Vec::with_capacity(results.len());
                let mut source_offsets: Vec<(usize, usize)> = Vec::new();
                // 所有 `functionResponse` 连续前置并按调用声明顺序排列，避免图片穿插破坏位置对齐。
                for (msg_idx, result) in &results {
                    let name = last_assistant_calls
                        .iter()
                        .find(|(id, _)| id == &result.tool_call_id)
                        .map(|(_, name)| name.as_str())
                        .unwrap_or("");
                    source_offsets.push((*msg_idx, parts.len()));
                    parts.push(encode_function_response(name, result, include_call_ids));
                }
                for (msg_idx, result) in &results {
                    for image in &result.images {
                        source_offsets.push((*msg_idx, parts.len()));
                        parts.push(encode_image_part(image));
                    }
                }
                let base_offset = open_role_len(&contents, "user");
                let wire_index = push_content_parts(&mut contents, "user", parts);
                if let Some(out) = sources.as_deref_mut() {
                    for (msg_idx, part_offset) in source_offsets {
                        super::super::inspection::source(
                            out,
                            msg_idx,
                            0,
                            format!("/contents/{wire_index}/parts/{}", base_offset + part_offset),
                            None,
                        );
                    }
                }
                last_assistant_calls.clear();
                index = run_end;
            }
            Role::User | Role::Custom => {
                if message.role == Role::Custom {
                    for part in &message.content {
                        if !matches!(part, ContentPart::Text(_)) {
                            return Err(unsupported_part(message.role, part));
                        }
                    }
                }
                let parts = encode_user_parts(message)?;
                if !parts.is_empty() {
                    last_assistant_calls.clear();
                    let base_offset = open_role_len(&contents, "user");
                    let wire_index = push_content_parts(&mut contents, "user", parts);
                    if let Some(out) = sources.as_deref_mut() {
                        for (part_index, content) in message.content.iter().enumerate() {
                            let ptr = format!(
                                "/contents/{wire_index}/parts/{}",
                                base_offset + part_index
                            );
                            match content {
                                ContentPart::Text(text) => super::super::inspection::source(
                                    out,
                                    index,
                                    part_index,
                                    format!("{ptr}/text"),
                                    Some(0..text.len()),
                                ),
                                _ => super::super::inspection::source(
                                    out, index, part_index, ptr, None,
                                ),
                            }
                        }
                    }
                }
                index += 1;
            }
        }
    }

    Ok((system_parts, contents))
}

/// 返回末尾恰好是目标角色时的现有 `parts` 长度；否则为 0。
fn open_role_len(contents: &[Value], role: &str) -> usize {
    contents
        .last()
        .filter(|entry| entry.get("role").and_then(Value::as_str) == Some(role))
        .and_then(|entry| entry.get("parts").and_then(Value::as_array))
        .map_or(0, Vec::len)
}

/// 将 `parts` 合并进末尾同角色消息，或新建一条消息；返回目标在 `contents` 中的下标。
fn push_content_parts(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) -> usize {
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(arr) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        arr.extend(parts);
        return contents.len() - 1;
    }
    contents.push(json!({"role": role, "parts": parts}));
    contents.len() - 1
}

fn encode_user_parts(message: &Message) -> Result<Vec<Value>, LlmError> {
    let mut parts = Vec::with_capacity(message.content.len());
    for part in &message.content {
        match part {
            ContentPart::Text(text) => parts.push(json!({"text": text})),
            ContentPart::Image { source, .. } => parts.push(encode_image_part(source)),
            ContentPart::Media(media) => parts.push(media.block()),
            other => return Err(unsupported_part(message.role, other)),
        }
    }
    Ok(parts)
}

fn encode_assistant_parts(
    plan: ReasoningEchoPlan,
    message: &Message,
    include_call_ids: bool,
    allow_signature_bypass: bool,
) -> Result<(Vec<Value>, Vec<(String, String)>), LlmError> {
    let mut parts: Vec<Value> = Vec::with_capacity(message.content.len());
    let mut calls: Vec<(String, String)> = Vec::new();
    let mut first_fc_index: Option<usize> = None;
    let mut any_fc_has_sig = false;

    for part in &message.content {
        match part {
            ContentPart::ResponsePhase(_) => {}
            ContentPart::Text(text) => parts.push(json!({"text": text})),
            ContentPart::Reasoning(block) => {
                if !plan.keeps(block) {
                    continue;
                }
                match block {
                    ReasoningBlock::Text { text, signature } => {
                        let mut obj = Map::new();
                        obj.insert("thought".into(), Value::Bool(true));
                        obj.insert("text".into(), Value::String(text.clone()));
                        if let Some(sig) = signature
                            && !sig.is_empty()
                        {
                            obj.insert("thoughtSignature".into(), Value::String(sig.clone()));
                        }
                        parts.push(Value::Object(obj));
                    }
                    ReasoningBlock::ThoughtSignature { signature } => {
                        if signature.is_empty() {
                            continue;
                        }
                        if let Some(last) = parts.last_mut().and_then(Value::as_object_mut)
                            && !last.contains_key("thoughtSignature")
                        {
                            if last.contains_key("functionCall") {
                                any_fc_has_sig = true;
                            }
                            last.insert(
                                "thoughtSignature".into(),
                                Value::String(signature.clone()),
                            );
                        } else {
                            // Gemini Protobuf `Part` 要求至少携带一个 data 字段，独立签名使用空文本占位。
                            parts.push(json!({"text": "", "thoughtSignature": signature}));
                        }
                    }
                    // 跨协议块已由 `plan.keeps` 过滤。
                    ReasoningBlock::Redacted { .. } | ReasoningBlock::Item(_) => {}
                }
            }
            ContentPart::ToolCall(call) => {
                calls.push((call.id.clone(), call.name.clone()));
                if first_fc_index.is_none() {
                    first_fc_index = Some(parts.len());
                }
                parts.push(encode_function_call(call, include_call_ids)?);
            }
            other => return Err(unsupported_part(message.role, other)),
        }
    }

    // 开启推理时，若历史 `functionCall` 缺失真实签名（如跨模型迁移或签名失效剥离后），
    // 为本轮首个 `functionCall` 补 Google 官方跳过校验哨兵，避免 Gemini 3+ 报 400。
    if allow_signature_bypass
        && !any_fc_has_sig
        && let Some(fc_idx) = first_fc_index
        && let Some(fc_part) = parts.get_mut(fc_idx).and_then(Value::as_object_mut)
    {
        fc_part.insert(
            "thoughtSignature".into(),
            Value::String(SKIP_THOUGHT_SIGNATURE_VALIDATOR.into()),
        );
    }

    Ok((parts, calls))
}

fn should_send_call_id(id: &str, include_call_ids: bool) -> bool {
    include_call_ids && !id.is_empty() && !id.starts_with(SYNTHETIC_CALL_ID_PREFIX)
}

fn encode_function_call(call: &ToolCall, include_call_ids: bool) -> Result<Value, LlmError> {
    let args = call.arguments_json()?;
    if !args.is_object() {
        return Err(LlmError::Encode(
            t!(
                "llm.err.tool_args_object",
                name = call.name.as_str(),
                value = call.arguments
            )
            .into_owned(),
        ));
    }
    let mut fc = Map::new();
    if should_send_call_id(&call.id, include_call_ids) {
        fc.insert("id".into(), Value::String(call.id.clone()));
    }
    fc.insert("name".into(), Value::String(call.name.clone()));
    fc.insert("args".into(), args);
    Ok(json!({"functionCall": Value::Object(fc)}))
}

fn encode_function_response(name: &str, result: &ToolResult, include_call_ids: bool) -> Value {
    let response = if result.is_error {
        json!({"error": result.content})
    } else {
        json!({"output": result.content})
    };
    let mut fr = Map::new();
    if should_send_call_id(&result.tool_call_id, include_call_ids) {
        fr.insert("id".into(), Value::String(result.tool_call_id.clone()));
    }
    fr.insert("name".into(), Value::String(name.to_owned()));
    fr.insert("response".into(), response);
    json!({"functionResponse": Value::Object(fr)})
}

fn encode_image_part(source: &ImageSource) -> Value {
    match source {
        ImageSource::Base64 { media_type, data } => json!({
            "inlineData": {
                "mimeType": media_type,
                "data": data,
            }
        }),
        ImageSource::Url(url) => {
            if let Some(rest) = url.strip_prefix("data:")
                && let Some((media_type, data)) = rest.split_once(";base64,")
            {
                return json!({
                    "inlineData": {
                        "mimeType": media_type,
                        "data": data,
                    }
                });
            }
            let mut file_data = Map::new();
            if let Some(mime) = infer_mime_from_url(url) {
                file_data.insert("mimeType".into(), Value::String(mime.into()));
            }
            file_data.insert("fileUri".into(), Value::String(url.clone()));
            json!({"fileData": Value::Object(file_data)})
        }
    }
}

fn infer_mime_from_url(url: &str) -> Option<&'static str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        _ => None,
    }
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
