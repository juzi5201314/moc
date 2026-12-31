//! 内置图像生成与编辑工具（`image_gen`）。
//!
//! 仅在 `[models.roles].image_gen` 显式选定已启用的生图模型后对会话暴露；
//! 复用 `moc_llm::Client::generate_images` 同时兼容 OpenAI Images API 与 Gemini 原生协议，
//! 默认将高清原图保存至 `artifact://images/`（Ask/Plan 只读模式亦可用），
//! 指定 `output_path` 写入工作区时严格执行沙盒写权限检查。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use futures_util::future::BoxFuture;
use moc_llm::{
    ContentPart, ImageGenError, ImageGenParams, ImageInputFile, ImageSource, Protocol, ToolDef,
    inspect_image_bytes, make_tool_preview_image, validate_image_bytes,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::{
    Tier, Tool, ToolCtx, ToolError, ToolOutcome, ToolOutput, ensure_path_access, normalized, schema,
};
use crate::ResolvedModel;
use crate::concurrency::RequestPriority;
use crate::resources::{ResourceBacking, ResourceRouter, is_resource_uri};
use crate::sandbox::Access;

/// 单次编辑最多传入的参考图张数。
const MAX_REFERENCE_IMAGES: usize = 5;
/// 单次调用最多生成的变体张数。
const MAX_OUTPUT_IMAGES: u8 = 4;
/// 单张参考图的最大体积（字节），与 `moc-llm` 输入上限对齐。
const MAX_REF_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
/// 历史 `recent:N` 索引允许回溯的最大张数。
const MAX_RECENT_IMAGE_INDEX: usize = 10;

static IMAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageGenArgs {
    pub prompt: String,
    #[serde(default)]
    pub reference_images: Option<Vec<String>>,
    #[serde(default)]
    pub aspect_ratio: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub n: Option<u8>,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

pub(crate) fn parse_args(args: Value) -> Result<ImageGenArgs, ToolError> {
    serde_json::from_value(args).map_err(|error| {
        ToolError::new("E_BAD_PAYLOAD", format!("invalid image_gen args: {error}"))
    })
}

/// Ask / Plan 只读模式下，仅放行未指定 `output_path`（仅写入会话私有 `artifact://images/`）的调用。
pub(crate) fn is_session_artifact_only(raw_arguments: &str) -> bool {
    let Ok(args) = serde_json::from_str::<Value>(raw_arguments) else {
        return false;
    };
    let Ok(parsed) = parse_args(args) else {
        return false;
    };
    parsed
        .output_path
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
}

/// 提取 `image_gen` 参数中需要经过沙盒读/写授权检查的本地路径。
pub(crate) fn sandbox_paths(
    cwd: &Path,
    paths: &crate::session::store::SessionPaths,
    args: &Value,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(parsed) = parse_args(args.clone()) else {
        return (Vec::new(), Vec::new());
    };
    let mut reads = Vec::new();
    if let Some(refs) = parsed.reference_images {
        for item in refs {
            let trimmed = item.trim();
            if trimmed.is_empty()
                || parse_user_image_index(trimmed).is_some()
                || parse_recent_image_index(trimmed).is_some()
                || is_resource_uri(trimmed)
            {
                continue;
            }
            let path = resolve_local_path(cwd, trimmed);
            if !is_in_session_uploads(paths, &path) {
                reads.push(path);
            }
        }
    }
    let mut writes = Vec::new();
    if let Some(out) = parsed
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_resource_uri(out)
    {
        writes.push(resolve_local_path(cwd, out));
    }
    (reads, writes)
}

pub struct ImageGenTool;

impl Tool for ImageGenTool {
    fn name(&self) -> &str {
        "image_gen"
    }

    fn description(&self) -> &str {
        "Generate new raster images or edit existing images using the configured image generation model. Saves to artifact://images/ by default or to output_path in the workspace."
    }

    fn tier(&self) -> Tier {
        Tier::Write
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> ToolDef {
        ToolDef {
            name: self.name().into(),
            description: Some(self.description().into()),
            parameters: schema(
                json!({
                    "prompt": {
                        "type": "string",
                        "description": "Detailed description of the image to generate, or explicit editing instructions preserving invariants for reference_images."
                    },
                    "reference_images": {
                        "type": "array",
                        "maxItems": MAX_REFERENCE_IMAGES,
                        "items": { "type": "string" },
                        "description": "Optional reference or edit source images (up to 5). Each entry may be a local file path, an artifact:// URI (e.g. artifact://images/..., artifact://browser/...), '#N' for user image N in this session (1-based across messages), or 'recent:N' for the N-th most recent image in the conversation (1 = latest)."
                    },
                    "aspect_ratio": {
                        "type": "string",
                        "enum": ["auto", "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
                        "description": "Desired aspect ratio (mapped automatically across OpenAI and Gemini image protocols; default auto)."
                    },
                    "quality": {
                        "type": "string",
                        "enum": ["auto", "low", "medium", "high"],
                        "description": "Generation quality / resolution tier (default auto)."
                    },
                    "background": {
                        "type": "string",
                        "enum": ["auto", "opaque", "transparent"],
                        "description": "Background transparency preference when supported by the selected image model (default auto)."
                    },
                    "n": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_OUTPUT_IMAGES,
                        "description": "Number of variants to generate for this prompt (1-4, default 1). Use separate calls for distinct assets."
                    },
                    "output_path": {
                        "type": "string",
                        "description": "Optional workspace destination path (e.g. assets/hero.png). Omit for previews, drafts, or read-only modes to save under artifact://images/."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional image model selector (provider/model) to override the configured models.roles.image_gen default."
                    }
                }),
                &["prompt"],
            ),
            strict: None,
        }
    }

    fn output_schema(&self) -> Option<&Value> {
        static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        Some(SCHEMA.get_or_init(|| {
            json!({
                "type": "object",
                "properties": {
                    "model": { "type": "string" },
                    "mode": { "type": "string", "enum": ["generate", "edit"] },
                    "images": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string" },
                                "uri": { "type": ["string", "null"] },
                                "path": { "type": "string" },
                                "width": { "type": ["integer", "null"] },
                                "height": { "type": ["integer", "null"] },
                                "mime_type": { "type": "string" },
                                "bytes": { "type": "integer" },
                                "revised_prompt": { "type": ["string", "null"] }
                            },
                            "required": ["target", "path", "mime_type", "bytes"]
                        }
                    },
                    "thought_text": { "type": ["string", "null"] }
                },
                "required": ["model", "mode", "images"]
            })
        }))
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move { run_image_gen(ctx, args).await })
    }
}

async fn run_image_gen(ctx: &ToolCtx, raw_args: Value) -> Result<ToolOutcome, ToolError> {
    let args = parse_args(raw_args)?;
    let prompt = args.prompt.trim();
    if prompt.is_empty() {
        return Err(ToolError::new("E_BAD_PAYLOAD", "prompt must not be empty"));
    }

    let config = ctx.live_config();
    let model = resolve_target_model(&config, args.model.as_deref())?;

    let output_path = args
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(target) = output_path {
        if ctx.read_only() {
            return Err(ToolError::new(
                "E_MODE",
                "In read-only mode, image_gen cannot write to output_path; omit output_path to save under artifact://images/ instead.",
            ));
        }
        if is_resource_uri(target) {
            return Err(ToolError::new(
                "E_URI_READ_ONLY",
                "output_path must be a workspace filesystem path; omit output_path to save under artifact://images/.",
            ));
        }
        ensure_path_access(ctx, target, Access::Write)?;
    }

    let n = args.n.unwrap_or(1);
    if !(1..=MAX_OUTPUT_IMAGES).contains(&n) {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!("n must be between 1 and {MAX_OUTPUT_IMAGES}"),
        ));
    }

    let inputs = load_reference_images(ctx, args.reference_images.as_deref()).await?;
    let mode = if inputs.is_empty() {
        "generate"
    } else {
        "edit"
    };
    let params = build_params(
        model.llm.protocol,
        args.aspect_ratio.as_deref(),
        args.quality.as_deref(),
        args.background.as_deref(),
        args.n,
        output_path,
    )?;

    let priority = if ctx.subagent {
        RequestPriority::Subagent
    } else {
        RequestPriority::Interactive
    };
    let response = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => {
            return Err(ToolError::new("E_CANCELLED", "image generation cancelled"));
        }
        result = ctx.core.request_images(&model, priority, prompt, &inputs, &params) => {
            result.map_err(map_image_gen_error)?
        }
    };

    if response.images.is_empty() {
        return Err(ToolError::new(
            "E_IMAGE_GEN",
            "image model returned no images",
        ));
    }

    let total = response.images.len();
    let mut saved_entries = Vec::with_capacity(total);
    let mut preview_images = Vec::new();
    let slug = prompt_slug(prompt);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();

    for (index, item) in response.images.into_iter().enumerate() {
        let info = inspect_image_bytes(&item.bytes, item.mime_hint.as_deref());
        let (disk_path, display_target, artifact_uri) = if let Some(target) = output_path {
            let dest = build_workspace_output_path(&ctx.cwd, target, index, total, info.extension)?;
            ensure_path_access(ctx, &dest.to_string_lossy(), Access::Write)?;
            write_bytes_atomic(&dest, &item.bytes).await?;
            let display = workspace_display_path(&ctx.cwd, &dest);
            (dest, display, None)
        } else {
            let dir = ctx.paths.images();
            tokio::fs::create_dir_all(&dir).await.map_err(|error| {
                ToolError::new(
                    "E_IO",
                    format!("failed to create session images directory: {error}"),
                )
            })?;
            let seq = IMAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let filename = if total > 1 {
                format!("{slug}-{ts}-{seq}-{}.{}", index + 1, info.extension)
            } else {
                format!("{slug}-{ts}-{seq}.{}", info.extension)
            };
            let dest = dir.join(&filename);
            write_bytes_atomic(&dest, &item.bytes).await?;
            let uri = ctx
                .artifact_store()
                .uri_for_path(&dest)
                .map_err(|error| ToolError::new(error.code, error.message))?;
            (dest, uri.clone(), Some(uri))
        };

        if ctx.accepts_image
            && preview_images.len() < usize::from(MAX_OUTPUT_IMAGES)
            && let Some(preview) = make_tool_preview_image(&item.bytes, Some(info.mime_type))
        {
            preview_images.push(preview);
        }

        saved_entries.push(SavedImageRecord {
            target: display_target,
            uri: artifact_uri,
            path: disk_path.to_string_lossy().into_owned(),
            width: info.width,
            height: info.height,
            mime_type: info.mime_type,
            bytes: item.bytes.len(),
            revised_prompt: item.revised_prompt,
        });
    }

    let transparent_ignored = model.llm.protocol == Protocol::GeminiGenerateContent
        && args.background.as_deref().map(str::trim) == Some("transparent");
    let text = render_result_text(
        &model.id,
        mode,
        &saved_entries,
        ctx.accepts_image,
        output_path.is_some() || ctx.read_only(),
        transparent_ignored,
    );
    let structured = json!({
        "model": model.id,
        "mode": mode,
        "images": saved_entries.iter().map(|entry| {
            json!({
                "target": entry.target,
                "uri": entry.uri,
                "path": entry.path,
                "width": entry.width,
                "height": entry.height,
                "mime_type": entry.mime_type,
                "bytes": entry.bytes,
                "revised_prompt": entry.revised_prompt,
            })
        }).collect::<Vec<_>>(),
        "thought_text": response.thought_text,
    });

    let mut outcome = ToolOutcome::success(ToolOutput::Verbatim(text));
    outcome.structured_content = Some(structured);
    outcome.images = preview_images;
    Ok(outcome)
}

struct SavedImageRecord {
    target: String,
    uri: Option<String>,
    path: String,
    width: Option<u32>,
    height: Option<u32>,
    mime_type: &'static str,
    bytes: usize,
    revised_prompt: Option<String>,
}

fn render_result_text(
    model_id: &str,
    mode: &str,
    entries: &[SavedImageRecord],
    accepts_image: bool,
    omit_workspace_hint: bool,
    transparent_ignored: bool,
) -> String {
    use std::fmt::Write;
    let noun = if entries.len() == 1 {
        "image"
    } else {
        "images"
    };
    let mut out = format!("Generated {} {noun} ({model_id}, {mode}):\n", entries.len());
    for entry in entries {
        let size = format_bytes(entry.bytes);
        match (entry.width, entry.height) {
            (Some(w), Some(h)) => {
                let _ = writeln!(
                    out,
                    "- {} ({w}x{h}, {}, {size})",
                    entry.target, entry.mime_type
                );
            }
            _ => {
                let _ = writeln!(out, "- {} ({}, {size})", entry.target, entry.mime_type);
            }
        }
        if let Some(revised) = entry
            .revised_prompt
            .as_deref()
            .map(collapse_single_line)
            .filter(|s| !s.is_empty())
        {
            let _ = writeln!(out, "  revised_prompt: {revised}");
        }
    }
    if transparent_ignored {
        out.push_str(
            "Note: Gemini protocol ignores background=\"transparent\"; the output is opaque unless post-processed.\n",
        );
    }
    if !accepts_image {
        out.push_str(
            "Note: current model does not support image input; generated images are saved above.\n",
        );
    }
    if omit_workspace_hint {
        out.push_str(
            "The generated image is already displayed to the user; do not repeat it as a Markdown image unless embedding it in a document.",
        );
    } else {
        out.push_str(
            "The generated image is already displayed to the user; do not repeat it as a Markdown image. If this asset belongs in the project workspace, copy it or re-run with output_path.",
        );
    }
    out
}

fn collapse_single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn resolve_target_model(
    config: &crate::config::ResolvedConfig,
    override_selector: Option<&str>,
) -> Result<ResolvedModel, ToolError> {
    if let Some(selector) = override_selector.map(str::trim).filter(|s| !s.is_empty()) {
        return config.resolve_image_model(selector).map_err(|error| {
            ToolError::new("E_BAD_PAYLOAD", error.detail())
                .with_hint("Use an enabled image_gen model listed in tool://image_gen.")
        });
    }
    config.image_gen_model().ok_or_else(|| {
        ToolError::new(
            "E_TOOL_DISABLED",
            "image_gen is disabled; configure models.roles.image_gen with an enabled image generation model.",
        )
    })
}

fn build_params(
    protocol: Protocol,
    aspect_ratio: Option<&str>,
    quality: Option<&str>,
    background: Option<&str>,
    n: Option<u8>,
    output_path: Option<&str>,
) -> Result<ImageGenParams, ToolError> {
    let mut params = ImageGenParams::default();
    if let Some(n) = n
        && n > 1
    {
        params.n = Some(n);
    }
    if let Some(ratio) = aspect_ratio.map(str::trim).filter(|s| !s.is_empty()) {
        match ratio {
            "auto" => {}
            "1:1" | "16:9" | "9:16" | "4:3" | "3:4" | "3:2" | "2:3" => {
                if protocol == Protocol::GeminiGenerateContent {
                    params.aspect_ratio = Some(ratio.to_owned());
                } else {
                    params.size = Some(openai_size_for_ratio(ratio).to_owned());
                }
            }
            other => {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    format!("unsupported aspect_ratio `{other}`"),
                ));
            }
        }
    }
    if let Some(q) = quality.map(str::trim).filter(|s| !s.is_empty()) {
        match q {
            "auto" => {}
            "low" | "medium" | "high" => {
                if protocol == Protocol::GeminiGenerateContent {
                    if q == "high" {
                        params.image_size = Some("2K".to_owned());
                    }
                } else {
                    params.quality = Some(q.to_owned());
                }
            }
            other => {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    format!("unsupported quality `{other}`"),
                ));
            }
        }
    }
    if let Some(bg) = background.map(str::trim).filter(|s| !s.is_empty()) {
        match bg {
            "auto" => {}
            "opaque" | "transparent" => {
                if protocol != Protocol::GeminiGenerateContent {
                    params.background = Some(bg.to_owned());
                    if bg == "transparent" {
                        params.output_format = Some("png".to_owned());
                    }
                }
            }
            other => {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    format!("unsupported background `{other}`"),
                ));
            }
        }
    }
    // 指定工作区输出格式时尽量让 OpenAI 协议上游直接输出对应格式，减少扩展名不一致。
    if protocol != Protocol::GeminiGenerateContent
        && params.output_format.is_none()
        && let Some(target) = output_path
        && let Some(ext) = Path::new(target)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
    {
        match ext.as_str() {
            "png" => params.output_format = Some("png".to_owned()),
            "jpg" | "jpeg" => params.output_format = Some("jpeg".to_owned()),
            "webp" => params.output_format = Some("webp".to_owned()),
            _ => {}
        }
    }
    Ok(params)
}

fn openai_size_for_ratio(ratio: &str) -> &'static str {
    match ratio {
        "1:1" => "1024x1024",
        "16:9" | "3:2" | "4:3" => "1536x1024",
        "9:16" | "2:3" | "3:4" => "1024x1536",
        _ => "auto",
    }
}

async fn load_reference_images(
    ctx: &ToolCtx,
    refs: Option<&[String]>,
) -> Result<Vec<ImageInputFile>, ToolError> {
    let Some(refs) = refs else {
        return Ok(Vec::new());
    };
    if refs.len() > MAX_REFERENCE_IMAGES {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!("reference_images accepts at most {MAX_REFERENCE_IMAGES} entries"),
        ));
    }
    let mut loaded = Vec::with_capacity(refs.len());
    for (idx, raw) in refs.iter().enumerate() {
        let token = raw.trim();
        if token.is_empty() {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "reference_images entries must not be empty",
            ));
        }
        if let Some(num) = parse_user_image_index(token) {
            let input = load_user_history_image(ctx, num).await?;
            loaded.push(input);
        } else if let Some(num) = parse_recent_image_index(token) {
            let input = load_recent_history_image(ctx, num).await?;
            loaded.push(input);
        } else if is_resource_uri(token) {
            let resolved = ResourceRouter::resolve_read(ctx, token)
                .await
                .map_err(|error| ToolError::new(error.code, error.message))?
                .ok_or_else(|| {
                    ToolError::new("E_NOT_FOUND", format!("resource `{token}` not found"))
                })?;
            let ResourceBacking::File(path) = resolved.backing else {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    format!("reference `{token}` is not an image file"),
                ));
            };
            loaded.push(read_image_file(&path, idx + 1).await?);
        } else {
            let path = resolve_local_path(&ctx.cwd, token);
            if !is_in_session_uploads(&ctx.paths, &path) {
                ensure_path_access(ctx, &path.to_string_lossy(), Access::Read)?;
            } else if ctx.sandbox_policy().denies_read(&path) {
                return Err(ToolError::new(
                    "E_SANDBOX_DENIED",
                    format!(
                        "read access to {} is denied by sandbox policy",
                        path.display()
                    ),
                ));
            }
            loaded.push(read_image_file(&path, idx + 1).await?);
        }
    }
    Ok(loaded)
}

fn parse_user_image_index(token: &str) -> Option<usize> {
    let rest = token.strip_prefix('#')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = rest.parse().ok()?;
    (idx >= 1).then_some(idx)
}

fn parse_recent_image_index(token: &str) -> Option<usize> {
    let rest = token.strip_prefix("recent:")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = rest.parse().ok()?;
    (1..=MAX_RECENT_IMAGE_INDEX).contains(&idx).then_some(idx)
}

async fn load_user_history_image(
    ctx: &ToolCtx,
    one_based: usize,
) -> Result<ImageInputFile, ToolError> {
    let (message, part) = {
        let state = ctx.state.lock().await;
        let Some(&(index, part)) = state.user_images.get(one_based - 1) else {
            return Err(ToolError::new(
                "E_NOT_FOUND",
                format!("user image `#{one_based}` was not found in this session"),
            ));
        };
        (state.transcript[index].message.clone(), part)
    };
    // 只在锁外解码命中的那一条冷历史，不依赖当前模型上下文的保留范围。
    message.content.with_parts(|parts| {
        let ContentPart::Image { source, .. } = &parts[part] else {
            unreachable!("会话图片索引必须指向图片块")
        };
        image_source_to_input(source, &format!("user-image-{one_based}"))
    })
}

async fn load_recent_history_image(
    ctx: &ToolCtx,
    one_based: usize,
) -> Result<ImageInputFile, ToolError> {
    let source = {
        let state = ctx.state.lock().await;
        let messages = crate::compact::replay::model_messages(&state, None, None);
        let mut seen = 0usize;
        let mut found = None;
        'outer: for message in messages.iter().rev() {
            for part in message.content.iter().rev() {
                match part {
                    ContentPart::Image { source, .. } => {
                        seen += 1;
                        if seen == one_based {
                            found = Some(source.clone());
                            break 'outer;
                        }
                    }
                    ContentPart::ToolResult(result) => {
                        for image in result.images.iter().rev() {
                            seen += 1;
                            if seen == one_based {
                                found = Some(image.clone());
                                break 'outer;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        found
    };
    let Some(source) = source else {
        return Err(ToolError::new(
            "E_NOT_FOUND",
            format!("conversation image `recent:{one_based}` is unavailable in active history"),
        ));
    };
    image_source_to_input(&source, &format!("recent-image-{one_based}"))
}

fn image_source_to_input(source: &ImageSource, stem: &str) -> Result<ImageInputFile, ToolError> {
    match source {
        ImageSource::Base64 { media_type, data } => {
            let compact: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(compact.as_bytes())
                .map_err(|error| {
                    ToolError::new(
                        "E_BAD_PAYLOAD",
                        format!("invalid inline image base64: {error}"),
                    )
                })?;
            let info = inspect_image_bytes(&bytes, Some(media_type));
            Ok(ImageInputFile {
                filename: format!("{stem}.{}", info.extension),
                mime_type: info.mime_type.to_owned(),
                bytes,
            })
        }
        ImageSource::Url(_) => Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "remote URL images cannot be referenced directly; save or attach the image locally",
        )),
    }
}

async fn read_image_file(path: &Path, idx: usize) -> Result<ImageInputFile, ToolError> {
    let meta = tokio::fs::metadata(path).await.map_err(|error| {
        ToolError::new(
            "E_NOT_FOUND",
            format!("reference image `{}` not found: {error}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!("reference image `{}` is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_REF_IMAGE_BYTES {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!(
                "reference image `{}` exceeds the 20 MiB limit",
                path.display()
            ),
        ));
    }
    let file = tokio::fs::File::open(path).await.map_err(|error| {
        ToolError::new(
            "E_IO",
            format!(
                "failed to open reference image `{}`: {error}",
                path.display()
            ),
        )
    })?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_REF_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| {
            ToolError::new(
                "E_IO",
                format!(
                    "failed to read reference image `{}`: {error}",
                    path.display()
                ),
            )
        })?;
    if bytes.len() as u64 > MAX_REF_IMAGE_BYTES {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!(
                "reference image `{}` exceeds the 20 MiB limit",
                path.display()
            ),
        ));
    }
    validate_image_bytes(&bytes).map_err(|error| {
        ToolError::new(
            "E_BAD_PAYLOAD",
            format!(
                "reference image `{}` is not a valid image: {error}",
                path.display()
            ),
        )
    })?;
    let info = inspect_image_bytes(&bytes, None);
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("ref-{idx}.{}", info.extension));
    Ok(ImageInputFile {
        filename,
        mime_type: info.mime_type.to_owned(),
        bytes,
    })
}

fn resolve_local_path(cwd: &Path, raw: &str) -> PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        normalized(&expanded)
    } else {
        normalized(&cwd.join(expanded))
    }
}

fn is_in_session_uploads(paths: &crate::session::store::SessionPaths, candidate: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(candidate) else {
        return false;
    };
    let own = paths.uploads();
    let root = paths.root_sidecar().join("uploads");
    [own, root].into_iter().any(|dir| {
        std::fs::canonicalize(&dir)
            .ok()
            .is_some_and(|base| canonical.starts_with(&base))
    })
}

fn build_workspace_output_path(
    cwd: &Path,
    target: &str,
    index: usize,
    total: usize,
    detected_ext: &str,
) -> Result<PathBuf, ToolError> {
    let base = resolve_local_path(cwd, target);
    let parent = base.parent().ok_or_else(|| {
        ToolError::new(
            "E_BAD_PAYLOAD",
            format!("output_path `{target}` has no parent directory"),
        )
    })?;
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::new(
                "E_BAD_PAYLOAD",
                format!("output_path `{target}` must include a filename"),
            )
        })?;
    let requested_ext = base
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let ext = match requested_ext.as_deref() {
        Some("png") if detected_ext == "png" => "png",
        Some("jpg" | "jpeg") if detected_ext == "jpg" => requested_ext.as_deref().unwrap_or("jpg"),
        Some("webp") if detected_ext == "webp" => "webp",
        Some("gif") if detected_ext == "gif" => "gif",
        // 省略扩展名或上游返回了与请求扩展名不符的实际格式时，按真实格式保存，避免坏图/打不开。
        _ => detected_ext,
    };
    let filename = if total > 1 {
        format!("{stem}-{}.{ext}", index + 1)
    } else {
        format!("{stem}.{ext}")
    };
    Ok(parent.join(filename))
}

fn workspace_display_path(cwd: &Path, path: &Path) -> String {
    let canon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon_path
        .strip_prefix(&canon_cwd)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().into_owned())
}

async fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let parent = dest
        .parent()
        .ok_or_else(|| ToolError::new("E_IO", "invalid target path"))?;
    tokio::fs::create_dir_all(parent).await.map_err(|error| {
        ToolError::new(
            "E_IO",
            format!("failed to create directory `{}`: {error}", parent.display()),
        )
    })?;
    let tmp = parent.join(format!(".image-gen-{}.tmp", crate::ids::entry_id()));
    let write_res = tokio::fs::write(&tmp, bytes).await;
    if let Err(error) = write_res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(ToolError::new(
            "E_IO",
            format!("failed to write `{}`: {error}", dest.display()),
        ));
    }
    if let Err(error) = tokio::fs::rename(&tmp, dest).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(ToolError::new(
            "E_IO",
            format!("failed to commit `{}`: {error}", dest.display()),
        ));
    }
    Ok(())
}

fn prompt_slug(prompt: &str) -> String {
    let mut slug = String::with_capacity(32);
    let mut prev_dash = false;
    for ch in prompt.chars() {
        if slug.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "image".to_owned()
    } else {
        slug
    }
}

fn map_image_gen_error(error: ImageGenError) -> ToolError {
    match error {
        ImageGenError::Upstream(api) => {
            let status = api
                .status
                .map_or_else(String::new, |s| format!("HTTP {s}: "));
            let detail = api.message.trim();
            ToolError::new(
                "E_IMAGE_GEN",
                format!("image generation failed ({status}{detail})"),
            )
        }
        ImageGenError::Transport(msg) => ToolError::new(
            "E_IMAGE_GEN",
            format!("image generation transport error: {msg}"),
        ),
        ImageGenError::Decode(msg) => ToolError::new(
            "E_IMAGE_GEN",
            format!("image generation decode error: {msg}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use crate::service::mode::Mode;
    use crate::tools::{ToolRegistry, ToolScope};
    use moc_protocol::{SessionEngine, SessionPermission};
    use std::sync::Arc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// 最小有效 1x1 红色 PNG。
    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    fn make_boot(dir: &tempfile::TempDir, toml: &str) -> crate::CoreConfig {
        let home = dir.path().join("home");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(home.join("config.toml"), toml).unwrap();
        crate::CoreConfig {
            home,
            cwd,
            ..Default::default()
        }
    }

    #[test]
    fn role_defaults_to_none_validates_image_flag_and_gates_tool_and_skill() {
        let dir = tempfile::tempdir().unwrap();
        let base_providers = r#"
[providers.p]
api = "openai_chat"
base_url = "https://example.invalid/v1"
api_key = "k"
[providers.p.models.chat]
input = ["text", "image"]
[providers.p.models.img]
image_gen = true
"#;

        // 1. 默认 none：即使配了生图模型也不自动启用，工具与内置 skill 均隐藏。
        let boot_none = make_boot(&dir, base_providers);
        let cfg_none = ResolvedConfig::load(&boot_none).unwrap();
        assert_eq!(cfg_none.roles.image_gen, "none");
        assert!(!cfg_none.image_gen_enabled());
        let registry = ToolRegistry::new();
        let manager =
            moc_mcp::McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new());
        let catalog = registry
            .catalog(
                &manager.snapshot_now(),
                Arc::clone(&manager),
                vec![],
                ToolScope::top(),
            )
            .unwrap();
        assert!(
            !catalog
                .visible(SessionEngine::Ptc, Mode::Default, true, &cfg_none)
                .any(|t| t.name() == "image_gen")
        );
        let core_none = crate::Core::new(boot_none).unwrap();
        let flags = core_none.inner.builtin_skill_flags_for_caps(
            &crate::service::operation::ClientCapabilitySnapshot::default(),
            false,
        );
        let skills_none = core_none
            .inner
            .session_skills(&cfg_none.cwd, flags)
            .unwrap();
        assert!(
            skills_none
                .get(crate::skills::builtin::IMAGE_GEN_NAME)
                .is_none()
        );

        // 2. 指向普通对话模型：配置校验必须拒绝。
        let boot_bad = make_boot(
            &dir,
            &format!("[models.roles]\nimage_gen = 'p/chat'\n{base_providers}"),
        );
        assert!(ResolvedConfig::load(&boot_bad).is_err());

        // 3. 显式指向生图模型：工具、tool://image_gen 与内置 image-gen skill 均启用。
        let boot_ok = make_boot(
            &dir,
            &format!("[models.roles]\nimage_gen = 'p/img'\n{base_providers}"),
        );
        let cfg_ok = ResolvedConfig::load(&boot_ok).unwrap();
        assert!(cfg_ok.image_gen_enabled());
        assert_eq!(cfg_ok.image_gen_model().unwrap().id, "p/img");
        for mode in [Mode::Default, Mode::Ask, Mode::Plan] {
            assert!(
                catalog
                    .visible(SessionEngine::Standard, mode, true, &cfg_ok)
                    .any(|t| t.name() == "image_gen"),
                "image_gen 应在 {mode:?} 可见"
            );
        }
        let doc = crate::tools::documentation::ToolDocumentation {
            catalog: Arc::new(catalog),
            config: Arc::new(cfg_ok.clone()),
            engine: SessionEngine::Ptc,
            mode: Mode::Default,
            ask_supported: true,
        };
        let doc_text = doc
            .read("tool://image_gen")
            .expect("应返回 tool://image_gen 文档");
        assert!(doc_text.contains("p/img"));
        assert!(doc_text.contains("OpenAI-compatible Images protocol"));
        let core_ok = crate::Core::new(boot_ok).unwrap();
        let skills_ok = core_ok.inner.session_skills(&cfg_ok.cwd, flags).unwrap();
        let meta = skills_ok
            .get(crate::skills::builtin::IMAGE_GEN_NAME)
            .expect("应注入内置 image-gen skill");
        assert!(meta.base_dir.join("SKILL.md").is_file());
        assert!(meta.base_dir.join("references/prompting.md").is_file());
        assert!(meta.base_dir.join("references/sample-prompts.md").is_file());
        let rendered_skill = crate::skills::tool::render_for_invocation(
            &skills_ok,
            crate::skills::builtin::IMAGE_GEN_NAME,
            &mut std::collections::HashSet::new(),
        )
        .expect("应成功渲染 image-gen skill 正文与附属资源");
        assert!(rendered_skill.contains("skill://image-gen/references/"));
        assert!(rendered_skill.contains("skill://image-gen/references/prompting.md"));
        assert!(rendered_skill.contains("skill://image-gen/references/sample-prompts.md"));

        // 验证 skill://image-gen/references/*.md 可通过资源路由器直接读取。
        let paths = crate::session::store::SessionPaths::new(
            dir.path().join("sess/transcript.jsonl"),
            dir.path().join("sess/sidecar"),
        );
        let sessions = crate::session::SessionTable::new(dir.path().join("sessions"), false);
        let rctx = crate::resources::ResourceContext {
            session_id: "ses_test",
            cwd: &cfg_ok.cwd,
            paths: &paths,
            skills: &skills_ok,
            sessions: &sessions,
            tools: None,
        };
        for uri in [
            "skill://image-gen/references/prompting.md",
            "skill://image-gen/references/sample-prompts.md",
        ] {
            let resolved = crate::resources::ResourceRouter::resolve(&rctx, uri)
                .expect("skill 参考文件 URI 应可解析");
            let ResourceBacking::File(path) = resolved.backing else {
                panic!("预期解析到磁盘文件");
            };
            assert!(path.is_file(), "{uri} 应物化到磁盘");
        }
    }

    #[test]
    fn gemini_protocol_doc_and_transparent_note_surface_capability_limits() {
        let dir = tempfile::tempdir().unwrap();
        let boot = make_boot(
            &dir,
            r#"
[models.roles]
image_gen = "gem/nano-banana"

[providers.gem]
api = "gemini_generate_content"
base_url = "https://example.invalid/v1beta"
api_key = "k"
[providers.gem.models.nano-banana]
image_gen = true

[providers.oa]
api = "openai_chat"
base_url = "https://example.invalid/v1"
api_key = "k"
[providers.oa.models.chat]
[providers.oa.models.gpt-image]
image_gen = true
"#,
        );
        let cfg = ResolvedConfig::load(&boot).unwrap();
        let registry = ToolRegistry::new();
        let manager =
            moc_mcp::McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new());
        let catalog = registry
            .catalog(
                &manager.snapshot_now(),
                Arc::clone(&manager),
                vec![],
                ToolScope::top(),
            )
            .unwrap();
        let doc = crate::tools::documentation::ToolDocumentation {
            catalog: Arc::new(catalog),
            config: Arc::new(cfg),
            engine: SessionEngine::Ptc,
            mode: Mode::Default,
            ask_supported: true,
        };
        let doc_text = doc.read("tool://image_gen").unwrap();
        assert!(doc_text.contains("Gemini native protocol"));
        assert!(doc_text.contains("background=\"transparent\" is ignored"));
        assert!(doc_text.contains("`gem/nano-banana` (gemini)"));
        assert!(doc_text.contains("`oa/gpt-image` (openai)"));

        let record = SavedImageRecord {
            target: "artifact://images/test.png".into(),
            uri: Some("artifact://images/test.png".into()),
            path: "/tmp/test.png".into(),
            width: Some(1024),
            height: Some(1024),
            mime_type: "image/png",
            bytes: 4096,
            revised_prompt: None,
        };
        let with_note =
            render_result_text("gem/nano-banana", "generate", &[record], true, false, true);
        assert!(with_note.contains("Gemini protocol ignores background=\"transparent\""));
    }

    #[tokio::test]
    async fn generate_and_edit_across_openai_and_gemini_respect_modes_and_multimodal_caps() {
        let server = MockServer::builder().start().await;
        let tiny_b64 = base64::engine::general_purpose::STANDARD.encode(TINY_PNG);

        Mock::given(method("POST"))
            .and(path("/v1/images/generations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "b64_json": tiny_b64,
                    "revised_prompt": "A crisp studio ceramic mug"
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/gemini/v1beta/models/nano-banana:generateContent"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "thought": true, "inlineData": { "mimeType": "image/png", "data": tiny_b64 } },
                            { "text": "Edited mug in warm sunset lighting" },
                            { "inlineData": { "mimeType": "image/png", "data": tiny_b64 } }
                        ]
                    }
                }]
            })))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            r#"
[sandbox]
# 测试工作区和越界目标都位于临时目录，不能把父目录共享给工具。
share_host_tmp = false
[models.roles]
image_gen = "oa/gpt-img"

[providers.oa]
api = "openai_chat"
base_url = "{url}/v1"
api_key = "k"
retry = {{ max_attempts = 1 }}
[providers.oa.models.chat]
input = ["text", "image"]
[providers.oa.models.gpt-img]
image_gen = true

[providers.gem]
api = "gemini_generate_content"
base_url = "{url}/gemini/v1beta"
api_key = "k"
retry = {{ max_attempts = 1 }}
[providers.gem.models.nano-banana]
image_gen = true
"#,
            url = server.uri()
        );
        let boot = make_boot(&dir, &toml);
        let cwd = boot.cwd.clone();
        let core = crate::Core::new(boot).unwrap();
        let config = core.inner.config();
        let info = core
            .inner
            .sessions
            .create(
                &cwd,
                "oa/chat",
                SessionEngine::Ptc,
                SessionPermission::WorkspaceOnly,
                None,
                crate::session::entries::SessionOrigin::default(),
                false,
            )
            .await
            .unwrap();
        let record = core.inner.sessions.get(&info.id).await.unwrap();
        core.inner
            .sessions
            .ensure_write_lease(&info.id, &record, "test")
            .await
            .unwrap();
        // 往会话历史塞一张用户粘贴图，验证 `#1` 引用解析。
        core.inner
            .sessions
            .append_user_input(
                &info.id,
                moc_llm::Message {
                    role: moc_llm::Role::User,
                    content: vec![
                        ContentPart::Text("edit this".into()),
                        ContentPart::Image {
                            source: ImageSource::Base64 {
                                media_type: "image/png".into(),
                                data: tiny_b64.clone(),
                            },
                            detail: None,
                        },
                    ]
                    .into(),
                },
                crate::session::entries::UserInput::Manual,
            )
            .await
            .unwrap();

        let runtime = core.inner.runtime(&info.id).await;
        let cancel = tokio_util::sync::CancellationToken::new();
        let manager = moc_mcp::McpManager::new(Vec::new(), cancel.child_token());
        let catalog = Arc::new(
            core.inner
                .tools
                .catalog(
                    &manager.snapshot_now(),
                    Arc::clone(&manager),
                    vec![],
                    ToolScope::top(),
                )
                .unwrap(),
        );
        let plugins = core.inner.project_plugins(&cwd).await.unwrap();
        let epoch = core.inner.sessions.permission(&info.id).await.unwrap();
        let base_ctx = ToolCtx {
            session_id: info.id.clone(),
            prompt_id: "p_1".into(),
            cwd: cwd.clone(),
            paths: record.paths.clone(),
            config: Arc::clone(&config),
            state: Arc::clone(&record.state),
            anchors: Arc::clone(&runtime.anchors),
            op: crate::service::operation::OperationContext::new(
                "op_test".into(),
                info.id.clone(),
                cancel.clone(),
                crate::service::operation::ClientCapabilitySnapshot::default(),
                core.inner.session_hub(&info.id),
            ),
            sessions: Arc::clone(&core.inner.sessions),
            core: Arc::clone(&core.inner),
            catalog,
            engine: SessionEngine::Ptc,
            mode: Mode::Plan,
            permission: SessionPermission::WorkspaceOnly,
            allow_agents: false,
            subagent: false,
            user_initiated: true,
            goal_round: None,
            nested: false,
            delivery: None,
            cancel: cancel.clone(),
            guard: crate::service::prompt::guard::PromptGuard::new(cancel.child_token(), None),
            jobs: Arc::clone(&runtime.jobs),
            execution_started: Arc::default(),
            replay_dispatch: None,
            mcp: manager,
            skills: Arc::new(crate::skills::SkillIndex::default()),
            plugins,
            model: "oa/chat".into(),
            accepts_image: true,
            tool_call_id: "call_1".into(),
            tool_owner: None,
            resume_wait: None,
            bash_attempt: Default::default(),
            loaded_skills: Arc::clone(&runtime.loaded_skills),
            sandbox_support: crate::sandbox::SandboxSupport::full_only(),
            sandbox_grants: runtime.sandbox_grants(&epoch),
            permission_epoch: epoch,
            call_grants: crate::sandbox::SandboxGrants::default(),
            approval: None,
            sandbox_scratch: runtime.sandbox_scratch.clone(),
            turbo: None,
        };

        // 最新消息里的 URL 不可直接用于生图，不能盖掉先前的 #1。
        core.inner
            .sessions
            .append_user_input(
                &info.id,
                moc_llm::Message {
                    role: moc_llm::Role::User,
                    content: vec![ContentPart::Image {
                        source: ImageSource::Url("https://example.invalid/second.png".into()),
                        detail: None,
                    }]
                    .into(),
                },
                crate::session::entries::UserInput::Manual,
            )
            .await
            .unwrap();
        assert_eq!(
            load_user_history_image(&base_ctx, 2)
                .await
                .unwrap_err()
                .code,
            "E_BAD_PAYLOAD"
        );
        assert_eq!(
            load_user_history_image(&base_ctx, 3)
                .await
                .unwrap_err()
                .code,
            "E_NOT_FOUND"
        );

        // 1. Plan 只读模式下：省略 output_path 应正常生成到 artifact://images/，并带回预览图。
        let outcome = ImageGenTool
            .run(
                &base_ctx,
                json!({ "prompt": "minimal ceramic coffee mug", "aspect_ratio": "16:9" }),
            )
            .await
            .expect("Plan 模式应允许写入 artifact://images/");
        assert!(!outcome.is_error);
        assert_eq!(outcome.images.len(), 1, "多模态主模型应收到预览图");
        let structured = outcome.structured_content.as_ref().unwrap();
        let artifact_uri = structured["images"][0]["uri"]
            .as_str()
            .expect("应返回 artifact://images/ URI")
            .to_owned();
        assert!(artifact_uri.starts_with("artifact://images/"));
        assert_eq!(structured["images"][0]["width"], 1);
        assert_eq!(structured["images"][0]["height"], 1);

        // 2. Plan 只读模式下：指定 output_path 写工作区必须拒绝。
        let err = ImageGenTool
            .run(
                &base_ctx,
                json!({ "prompt": "mug", "output_path": "assets/mug.png" }),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "E_MODE");

        // 3. Default 模式 + 纯文本主模型 + Gemini 覆写 + 混合参考图（artifact:// + #1）写入工作区。
        let mut edit_ctx = base_ctx.clone();
        edit_ctx.mode = Mode::Default;
        edit_ctx.accepts_image = false;
        let edit_outcome = ImageGenTool
            .run(
                &edit_ctx,
                json!({
                    "prompt": "warm sunset background",
                    "reference_images": [artifact_uri, "#1"],
                    "model": "gem/nano-banana",
                    "output_path": "assets/mug-v2.png"
                }),
            )
            .await
            .expect("编辑并写工作区应成功");
        assert!(
            edit_outcome.images.is_empty(),
            "纯文本主模型不得携带 ToolOutcome.images"
        );
        assert!(config.cwd.join("assets/mug-v2.png").is_file());
        let edit_json = edit_outcome.structured_content.unwrap();
        assert_eq!(edit_json["mode"], "edit");
        assert_eq!(
            edit_json["images"].as_array().unwrap().len(),
            1,
            "应忽略 thought_images 草图"
        );
        assert_eq!(edit_json["images"][0]["target"], "assets/mug-v2.png");

        // 4. WorkspaceOnly 下拒绝写入工作区外路径。
        let outside = dir.path().join("escape.png");
        let escape_err = ImageGenTool
            .run(
                &edit_ctx,
                json!({
                    "prompt": "escape",
                    "output_path": outside.to_string_lossy()
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(escape_err.code, "E_SANDBOX_DENIED");
        assert!(!outside.exists());
    }
}
