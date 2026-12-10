//! OpenAI Images API 兼容客户端（`/v1/images/generations` 与 `/v1/images/edits`）。
//!
//! 本模块不内置任何模型名白名单：请求字段遵循「未指定即不发送」，
//! 以兼容 OpenAI GPT Image 系列与任意第三方兼容网关；上游返回非 2xx 时
//! 原样保留 HTTP 状态码与响应体文本。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::multipart::{Form, Part};
use reqwest::redirect::Policy;
use reqwest::{Client as ReqwestClient, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::client::Client;
use crate::config::{Auth, LlmConfig, Protocol};
use crate::traffic::{record_rx, record_tx};

/// 响应体读取上限（允许单次返回多张高分辨率 base64 图片）。
const MAX_RESPONSE_BYTES: usize = 256 * 1024 * 1024;
/// 从响应 `url` 拉取单张图片的上限。
const MAX_REMOTE_IMAGE_BYTES: usize = 100 * 1024 * 1024;
/// 从响应 `url` 拉取图片时允许的最大重定向跳数。
const MAX_REMOTE_IMAGE_REDIRECTS: usize = 5;
/// 未配置 `timeout_secs` 时，从响应 `url` 拉取图片的默认总超时（秒）。
const DEFAULT_REMOTE_IMAGE_TIMEOUT_SECS: f64 = 60.0;
/// 未配置 `connect_timeout_secs` 时，从响应 `url` 拉取图片的默认连接超时（秒）。
const DEFAULT_REMOTE_IMAGE_CONNECT_TIMEOUT_SECS: f64 = 15.0;
/// 上游错误响应体读取上限。
const MAX_ERROR_BODY_BYTES: usize = 256 * 1024;

/// `/v1/images/edits` 的请求编码方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditEncoding {
    /// 标准 multipart：单图用 `image`，多图用 `image[]`。
    #[default]
    Multipart,
    /// 兼容部分第三方网关：多图也重复使用 `image` 字段名。
    MultipartRepeatImage,
    /// OpenAI 2026 JSON 编辑体：`images: [{ image_url: "data:..." }]`。
    Json,
}

/// 图像生成 / 编辑可选参数；`None` 的字段不写入线上请求。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageGenParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_compression: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_fidelity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_encoding: Option<EditEncoding>,
    /// 透传到请求顶层的自定义扩展字段；与标准字段同名时以用户输入为准。
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra_params: Map<String, Value>,
}

/// 传入 `/v1/images/edits` 的参考图。
#[derive(Debug, Clone)]
pub struct ImageInputFile {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// 单张生成结果（原始字节 + 可选元信息）。
#[derive(Debug, Clone)]
pub struct GeneratedImage {
    pub bytes: Vec<u8>,
    /// 上游声明的 MIME / 格式提示（如 `image/png`、`image/gif`），实际以魔数探测为准。
    pub mime_hint: Option<String>,
    pub revised_prompt: Option<String>,
    pub source_url: Option<String>,
}

/// 一次图像生成 / 编辑调用的结果。
#[derive(Debug, Clone)]
pub struct ImageGenResponse {
    pub images: Vec<GeneratedImage>,
    /// 思考过程中的中间草图（例如 Gemini 生图模型返回的 `thought: true` 图片）。
    pub thought_images: Vec<GeneratedImage>,
    /// 思考过程中的文字摘要（例如 Gemini 生图模型返回的 `thought: true` 文本）。
    pub thought_text: Option<String>,
    pub output_format: Option<String>,
    pub usage: Option<Value>,
}

/// 图像生成错误。
#[derive(Debug, thiserror::Error)]
pub enum ImageGenError {
    #[error("HTTP {status}: {message}")]
    Upstream {
        status: u16,
        message: String,
        raw_body: String,
    },
    #[error("{0}")]
    Transport(String),
    #[error("{0}")]
    Decode(String),
}

impl ImageGenError {
    pub fn upstream_status(&self) -> Option<u16> {
        match self {
            Self::Upstream { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn raw_body(&self) -> Option<&str> {
        match self {
            Self::Upstream { raw_body, .. } => Some(raw_body.as_str()),
            _ => None,
        }
    }
}

impl Client {
    /// 调用图像生成或编辑接口：OpenAI 兼容协议按是否含输入图走 `/images/generations` 或 `/images/edits`，
    /// Gemini 原生协议统一走 `:generateContent`。
    pub async fn generate_images(
        &self,
        cfg: &LlmConfig,
        prompt: &str,
        inputs: &[ImageInputFile],
        params: &ImageGenParams,
    ) -> Result<ImageGenResponse, ImageGenError> {
        if cfg.protocol == Protocol::GeminiGenerateContent {
            return self
                .generate_images_gemini(cfg, prompt, inputs, params)
                .await;
        }
        let http = self
            .http_for(cfg)
            .map_err(|error| ImageGenError::Transport(error.to_string()))?;

        let response = if inputs.is_empty() {
            let url = cfg.images_generations_url();
            let body = build_json_body(cfg, prompt, None, params);
            let encoded = serde_json::to_vec(&body)
                .map_err(|error| ImageGenError::Decode(error.to_string()))?;
            record_tx(encoded.len() as u64);
            let mut req = http
                .post(&url)
                .header(CONTENT_TYPE, "application/json")
                .body(encoded);
            req = apply_common_headers(req, cfg);
            req.send()
                .await
                .map_err(|error| ImageGenError::Transport(error.to_string()))?
        } else {
            let url = cfg.images_edits_url();
            let encoding = params.edit_encoding.unwrap_or_default();
            match encoding {
                EditEncoding::Json => {
                    let body = build_json_body(cfg, prompt, Some(inputs), params);
                    let encoded = serde_json::to_vec(&body)
                        .map_err(|error| ImageGenError::Decode(error.to_string()))?;
                    record_tx(encoded.len() as u64);
                    let mut req = http
                        .post(&url)
                        .header(CONTENT_TYPE, "application/json")
                        .body(encoded);
                    req = apply_common_headers(req, cfg);
                    req.send()
                        .await
                        .map_err(|error| ImageGenError::Transport(error.to_string()))?
                }
                EditEncoding::Multipart | EditEncoding::MultipartRepeatImage => {
                    let repeat_plain = encoding == EditEncoding::MultipartRepeatImage;
                    let form = build_multipart_form(cfg, prompt, inputs, params, repeat_plain)?;
                    let approx_tx: u64 = inputs.iter().map(|item| item.bytes.len() as u64).sum();
                    record_tx(approx_tx);
                    let mut req = http.post(&url).multipart(form);
                    req = apply_common_headers(req, cfg);
                    req.send()
                        .await
                        .map_err(|error| ImageGenError::Transport(error.to_string()))?
                }
            }
        };

        let status = response.status();
        if !status.is_success() {
            let raw = read_limited(response, MAX_ERROR_BODY_BYTES).await;
            let raw_body = String::from_utf8_lossy(&raw).into_owned();
            let message = extract_upstream_message(&raw_body)
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("Upstream error").into());
            return Err(ImageGenError::Upstream {
                status: status.as_u16(),
                message,
                raw_body,
            });
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = read_limited_checked(response, MAX_RESPONSE_BYTES).await?;

        // 兜底：部分非标兼容服务直接返回二进制图片响应体。
        if content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("image/"))
        {
            return Ok(ImageGenResponse {
                images: vec![GeneratedImage {
                    bytes,
                    mime_hint: content_type,
                    revised_prompt: None,
                    source_url: None,
                }],
                thought_images: Vec::new(),
                thought_text: None,
                output_format: None,
                usage: None,
            });
        }

        parse_json_response(cfg, &bytes).await
    }

    /// Gemini 原生 `generateContent` 文生图与图生图/编辑（同时兼容 Developer API 与 Vertex AI）。
    async fn generate_images_gemini(
        &self,
        cfg: &LlmConfig,
        prompt: &str,
        inputs: &[ImageInputFile],
        params: &ImageGenParams,
    ) -> Result<ImageGenResponse, ImageGenError> {
        let http = self
            .http_for(cfg)
            .map_err(|error| ImageGenError::Transport(error.to_string()))?;
        let url = cfg.endpoint_url_for(false);
        let body = build_gemini_image_body(cfg, prompt, inputs, params);
        let encoded =
            serde_json::to_vec(&body).map_err(|error| ImageGenError::Decode(error.to_string()))?;
        record_tx(encoded.len() as u64);

        let mut req = http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .body(encoded);
        req = apply_common_headers(req, cfg);
        let response = req
            .send()
            .await
            .map_err(|error| ImageGenError::Transport(error.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let raw = read_limited(response, MAX_ERROR_BODY_BYTES).await;
            let raw_body = String::from_utf8_lossy(&raw).into_owned();
            let message = extract_upstream_message(&raw_body)
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("Upstream error").into());
            return Err(ImageGenError::Upstream {
                status: status.as_u16(),
                message,
                raw_body,
            });
        }

        let bytes = read_limited_checked(response, MAX_RESPONSE_BYTES).await?;
        parse_gemini_image_response(&bytes)
    }
}

/// 递归合并 JSON 对象，确保 `extra_body` / `extra_params` 中的嵌套 `generationConfig` / `imageConfig` 不被整块覆盖。
fn merge_json_object(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (key, value) in patch {
        if let Value::Object(patch_obj) = value
            && let Some(Value::Object(target_obj)) = target.get_mut(key)
        {
            merge_json_object(target_obj, patch_obj);
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

fn build_gemini_image_body(
    cfg: &LlmConfig,
    prompt: &str,
    inputs: &[ImageInputFile],
    params: &ImageGenParams,
) -> Map<String, Value> {
    let mut body = cfg.extra_body.clone();
    merge_json_object(&mut body, &params.extra_params);

    let mut parts = Vec::with_capacity(inputs.len() + 1);
    for file in inputs {
        parts.push(serde_json::json!({
            "inlineData": {
                "mimeType": file.mime_type,
                "data": STANDARD.encode(&file.bytes),
            }
        }));
    }
    if !prompt.is_empty() {
        parts.push(serde_json::json!({ "text": prompt }));
    }
    body.insert(
        "contents".into(),
        Value::Array(vec![serde_json::json!({
            "role": "user",
            "parts": parts,
        })]),
    );

    let mut gen_cfg = body
        .get("generationConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !gen_cfg.contains_key("responseModalities") {
        gen_cfg.insert(
            "responseModalities".into(),
            serde_json::json!(["TEXT", "IMAGE"]),
        );
    }
    if let Some(n) = params.n
        && n > 1
    {
        gen_cfg.insert("candidateCount".into(), Value::Number(n.min(8).into()));
    }

    let mut image_cfg = gen_cfg
        .get("imageConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(ratio) = params
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        image_cfg.insert("aspectRatio".into(), Value::String(ratio.to_owned()));
    }
    if let Some(size) = params
        .image_size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        image_cfg.insert("imageSize".into(), Value::String(size.to_owned()));
    }
    if !image_cfg.is_empty() {
        gen_cfg.insert("imageConfig".into(), Value::Object(image_cfg));
    }

    body.insert("generationConfig".into(), Value::Object(gen_cfg));
    body
}

fn parse_gemini_image_response(body: &[u8]) -> Result<ImageGenResponse, ImageGenError> {
    let value: Value = serde_json::from_slice(body).map_err(|error| {
        let preview = String::from_utf8_lossy(&body[..body.len().min(512)]);
        ImageGenError::Decode(
            moc_i18n::t!("llm.image_gen.json_parse", error = error, preview = preview).into_owned(),
        )
    })?;
    let root = value
        .as_array()
        .and_then(|arr| arr.first())
        .unwrap_or(&value);
    if root.get("error").is_some_and(|err| !err.is_null()) {
        let raw_body = String::from_utf8_lossy(body).into_owned();
        let status = root
            .pointer("/error/code")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(500);
        let message =
            extract_upstream_message(&raw_body).unwrap_or_else(|| "Upstream error".into());
        return Err(ImageGenError::Upstream {
            status,
            message,
            raw_body,
        });
    }

    let mut images = Vec::new();
    let mut thought_images = Vec::new();
    let mut thought_texts = Vec::new();
    let mut fallback_texts = Vec::new();
    let mut first_finish_reason: Option<String> = None;

    for candidate in root
        .get("candidates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if first_finish_reason.is_none() {
            first_finish_reason = candidate
                .get("finishReason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        let mut candidate_text = Vec::new();
        let mut candidate_images: Vec<GeneratedImage> = Vec::new();
        for part in candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
            if let Some(text) = part
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if is_thought {
                    thought_texts.push(text.to_owned());
                } else {
                    candidate_text.push(text.to_owned());
                }
            }
            if let Some(inline) = part.get("inlineData").and_then(Value::as_object)
                && let Some(raw_b64) = inline
                    .get("data")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let (data_mime, b64) = strip_data_url(raw_b64);
                let decoded = STANDARD.decode(b64.trim()).map_err(|error| {
                    ImageGenError::Decode(
                        moc_i18n::t!("llm.image_gen.b64_decode", error = error).into_owned(),
                    )
                })?;
                let mime_hint = data_mime.map(str::to_owned).or_else(|| {
                    inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
                let generated = GeneratedImage {
                    bytes: decoded,
                    mime_hint,
                    revised_prompt: None,
                    source_url: None,
                };
                if is_thought {
                    thought_images.push(generated);
                } else {
                    candidate_images.push(generated);
                }
            }
        }
        let joined_text = (!candidate_text.is_empty()).then(|| candidate_text.join("\n"));
        if candidate_images.is_empty() {
            if let Some(text) = joined_text {
                fallback_texts.push(text);
            }
        } else {
            if let Some(text) = joined_text
                && let Some(first) = candidate_images.first_mut()
            {
                first.revised_prompt = Some(text);
            }
            images.extend(candidate_images);
        }
    }

    if images.is_empty() {
        let block_reason = root
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let detail = if let Some(reason) = block_reason {
            format!("promptFeedback.blockReason={reason}")
        } else if !fallback_texts.is_empty() {
            fallback_texts.join("\n")
        } else if let Some(reason) = first_finish_reason {
            format!("finishReason={reason}")
        } else {
            moc_i18n::t!("llm.image_gen.empty_data").into_owned()
        };
        return Err(ImageGenError::Decode(
            moc_i18n::t!("llm.image_gen.gemini_no_image", detail = detail).into_owned(),
        ));
    }

    let thought_text = (!thought_texts.is_empty()).then(|| thought_texts.join("\n\n"));
    Ok(ImageGenResponse {
        images,
        thought_images,
        thought_text,
        output_format: None,
        usage: root.get("usageMetadata").cloned(),
    })
}

fn apply_common_headers(
    mut builder: reqwest::RequestBuilder,
    cfg: &LlmConfig,
) -> reqwest::RequestBuilder {
    match &cfg.auth {
        Auth::None => {}
        Auth::Bearer(token) => {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        Auth::Header { name, value } => {
            builder = builder.header(name.as_str(), value.as_str());
        }
    }
    for (name, value) in &cfg.headers {
        // multipart 请求的 Content-Type 必须由 reqwest 带 boundary 生成，跳过人工覆盖。
        if name.eq_ignore_ascii_case("content-type") {
            continue;
        }
        builder = builder.header(name.as_str(), value.as_str());
    }
    if let Some(timeout) = positive_duration(cfg.timeout_secs) {
        builder = builder.timeout(timeout);
    }
    builder
}

fn build_json_body(
    cfg: &LlmConfig,
    prompt: &str,
    inputs: Option<&[ImageInputFile]>,
    params: &ImageGenParams,
) -> Map<String, Value> {
    // 优先级：供应商/模型 compat.extra_body < 本次请求 extra_params < 显式表单参数 < model/prompt/images。
    let mut body = cfg.extra_body.clone();
    for (key, value) in &params.extra_params {
        body.insert(key.clone(), value.clone());
    }
    insert_standard_fields(&mut body, params);
    body.insert("model".into(), Value::String(cfg.model.clone()));
    body.insert("prompt".into(), Value::String(prompt.to_owned()));
    if let Some(files) = inputs {
        let images = files
            .iter()
            .map(|file| {
                let data_url = format!(
                    "data:{};base64,{}",
                    file.mime_type,
                    STANDARD.encode(&file.bytes)
                );
                serde_json::json!({ "image_url": data_url })
            })
            .collect::<Vec<_>>();
        body.insert("images".into(), Value::Array(images));
    }
    body
}

fn build_multipart_form(
    cfg: &LlmConfig,
    prompt: &str,
    inputs: &[ImageInputFile],
    params: &ImageGenParams,
    repeat_plain_image: bool,
) -> Result<Form, ImageGenError> {
    let mut fields = cfg.extra_body.clone();
    for (key, value) in &params.extra_params {
        fields.insert(key.clone(), value.clone());
    }
    insert_standard_fields(&mut fields, params);
    fields.insert("model".into(), Value::String(cfg.model.clone()));
    fields.insert("prompt".into(), Value::String(prompt.to_owned()));

    let mut form = Form::new();
    for (key, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(s) => s,
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            other => other.to_string(),
        };
        form = form.text(key, text);
    }

    let field_name = if inputs.len() > 1 && !repeat_plain_image {
        "image[]"
    } else {
        "image"
    };
    for file in inputs {
        let part = Part::bytes(file.bytes.clone())
            .file_name(file.filename.clone())
            .mime_str(&file.mime_type)
            .map_err(|error| ImageGenError::Decode(error.to_string()))?;
        form = form.part(field_name, part);
    }
    Ok(form)
}

fn insert_standard_fields(body: &mut Map<String, Value>, params: &ImageGenParams) {
    if let Some(n) = params.n {
        body.insert("n".into(), Value::Number(n.into()));
    }
    for (key, value) in [
        ("size", &params.size),
        ("aspect_ratio", &params.aspect_ratio),
        ("image_size", &params.image_size),
        ("quality", &params.quality),
        ("background", &params.background),
        ("output_format", &params.output_format),
        ("response_format", &params.response_format),
        ("input_fidelity", &params.input_fidelity),
        ("style", &params.style),
        ("moderation", &params.moderation),
    ] {
        if let Some(text) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            body.insert(key.into(), Value::String(text.to_owned()));
        }
    }
    if let Some(compression) = params.output_compression {
        body.insert(
            "output_compression".into(),
            Value::Number(compression.into()),
        );
    }
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(default)]
    data: Vec<WireImageItem>,
    output_format: Option<String>,
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct WireImageItem {
    b64_json: Option<String>,
    url: Option<String>,
    revised_prompt: Option<String>,
    media_type: Option<String>,
}

async fn parse_json_response(
    cfg: &LlmConfig,
    body: &[u8],
) -> Result<ImageGenResponse, ImageGenError> {
    let wire: WireResponse = serde_json::from_slice(body).map_err(|error| {
        let preview = String::from_utf8_lossy(&body[..body.len().min(512)]);
        ImageGenError::Decode(
            moc_i18n::t!("llm.image_gen.json_parse", error = error, preview = preview).into_owned(),
        )
    })?;
    if wire.data.is_empty() {
        return Err(ImageGenError::Decode(
            moc_i18n::t!("llm.image_gen.empty_data").into_owned(),
        ));
    }
    let default_mime = wire
        .output_format
        .as_deref()
        .and_then(format_to_mime)
        .map(str::to_owned);

    let mut images = Vec::with_capacity(wire.data.len());
    for item in wire.data {
        if let Some(raw_b64) = item
            .b64_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (data_mime, b64) = strip_data_url(raw_b64);
            let bytes = STANDARD.decode(b64.trim()).map_err(|error| {
                ImageGenError::Decode(
                    moc_i18n::t!("llm.image_gen.b64_decode", error = error).into_owned(),
                )
            })?;
            images.push(GeneratedImage {
                bytes,
                mime_hint: data_mime
                    .map(str::to_owned)
                    .or(item.media_type)
                    .or_else(|| default_mime.clone()),
                revised_prompt: item.revised_prompt,
                source_url: item.url,
            });
        } else if let Some(url) = item.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let (bytes, mime) = download_remote_image(cfg, url).await?;
            images.push(GeneratedImage {
                bytes,
                mime_hint: mime.or(item.media_type).or_else(|| default_mime.clone()),
                revised_prompt: item.revised_prompt,
                source_url: Some(url.to_owned()),
            });
        } else {
            return Err(ImageGenError::Decode(
                moc_i18n::t!("llm.image_gen.missing_payload").into_owned(),
            ));
        }
    }

    Ok(ImageGenResponse {
        images,
        thought_images: Vec::new(),
        thought_text: None,
        output_format: wire.output_format,
        usage: wire.usage,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SameOriginAllowance {
    LocalhostLoopbackOnly,
    LiteralNonPublicIp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AllowedUpstreamOrigin {
    scheme: String,
    host_key: String,
    port: u16,
    kind: SameOriginAllowance,
}

fn canonical_host_and_ip(url: &Url) -> Option<(String, Option<IpAddr>)> {
    let raw = url.host_str()?;
    let trimmed = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        Some((ip.to_string(), Some(ip)))
    } else {
        Some((raw.trim_end_matches('.').to_ascii_lowercase(), None))
    }
}

fn allowed_upstream_origin(cfg: &LlmConfig) -> Option<AllowedUpstreamOrigin> {
    let url = Url::parse(&cfg.base_url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let port = url.port_or_known_default()?;
    let (host_key, ip_opt) = canonical_host_and_ip(&url)?;
    let kind = match ip_opt {
        Some(ip) if !is_public_ip(ip) => SameOriginAllowance::LiteralNonPublicIp,
        Some(_) => return None,
        None if host_key == "localhost" => SameOriginAllowance::LocalhostLoopbackOnly,
        None => return None,
    };
    Some(AllowedUpstreamOrigin {
        scheme: url.scheme().to_owned(),
        host_key,
        port,
        kind,
    })
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    if ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
        || ip.is_multicast()
    {
        return false;
    }
    // 0.0.0.0/8（当前网络）
    if a == 0 {
        return false;
    }
    // 100.64.0.0/10（CGNAT 共享地址空间，RFC 6598）
    if a == 100 && (b & 0b1100_0000) == 64 {
        return false;
    }
    // 192.0.0.0/24（IETF 协议保留段）
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 198.18.0.0/15（基准测试网络，RFC 2544）
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 240.0.0.0/4（保留地址段，含受限广播）
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    if let Some(v4) = ip.to_ipv4() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    // NAT64 64:ff9b::/96：校验内嵌 IPv4 地址
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0
    {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            segs[6] as u8,
            (segs[7] >> 8) as u8,
            segs[7] as u8,
        );
        return is_public_ipv4(v4);
    }
    // NAT64 局部使用段 64:ff9b:1::/48
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return false;
    }
    // 6to4 2002::/16：校验内嵌 IPv4 地址
    if segs[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
        );
        return is_public_ipv4(v4);
    }
    // Teredo 2001::/32
    if segs[0] == 0x2001 && segs[1] == 0 {
        return false;
    }
    // ULA fc00::/7
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local fe80::/10
    if (segs[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Site-local fec0::/10
    if (segs[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Documentation 2001:db8::/32
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    // Discard 100::/64
    if segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
        return false;
    }
    true
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn positive_duration(secs: Option<f64>) -> Option<Duration> {
    let secs = secs.filter(|s| s.is_finite() && *s > 0.0)?;
    Duration::try_from_secs_f64(secs).ok()
}

fn remote_image_timeout(cfg: &LlmConfig) -> Duration {
    positive_duration(cfg.timeout_secs)
        .unwrap_or_else(|| Duration::from_secs_f64(DEFAULT_REMOTE_IMAGE_TIMEOUT_SECS))
}

fn remote_image_connect_timeout(cfg: &LlmConfig) -> Duration {
    positive_duration(cfg.connect_timeout_secs)
        .unwrap_or_else(|| Duration::from_secs_f64(DEFAULT_REMOTE_IMAGE_CONNECT_TIMEOUT_SECS))
}

/// 校验图片下载目标 URL 的协议与目标网络，必要时解析域名并钉死 IP，防止 SSRF 与 DNS 重绑定。
async fn validate_and_pin_target(
    url: &Url,
    upstream: Option<&AllowedUpstreamOrigin>,
) -> Result<Option<(String, Vec<SocketAddr>)>, ImageGenError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ImageGenError::Transport(
            moc_i18n::t!("llm.image_gen.unsupported_scheme", scheme = url.scheme()).into_owned(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ImageGenError::Transport(
            moc_i18n::t!("llm.image_gen.embedded_creds").into_owned(),
        ));
    }
    let port = url.port_or_known_default().ok_or_else(|| {
        ImageGenError::Transport(moc_i18n::t!("llm.image_gen.missing_port").into_owned())
    })?;
    let (host_key, ip_opt) = canonical_host_and_ip(url).ok_or_else(|| {
        ImageGenError::Transport(moc_i18n::t!("llm.image_gen.missing_host").into_owned())
    })?;
    let raw_host = url.host_str().ok_or_else(|| {
        ImageGenError::Transport(moc_i18n::t!("llm.image_gen.missing_host").into_owned())
    })?;

    let is_same_upstream_origin = upstream
        .is_some_and(|u| u.scheme == url.scheme() && u.host_key == host_key && u.port == port);

    if let Some(ip) = ip_opt {
        let allowed = is_public_ip(ip)
            || (is_same_upstream_origin
                && upstream.is_some_and(|u| u.kind == SameOriginAllowance::LiteralNonPublicIp));
        if !allowed {
            return Err(ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.non_public_ip", ip = ip).into_owned(),
            ));
        }
        return Ok(None);
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((raw_host, port))
        .await
        .map_err(|error| {
            ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.dns_failed", error = error).into_owned(),
            )
        })?
        .collect();
    if addrs.is_empty() {
        return Err(ImageGenError::Transport(
            moc_i18n::t!("llm.image_gen.dns_empty", host = raw_host).into_owned(),
        ));
    }

    let allow_localhost_loopback = is_same_upstream_origin
        && upstream.is_some_and(|u| u.kind == SameOriginAllowance::LocalhostLoopbackOnly);

    for addr in &addrs {
        let ip = addr.ip();
        let ok = if allow_localhost_loopback {
            ip.is_loopback()
        } else {
            is_public_ip(ip)
        };
        if !ok {
            return Err(ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.dns_non_public", host = raw_host, ip = ip).into_owned(),
            ));
        }
    }

    Ok(Some((raw_host.to_owned(), addrs)))
}

async fn download_remote_image(
    cfg: &LlmConfig,
    raw_url: &str,
) -> Result<(Vec<u8>, Option<String>), ImageGenError> {
    let timeout = remote_image_timeout(cfg);
    let deadline = Instant::now() + timeout;
    match tokio::time::timeout_at(
        deadline,
        download_remote_image_inner(cfg, raw_url, deadline),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(ImageGenError::Transport(
            moc_i18n::t!(
                "llm.image_gen.download_timeout_secs",
                secs = format!("{:.1}", timeout.as_secs_f64())
            )
            .into_owned(),
        )),
    }
}

async fn download_remote_image_inner(
    cfg: &LlmConfig,
    raw_url: &str,
    deadline: Instant,
) -> Result<(Vec<u8>, Option<String>), ImageGenError> {
    let mut current_url = Url::parse(raw_url).map_err(|error| {
        ImageGenError::Transport(
            moc_i18n::t!("llm.image_gen.invalid_url", error = error).into_owned(),
        )
    })?;
    let upstream = allowed_upstream_origin(cfg);
    let base_connect_timeout = remote_image_connect_timeout(cfg);

    for redirects in 0..=MAX_REMOTE_IMAGE_REDIRECTS {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.download_timeout").into_owned(),
            ));
        }

        let pinned = validate_and_pin_target(&current_url, upstream.as_ref()).await?;
        crate::ensure_tls_provider();
        let mut builder = ReqwestClient::builder()
            .redirect(Policy::none())
            .connect_timeout(base_connect_timeout.min(remaining));
        if let Some((domain, addrs)) = pinned {
            builder = builder.resolve_to_addrs(&domain, &addrs);
        }
        let hop_client = builder.build().map_err(|error| {
            ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.client_build", error = error).into_owned(),
            )
        })?;

        let response = hop_client
            .get(current_url.as_str())
            .timeout(remaining)
            .send()
            .await
            .map_err(|error| {
                ImageGenError::Transport(
                    moc_i18n::t!("llm.image_gen.download_failed", error = error).into_owned(),
                )
            })?;
        let status = response.status();
        if status.is_redirection() {
            if redirects >= MAX_REMOTE_IMAGE_REDIRECTS {
                return Err(ImageGenError::Transport(
                    moc_i18n::t!(
                        "llm.image_gen.too_many_redirects",
                        max = MAX_REMOTE_IMAGE_REDIRECTS
                    )
                    .into_owned(),
                ));
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    ImageGenError::Transport(
                        moc_i18n::t!("llm.image_gen.redirect_no_location").into_owned(),
                    )
                })?;
            current_url = current_url.join(location).map_err(|error| {
                ImageGenError::Transport(
                    moc_i18n::t!("llm.image_gen.redirect_bad_target", error = error).into_owned(),
                )
            })?;
            continue;
        }
        if !status.is_success() {
            return Err(ImageGenError::Transport(
                moc_i18n::t!("llm.image_gen.download_http_status", status = status).into_owned(),
            ));
        }
        let mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|ct| ct.split(';').next().unwrap_or(ct).trim().to_owned());
        let bytes = read_limited_checked(response, MAX_REMOTE_IMAGE_BYTES).await?;
        return Ok((bytes, mime));
    }

    unreachable!("重定向循环已在上限处返回")
}

fn strip_data_url(input: &str) -> (Option<&str>, &str) {
    if let Some(rest) = input.strip_prefix("data:")
        && let Some((meta, payload)) = rest.split_once(";base64,")
    {
        return (Some(meta), payload);
    }
    (None, input)
}

fn format_to_mime(format: &str) -> Option<&'static str> {
    match format.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

fn extract_upstream_message(raw: &str) -> Option<String> {
    let json: Value = serde_json::from_str(raw).ok()?;
    let root = json.as_array().and_then(|arr| arr.first()).unwrap_or(&json);
    root.get("error")
        .and_then(|err| err.get("message").or(Some(err)))
        .and_then(Value::as_str)
        .or_else(|| root.get("message").and_then(Value::as_str))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        record_rx(chunk.len() as u64);
        let room = limit.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        let take = chunk.len().min(room);
        out.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    out
}

async fn read_limited_checked(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ImageGenError> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ImageGenError::Transport(error.to_string()))?
    {
        record_rx(chunk.len() as u64);
        if out.len() + chunk.len() > limit {
            return Err(ImageGenError::Decode(
                moc_i18n::t!("llm.image_gen.body_too_large", mib = limit / (1024 * 1024))
                    .into_owned(),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn generations_omits_unset_fields_and_parses_b64_and_url() {
        let server = MockServer::start().await;
        let pixel = b"\x89PNG\r\n\x1a\nfake";
        Mock::given(method("GET"))
            .and(path("/img/1.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(pixel.to_vec()),
            )
            .mount(&server)
            .await;

        let img_url = format!("{}/img/1.png", server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/images/generations"))
            .and(header("authorization", "Bearer test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "output_format": "png",
                "data": [
                    { "b64_json": STANDARD.encode(pixel), "revised_prompt": "revised" },
                    { "url": img_url }
                ]
            })))
            .mount(&server)
            .await;

        let cfg = LlmConfig {
            base_url: format!("{}/v1", server.uri()),
            model: "custom-flux-model".into(),
            auth: Auth::Bearer("test-key".into()),
            ..Default::default()
        };
        let params = ImageGenParams {
            size: Some("1024x1024".into()),
            ..Default::default()
        };
        let client = Client::new();
        let resp = client
            .generate_images(&cfg, "a red apple", &[], &params)
            .await
            .expect("生成成功");

        assert_eq!(resp.images.len(), 2);
        assert_eq!(resp.images[0].bytes, pixel);
        assert_eq!(resp.images[0].revised_prompt.as_deref(), Some("revised"));
        assert_eq!(resp.images[1].bytes, pixel);

        let requests = server.received_requests().await.unwrap();
        let gen_req = requests
            .iter()
            .find(|r| r.url.path() == "/v1/images/generations")
            .unwrap();
        let sent: Value = serde_json::from_slice(&gen_req.body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "model": "custom-flux-model",
                "prompt": "a red apple",
                "size": "1024x1024"
            })
        );
    }

    #[tokio::test]
    async fn edits_multipart_uses_image_array_and_preserves_upstream_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/images/edits"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":{"message":"model does not support edits"}}"#),
            )
            .mount(&server)
            .await;

        let cfg = LlmConfig {
            base_url: server.uri(),
            model: "txt2img-only".into(),
            ..Default::default()
        };
        let inputs = vec![
            ImageInputFile {
                filename: "a.png".into(),
                mime_type: "image/png".into(),
                bytes: b"img1".to_vec(),
            },
            ImageInputFile {
                filename: "b.png".into(),
                mime_type: "image/png".into(),
                bytes: b"img2".to_vec(),
            },
        ];
        let err = Client::new()
            .generate_images(&cfg, "make it blue", &inputs, &ImageGenParams::default())
            .await
            .unwrap_err();
        assert_eq!(err.upstream_status(), Some(400));
        assert!(
            err.raw_body()
                .unwrap()
                .contains("model does not support edits")
        );

        let requests = server.received_requests().await.unwrap();
        let body = String::from_utf8_lossy(&requests[0].body);
        assert!(body.contains("name=\"image[]\""), "多图应使用 image[] 字段");
        assert!(body.contains("filename=\"a.png\""));
        assert!(body.contains("filename=\"b.png\""));
    }

    #[tokio::test]
    async fn download_remote_image_rejects_disallowed_schemes_and_private_targets() {
        let upstream = MockServer::start().await;
        let other_local = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/secret.png"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"secret".to_vec()))
            .mount(&other_local)
            .await;

        let redirect_target = format!("{}/secret.png", other_local.uri());
        Mock::given(method("GET"))
            .and(path("/redirect-ssrf"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", redirect_target.as_str()),
            )
            .mount(&upstream)
            .await;

        let cfg = LlmConfig {
            base_url: format!("{}/v1", upstream.uri()),
            ..Default::default()
        };

        // 拒绝非 http/https 协议
        let err = download_remote_image(&cfg, "file:///etc/passwd")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("协议"), "{err}");

        // 拒绝私网与跨端口回环地址
        let err = download_remote_image(&cfg, "http://10.0.0.1/img.png")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("非公网"), "{err}");

        let err = download_remote_image(&cfg, &format!("{}/secret.png", other_local.uri()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("非公网"), "{err}");

        // 拒绝同源接口重定向到另一本地端口
        let err = download_remote_image(&cfg, &format!("{}/redirect-ssrf", upstream.uri()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("非公网"), "{err}");
        assert!(other_local.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn download_remote_image_honors_cfg_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(2))
                    .set_body_bytes(b"slow".to_vec()),
            )
            .mount(&server)
            .await;

        let cfg = LlmConfig {
            base_url: format!("{}/v1", server.uri()),
            timeout_secs: Some(0.1),
            ..Default::default()
        };

        let err = download_remote_image(&cfg, &format!("{}/slow.png", server.uri()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("超时"), "{err}");
    }

    #[tokio::test]
    async fn gemini_native_image_gen_separates_thought_drafts_and_supports_edits() {
        let server = MockServer::start().await;
        let draft_png = b"\x89PNG\r\n\x1a\ndraft";
        let final_png = b"\x89PNG\r\n\x1a\nfinal";

        Mock::given(method("POST"))
            .and(path(
                "/v1beta/models/gemini-3-pro-image-preview:generateContent",
            ))
            .and(header("x-goog-api-key", "gem-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            { "thought": true, "text": "sketch composition" },
                            {
                                "thought": true,
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": STANDARD.encode(draft_png)
                                }
                            },
                            { "text": "Here is the edited neon city." },
                            {
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": STANDARD.encode(final_png)
                                }
                            }
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 20 }
            })))
            .mount(&server)
            .await;

        let cfg = LlmConfig {
            protocol: Protocol::GeminiGenerateContent,
            base_url: server.uri(),
            model: "gemini-3-pro-image-preview".into(),
            auth: Auth::Header {
                name: "x-goog-api-key".into(),
                value: "gem-key".into(),
            },
            ..Default::default()
        };
        let inputs = vec![ImageInputFile {
            filename: "ref.png".into(),
            mime_type: "image/png".into(),
            bytes: b"ref-bytes".to_vec(),
        }];
        let params = ImageGenParams {
            aspect_ratio: Some("16:9".into()),
            image_size: Some("2K".into()),
            size: Some("1024x1024".into()), // OpenAI 专属字段不应透传到 Gemini。
            ..Default::default()
        };

        let resp = Client::new()
            .generate_images(&cfg, "add neon rain", &inputs, &params)
            .await
            .expect("Gemini 生图成功");
        assert_eq!(resp.images.len(), 1);
        assert_eq!(resp.images[0].bytes, final_png);
        assert_eq!(
            resp.images[0].revised_prompt.as_deref(),
            Some("Here is the edited neon city.")
        );
        assert_eq!(resp.thought_images.len(), 1);
        assert_eq!(resp.thought_images[0].bytes, draft_png);
        assert_eq!(resp.thought_text.as_deref(), Some("sketch composition"));

        let reqs = server.received_requests().await.unwrap();
        let sent: Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(
            sent["generationConfig"]["imageConfig"],
            serde_json::json!({"aspectRatio": "16:9", "imageSize": "2K"})
        );
        assert_eq!(
            sent["generationConfig"]["responseModalities"],
            serde_json::json!(["TEXT", "IMAGE"])
        );
        assert!(sent.get("size").is_none());
        assert_eq!(
            sent["contents"][0]["parts"][0]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(sent["contents"][0]["parts"][1]["text"], "add neon rain");
    }
}
