use base64::{Engine, prelude::BASE64_STANDARD};
use moc_i18n::t;
use serde_json::{Map, Value, json};

use super::{DecisionConfig, DecisionDialect as Dialect, DecisionQuestion, DecisionRequest};
use crate::{ImageSource, LlmError, images::decode_image_bytes};

fn invalid() -> LlmError {
    LlmError::Encode(t!("llm.decision.input").into_owned())
}

fn too_large(limit: u64) -> LlmError {
    LlmError::RequestTooLarge(t!("llm.decision.limit", limit = limit).into_owned())
}

pub(super) fn body(cfg: &DecisionConfig, request: &DecisionRequest) -> Result<Vec<u8>, LlmError> {
    let limit = cfg.request_limit();
    if cfg.model.trim().is_empty() || request.questions.is_empty() {
        return Err(invalid());
    }
    if !cfg.supports_images && !request.images.is_empty() {
        return Err(LlmError::Encode(t!("llm.decision.text_only").into_owned()));
    }
    let mut body = Map::new();
    for (key, value) in &cfg.extra_body {
        if !reserved(key) {
            body.insert(key.clone(), value.clone());
        }
    }
    body.insert("model".into(), json!(cfg.model));
    let openai = cfg.dialect == Dialect::Openai;
    let mut questions = Map::new();
    for (id, question) in &request.questions {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(invalid());
        }
        let mut item = question_body(question, openai)?;
        if openai {
            item["name"] = json!(id);
        }
        questions.insert(id.clone(), item);
    }
    body.insert(
        "questions".into(),
        if openai {
            Value::Array(questions.into_values().collect())
        } else {
            Value::Object(questions)
        },
    );
    insert_input(cfg.dialect, request, &mut body, limit)?;
    let bytes = serde_json::to_vec(&body).map_err(|_| invalid())?;
    if bytes.len() as u64 > limit {
        return Err(too_large(limit));
    }
    Ok(bytes)
}

// 旧模型切换类型时保留其设置，但不能将生成参数、媒体或请求骨架透传给决策服务。
fn reserved(key: &str) -> bool {
    matches!(
        key,
        "model"
            | "state"
            | "input"
            | "questions"
            | "assets"
            | "images"
            | "audio"
            | "videos"
            | "messages"
            | "contents"
            | "instructions"
            | "stream"
            | "stream_options"
            | "store"
            | "tools"
            | "tool_choice"
            | "parallel_tool_calls"
            | "temperature"
            | "top_p"
            | "top_k"
            | "max_tokens"
            | "max_output_tokens"
            | "max_completion_tokens"
            | "reasoning"
            | "thinking"
            | "reasoning_effort"
            | "generationConfig"
            | "service_tier"
            | "prompt_cache_key"
            | "prompt_cache_retention"
            | "response_format"
            | "frequency_penalty"
            | "presence_penalty"
            | "stop"
            | "stop_sequences"
            | "logprobs"
            | "top_logprobs"
            | "seed"
            | "n"
            | "text"
            | "system"
            | "systemInstruction"
    )
}

fn question_body(question: &DecisionQuestion, openai: bool) -> Result<Value, LlmError> {
    let (instructions, mut item) = match question {
        DecisionQuestion::Predicate { instructions } => (
            instructions,
            json!({"type":if openai { "predicate" } else { "noul" }}),
        ),
        DecisionQuestion::Choice {
            instructions,
            choices,
        } => {
            if !(2..=255).contains(&choices.len())
                || choices
                    .iter()
                    .any(|(k, v)| k.trim().is_empty() || k != k.trim() || v.trim().is_empty())
            {
                return Err(invalid());
            }
            let item = if openai {
                let options: Vec<_> = choices
                    .iter()
                    .map(|(value, description)| json!({"value":value,"description":description}))
                    .collect();
                json!({"type":"choice", "choices":options})
            } else {
                json!({"type":"choice", "criteria": choices})
            };
            (instructions, item)
        }
        DecisionQuestion::Score {
            instructions,
            levels,
        } => {
            if !(2..=10).contains(&levels.len()) || levels.iter().any(|s| s.trim().is_empty()) {
                return Err(invalid());
            }
            let item = if openai {
                let levels: Vec<_> = levels.iter().map(|label| json!({"label": label})).collect();
                json!({"type":"score", "levels": levels})
            } else {
                json!({"type":"score", "criteria": levels})
            };
            (instructions, item)
        }
    };
    if instructions.trim().is_empty() {
        return Err(invalid());
    }
    item["instructions"] = json!(instructions);
    Ok(item)
}

fn insert_input(
    dialect: Dialect,
    req: &DecisionRequest,
    body: &mut Map<String, Value>,
    limit: u64,
) -> Result<(), LlmError> {
    if dialect == Dialect::Sensenova && req.images.len() > 4 {
        return Err(LlmError::Encode(
            t!("llm.decision.sensenova_image_count").into_owned(),
        ));
    }
    let input = &req.input;
    let text = match input {
        Value::Null if !req.images.is_empty() => None,
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Array(_) | Value::Object(_) => Some(input.to_string()),
        _ => return Err(invalid()),
    };
    if let Some(s) = &text
        && s.len() as u64 > limit
    {
        return Err(too_large(limit));
    }
    let mut total = 0;
    let mut images = vec![];
    for source in &req.images {
        let ImageSource::Base64 { media_type, data } = source else {
            return Err(image_error());
        };
        total += data.len() as u64;
        if total > limit {
            return Err(too_large(limit));
        }
        validate_image(dialect, media_type, data)?;
        images.push((media_type.as_str(), data.as_str()));
    }
    let url = |(mime, data): (&str, &str)| format!("data:{mime};base64,{data}");
    match dialect {
        Dialect::Google if images.is_empty() => body.insert("input".into(), json!(text)),
        Dialect::Google => {
            let mut parts: Vec<_> = text
                .into_iter()
                .map(|s| json!({"type":"text", "text":s}))
                .collect();
            parts.extend(
                images
                    .into_iter()
                    .map(|(mime, data)| json!({"type":"image", "mime_type":mime, "data":data})),
            );
            body.insert("input".into(), Value::Array(parts))
        }
        Dialect::Openai if images.is_empty() && input.is_string() => {
            body.insert("input".into(), input.clone())
        }
        Dialect::Openai => {
            let mut parts = vec![];
            if input.is_string() {
                parts.push(json!({"type":"input_text", "text":input}));
            } else if !input.is_null() {
                parts.push(json!({"type":"input_json", "data":input}));
            }
            parts.extend(
                images
                    .into_iter()
                    .map(|image| json!({"type":"input_image", "image_url":url(image)})),
            );
            body.insert("input".into(), json!([{"role":"user", "content":parts}]))
        }
        // 网关将 state 内的对象解释为媒体请求；用户的 JSON 始终序列化为文本。
        Dialect::Openrouter if images.is_empty() => body.insert("state".into(), json!(text)),
        Dialect::Openrouter => {
            let mut parts: Vec<_> = text.into_iter().map(Value::String).collect();
            parts.extend(
                images
                    .into_iter()
                    .map(|image| json!({"type":"image_url", "image_url":{"url":url(image)}})),
            );
            body.insert("state".into(), Value::Array(parts))
        }
        Dialect::Vllm => {
            if !images.is_empty() {
                body.insert(
                    "images".into(),
                    Value::Array(
                        images
                            .into_iter()
                            .map(|im| Value::String(url(im)))
                            .collect(),
                    ),
                );
            }
            body.insert("state".into(), json!(text))
        }
        Dialect::SystemOne | Dialect::Sensenova if images.is_empty() => {
            body.insert("state".into(), input.clone())
        }
        Dialect::SystemOne | Dialect::Sensenova => {
            let mut state = vec![];
            if !input.is_null() {
                state.push(input.clone());
            }
            // 上游按子串替换引用。一次扫描找出正文和问题中已出现的定长标识。
            let contents = format!("{}{}", input, body["questions"]);
            const PREFIX: &str = "moc_image_";
            let taken: std::collections::HashSet<_> = contents
                .match_indices(PREFIX)
                .filter_map(|(start, _)| contents.get(start..start + PREFIX.len() + 8))
                .collect();
            let ids = (0u64..)
                .map(|i| format!("{PREFIX}{i:08x}"))
                .filter(|id| !taken.contains(id.as_str()));
            let mut assets = Map::new();
            for (id, (mime, data)) in ids.zip(images) {
                let format = if mime == "image/png" { "png" } else { "jpg" };
                assets.insert(
                    id.clone(),
                    json!({"type":"image", "format":format,"data_base64":data}),
                );
                let reference = if dialect == Dialect::Sensenova {
                    format!("<asset:{id}>")
                } else {
                    id
                };
                state.push(Value::String(reference));
            }
            body.insert("assets".into(), Value::Object(assets));
            body.insert("state".into(), Value::Array(state))
        }
    };
    Ok(())
}

fn image_error() -> LlmError {
    LlmError::Encode(t!("llm.decision.image").into_owned())
}

fn validate_image(dialect: Dialect, mime: &str, data: &str) -> Result<(), LlmError> {
    const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
    if !matches!(mime, "image/png" | "image/jpeg") || data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(image_error());
    }
    let bytes = BASE64_STANDARD.decode(data).map_err(|_| image_error())?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(image_error());
    }
    let (format, _, image) = decode_image_bytes(&bytes).map_err(|_| image_error())?;
    match (format, mime) {
        (image::ImageFormat::Png, "image/png") => {
            let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(bytes))
                .map_err(|_| image_error())?;
            if decoder.is_apng().map_err(|_| image_error())? {
                return Err(image_error());
            }
        }
        (image::ImageFormat::Jpeg, "image/jpeg") => (),
        _ => return Err(image_error()),
    }
    let (w, h) = (image.width(), image.height());
    match dialect {
        Dialect::SystemOne if w.min(h) < 280 || w.max(h) > 1568 => {
            Err(LlmError::Encode(t!("llm.decision.dimensions").into_owned()))
        }
        Dialect::Sensenova
            if w.max(h) > 8192 || w * h > 33_554_432 || w.max(h) > 200 * w.min(h) =>
        {
            Err(LlmError::Encode(
                t!("llm.decision.sensenova_dimensions").into_owned(),
            ))
        }
        _ => Ok(()),
    }
}
