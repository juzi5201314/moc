//! 所有入口共用的发送前图片预处理；仅改请求副本，原始会话保留高清图片。
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Mutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use moc_i18n::t;
use sha2::{Digest, Sha256};

use crate::codec::{self, EncodedRequest};
use crate::{ChatRequest, ContentPart, ImageSource, LlmConfig, LlmError, Role};

#[cfg(test)]
mod tests;

pub(crate) const DEFAULT_MAX_REQUEST_BYTES: usize = 50 * 1024 * 1024;
const MAX_REQUEST_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 500 * 1024;
// 总像素限制保留长截图的短边；不能只把长边一律缩到 1568px。
const MAX_PIXELS: u32 = 1568 * 1568;
const MAX_DIMENSION: u32 = 8192;
const MAX_INPUT_BYTES: usize = 20 * 1024 * 1024;
const MAX_INPUT_PIXELS: u64 = 64_000_000;

/// 只存体积与计数，不包含图片、提示词或鉴权信息。
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestDiagnostics {
    pub body_bytes: usize,
    pub images: usize,
    pub history_images: usize,
    pub remote_images: usize,
    /// 内联图片在处理前/后的 Base64 字节数，按出现次数统计。
    pub original_image_bytes: usize,
    pub image_bytes: usize,
    pub max_request_bytes: usize,
    pub elapsed_ms: u64,
}

fn format_bytes(bytes: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    if bytes >= MIB {
        if bytes.is_multiple_of(MIB) {
            format!("{} MiB", bytes / MIB)
        } else {
            format!("{:.1} MiB", bytes as f64 / MIB as f64)
        }
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

impl std::fmt::Display for RequestDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            t!(
                "llm.img.diag_body",
                body = format_bytes(self.body_bytes),
                limit = format_bytes(self.max_request_bytes),
            )
        )?;
        // 仅在请求确实含图片时输出图片维度，避免无图请求刷屏零值诊断。
        if self.images > 0 {
            if self.history_images > 0 {
                write!(
                    f,
                    "{}",
                    t!(
                        "llm.img.diag_images_history",
                        images = self.images,
                        history = self.history_images,
                    )
                )?;
            } else {
                write!(f, "{}", t!("llm.img.diag_images", images = self.images))?;
            }
            if self.image_bytes > 0 {
                if self.original_image_bytes != self.image_bytes {
                    write!(
                        f,
                        " (Base64 {} → {})",
                        format_bytes(self.original_image_bytes),
                        format_bytes(self.image_bytes),
                    )?;
                } else {
                    write!(f, " (Base64 {})", format_bytes(self.image_bytes))?;
                }
            }
        }
        if self.remote_images > 0 {
            write!(
                f,
                "{}",
                t!("llm.img.remote_note", count = self.remote_images)
            )?;
        }
        if self.elapsed_ms > 0 {
            write!(
                f,
                "{}",
                t!(
                    "llm.img.diag_wait",
                    wait = format!("{:.1}", self.elapsed_ms as f64 / 1000.0)
                )
            )?;
        }
        Ok(())
    }
}

/// 缓存 key = (采样指纹, 全量校验和)。
/// 指纹只采样首/中/尾各 4 KiB 加上总长度，负责快速分桶；
/// 每次请求都会对历史里全部内联图片算 key，对完整 base64 做 SHA-256
/// 意味着每轮重扫几十 MB。但同长度图片只改未采样区域时指纹不变，
/// 因此再加一层覆盖全部字节的折叠校验和（加法折叠，速度接近内存带宽），
/// 保证真实编辑必然 miss，不会把旧图发给模型。
const FINGERPRINT_SAMPLE: usize = 4 * 1024;
const MAX_CACHE_BYTES: usize = 24 * 1024 * 1024;

fn checksum(data: &str) -> u64 {
    let (words, remainder) = data.as_bytes().as_chunks::<8>();
    let mut sum = 0u64;
    for word in words {
        sum = sum.wrapping_add(u64::from_le_bytes(*word));
    }
    let mut tail = [0u8; 8];
    tail[..remainder.len()].copy_from_slice(remainder);
    sum.wrapping_add(u64::from_le_bytes(tail))
}

fn fingerprint(data: &str) -> [u8; 32] {
    let bytes = data.as_bytes();
    let mut hasher = Sha256::new();
    hasher.update(bytes.len().to_le_bytes());
    if bytes.len() <= FINGERPRINT_SAMPLE * 3 {
        hasher.update(bytes);
    } else {
        let mid = bytes.len() / 2;
        hasher.update(&bytes[..FINGERPRINT_SAMPLE]);
        hasher.update(&bytes[mid - FINGERPRINT_SAMPLE / 2..mid + FINGERPRINT_SAMPLE / 2]);
        hasher.update(&bytes[bytes.len() - FINGERPRINT_SAMPLE..]);
    }
    hasher.finalize().into()
}

/// 一个压缩变体覆盖 `[decoded, limit]` 的请求预算区间：
/// 产出预算不小于当前预算、且解码体积不大于当前预算时可直接复用。
/// 预算随会话增长逐轮微缩，旧变体的区间仍能命中，避免每轮全量重压缩。
#[derive(Debug)]
struct Variant {
    /// 产出时的解码字节预算。
    limit: usize,
    /// 压缩结果的解码字节数；`budget`/`cap` 均为解码字节口径。
    decoded: usize,
    source: ImageSource,
}

/// 每条指纹至多保留的变体数，超出时淘汰预算区间最低（质量最差）的。
const MAX_VARIANTS: usize = 8;
/// 超过 10 分钟未命中的压缩图片缓存条目在空闲维护时主动释放。
const IMAGE_CACHE_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(600);

#[derive(Debug)]
struct CacheEntry {
    variants: Vec<Variant>,
    used: u64,
    last_used: std::time::Instant,
}

impl CacheEntry {
    fn new(now: std::time::Instant) -> Self {
        Self {
            variants: Vec::new(),
            used: 0,
            last_used: now,
        }
    }
}

#[derive(Debug, Default)]
struct CacheState {
    entries: HashMap<([u8; 32], u64), CacheEntry>,
    bytes: usize,
    clock: u64,
}

/// 按内容指纹缓存压缩变体，合计 24 MiB 上界，淘汰最久未用的整项。
#[derive(Debug, Default)]
pub(crate) struct ImageCache(Mutex<CacheState>);

/// 缓存命中判定与体积上界统一用解码字节估算（base64 长度 × 3/4）。
fn decoded_len(source: &ImageSource) -> usize {
    inline_len(source) / 4 * 3
}

impl ImageCache {
    /// 回收长时间未命中的缓存条目，释放图片 base64 堆内存。
    pub(crate) fn trim_idle(&self) {
        let mut cache = self.0.lock().expect("图片缓存");
        let now = std::time::Instant::now();
        let mut freed = 0usize;
        cache.entries.retain(|_, entry| {
            if now.saturating_duration_since(entry.last_used) >= IMAGE_CACHE_IDLE_TTL {
                freed = freed.saturating_add(
                    entry
                        .variants
                        .iter()
                        .map(|v| inline_len(&v.source))
                        .sum::<usize>(),
                );
                false
            } else {
                true
            }
        });
        cache.bytes = cache.bytes.saturating_sub(freed);
        if cache.entries.is_empty() {
            cache.bytes = 0;
            cache.entries.shrink_to_fit();
        }
    }

    fn normalize(&self, source: &ImageSource, budget: usize) -> Result<ImageSource, LlmError> {
        let Some((_, data)) = inline(source)? else {
            return Ok(source.clone());
        };
        let key = (fingerprint(data), checksum(data));
        let now = std::time::Instant::now();
        {
            let mut cache = self.0.lock().expect("图片缓存");
            cache.clock += 1;
            let clock = cache.clock;
            if let Some(entry) = cache.entries.get_mut(&key) {
                entry.used = clock;
                entry.last_used = now;
                if let Some(variant) = entry
                    .variants
                    .iter()
                    .filter(|variant| variant.decoded <= budget && budget <= variant.limit)
                    .max_by_key(|variant| variant.decoded)
                {
                    return Ok(variant.source.clone());
                }
            }
        }
        let value = normalize(source, budget)?;
        let decoded = decoded_len(&value);
        let mut cache = self.0.lock().expect("图片缓存");
        cache.clock += 1;
        let clock = cache.clock;
        let mut removed_len = None;
        let mut inserted = false;
        {
            let entry = cache
                .entries
                .entry(key)
                .or_insert_with(|| CacheEntry::new(now));
            entry.used = clock;
            entry.last_used = now;
            if let Some(variant) = entry.variants.iter_mut().find(|v| v.decoded == decoded) {
                // 同体积变体合并预算区间，覆盖更大范围的后续请求。
                variant.limit = variant.limit.max(budget);
            } else {
                if entry.variants.len() >= MAX_VARIANTS
                    && let Some(worst) = entry
                        .variants
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, v)| v.limit)
                        .map(|(i, _)| i)
                {
                    removed_len = Some(inline_len(&entry.variants.remove(worst).source));
                }
                entry.variants.push(Variant {
                    limit: budget,
                    decoded,
                    source: value.clone(),
                });
                inserted = true;
            }
        }
        if let Some(removed) = removed_len {
            cache.bytes -= removed;
        }
        if inserted {
            cache.bytes += inline_len(&value);
        }
        while cache.bytes > MAX_CACHE_BYTES {
            let victim = cache
                .entries
                .iter()
                .filter(|(other, _)| *other != &key)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(other, _)| *other);
            let Some(victim) = victim else {
                break;
            };
            let removed = cache.entries.remove(&victim).expect("淘汰目标存在");
            cache.bytes -= removed
                .variants
                .iter()
                .map(|v| inline_len(&v.source))
                .sum::<usize>();
        }
        Ok(value)
    }
}

#[derive(Debug)]
pub(crate) struct PreparedRequest {
    pub encoded: EncodedRequest,
    pub diagnostics: RequestDiagnostics,
    /// 仅 `inspect_request` 需要保留规范化后的请求副本；常规发送路径置 `None` 避免流式期间双份常驻。
    pub request: Option<ChatRequest>,
}

fn sources(part: &ContentPart) -> &[ImageSource] {
    match part {
        ContentPart::Image { source, .. } => std::slice::from_ref(source),
        ContentPart::ToolResult(result) => &result.images,
        _ => &[],
    }
}

fn map_images(
    req: &mut ChatRequest,
    message_indexes: &[usize],
    mut map: impl FnMut(&ImageSource) -> Result<ImageSource, LlmError>,
) -> Result<(), LlmError> {
    for &index in message_indexes {
        let message = &mut req.messages[index];
        for part in &mut message.content {
            let images = match part {
                ContentPart::Image { source, .. } => std::slice::from_mut(source),
                ContentPart::ToolResult(result) => result.images.as_mut_slice(),
                _ => &mut [],
            };
            for source in images {
                *source = map(source)?;
            }
        }
    }
    Ok(())
}

/// 整个上下文共同分配预算，小图片先满足，剩余额度均分给较大的图片。
fn allocate(lengths: &[usize], budget: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&i| lengths[i]);
    let mut remaining = budget;
    let mut caps = vec![0; lengths.len()];
    for (rank, &i) in order.iter().enumerate() {
        let cap = lengths[i].min(remaining / (lengths.len() - rank));
        // Base64 每 4 字节编码至多 3 个原始字节，向下取整保证 padding 也在预算内。
        caps[i] = cap / 4 * 3;
        remaining -= cap;
    }
    caps
}

pub(crate) fn prepare(
    cache: &ImageCache,
    cfg: &LlmConfig,
    original: &ChatRequest,
    stream: bool,
) -> Result<PreparedRequest, LlmError> {
    prepare_inner(cache, cfg, original, stream, true)
}

pub(crate) fn prepare_wire(
    cache: &ImageCache,
    cfg: &LlmConfig,
    original: &ChatRequest,
    stream: bool,
) -> Result<PreparedRequest, LlmError> {
    prepare_inner(cache, cfg, original, stream, false)
}

fn prepare_inner(
    cache: &ImageCache,
    cfg: &LlmConfig,
    original: &ChatRequest,
    stream: bool,
    keep_request: bool,
) -> Result<PreparedRequest, LlmError> {
    let max_bytes = original
        .options
        .max_request_bytes
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .unwrap_or(DEFAULT_MAX_REQUEST_BYTES);
    let latest_user = original
        .messages
        .iter()
        .rposition(|m| m.role == Role::User)
        .unwrap_or(0);
    let mut diagnostics = RequestDiagnostics {
        max_request_bytes: max_bytes,
        ..Default::default()
    };
    let mut image_messages = Vec::new();
    for (index, message) in original.messages.iter().enumerate() {
        if !message.content.has_images() {
            continue;
        }
        let before = diagnostics.images;
        message.content.with_parts(|parts| {
            for source in parts.iter().flat_map(sources) {
                diagnostics.images += 1;
                diagnostics.history_images += usize::from(index < latest_user);
                diagnostics.original_image_bytes += inline_len(source);
                diagnostics.remote_images += usize::from(
                    matches!(source, ImageSource::Url(url) if !url.starts_with("data:")),
                );
            }
        });
        if diagnostics.images > before {
            image_messages.push(index);
        }
    }
    if image_messages.is_empty() {
        let encoded = codec::encode(cfg, original, stream)?;
        diagnostics.body_bytes = encoded.body.len();
        if encoded.body.len() > max_bytes {
            return Err(LlmError::RequestTooLarge(
                t!(
                    "llm.img.over_limit",
                    diagnostics = diagnostics.to_string(),
                    budget = MAX_REQUEST_IMAGE_BYTES
                )
                .into_owned(),
            ));
        }
        return Ok(PreparedRequest {
            encoded,
            diagnostics,
            request: keep_request.then(|| original.clone()),
        });
    }
    let mut req = original.clone();
    map_images(&mut req, &image_messages, |source| {
        cache.normalize(source, MAX_IMAGE_BYTES)
    })?;
    let mut encoded = codec::encode(cfg, &req, stream)?;
    let mut lengths = Vec::new();
    for &index in &image_messages {
        let message = &req.messages[index];
        message.content.with_parts(|parts| {
            lengths.extend(
                parts
                    .iter()
                    .flat_map(sources)
                    .filter_map(|source| inline(source).ok().flatten().map(|(_, data)| data.len())),
            );
        });
    }
    let image_bytes: usize = lengths.iter().sum();
    // 图片 MIME 变化最多多几个字节；预留逐图封套差额，最终再按精确编码长度验收。
    let overhead = encoded
        .body
        .len()
        .saturating_sub(image_bytes)
        .saturating_add(lengths.len() * 32);
    let budget = MAX_REQUEST_IMAGE_BYTES.min(max_bytes.saturating_sub(overhead));
    if image_bytes > budget {
        let caps = allocate(&lengths, budget);
        let mut index = 0;
        req = original.clone();
        map_images(&mut req, &image_messages, |source| {
            if inline(source)?.is_none() {
                return Ok(source.clone());
            }
            let cap = caps[index].min(MAX_IMAGE_BYTES);
            index += 1;
            // 预算随历史增长逐轮微缩；向下量化到 1/8 档位后，
            // 同档预算直接命中缓存变体，不至于每张图每轮都重压缩。
            // 档位不超过预算本身：小预算（< 4 KiB）保持原值，量化到 0/1 会阻断请求。
            let quantum = (cap / 8).max(4 * 1024).min(cap.max(1));
            let cap = (cap / quantum * quantum).max(1);
            cache.normalize(source, cap).map_err(|error| {
                LlmError::RequestTooLarge(
                    t!(
                        "llm.img.budget_short",
                        count = diagnostics.images,
                        history = diagnostics.history_images,
                        budget = budget,
                        other = overhead,
                        index = index,
                        error = error
                    )
                    .into_owned(),
                )
            })
        })?;
        encoded = codec::encode(cfg, &req, stream)?;
    }
    diagnostics.body_bytes = encoded.body.len();
    for &index in &image_messages {
        let message = &req.messages[index];
        diagnostics.image_bytes += message.content.with_parts(|parts| {
            parts
                .iter()
                .flat_map(sources)
                .map(inline_len)
                .sum::<usize>()
        });
    }
    if encoded.body.len() > max_bytes || diagnostics.image_bytes > MAX_REQUEST_IMAGE_BYTES {
        return Err(LlmError::RequestTooLarge(
            t!(
                "llm.img.over_limit",
                diagnostics = diagnostics.to_string(),
                budget = MAX_REQUEST_IMAGE_BYTES
            )
            .into_owned(),
        ));
    }
    Ok(PreparedRequest {
        encoded,
        diagnostics,
        request: keep_request.then_some(req),
    })
}

fn inline(source: &ImageSource) -> Result<Option<(&str, &str)>, LlmError> {
    match source {
        ImageSource::Base64 { media_type, data } => Ok(Some((media_type, data))),
        ImageSource::Url(url) if url.starts_with("data:") => {
            let (media, data) = url[5..]
                .split_once(";base64,")
                .ok_or_else(|| image_error(t!("llm.img.data_url_base64")))?;
            Ok(Some((media, data)))
        }
        ImageSource::Url(_) => Ok(None),
    }
}

fn inline_len(source: &ImageSource) -> usize {
    inline(source)
        .ok()
        .flatten()
        .map_or(0, |(_, data)| data.len())
}

fn image_error(message: impl std::fmt::Display) -> LlmError {
    LlmError::Encode(t!("llm.img.preprocess", message = message).into_owned())
}

fn dimensions(width: u32, height: u32) -> (u32, u32) {
    let scale = (MAX_PIXELS as f64 / (width as f64 * height as f64))
        .sqrt()
        .min(MAX_DIMENSION as f64 / width.max(height) as f64)
        .min(1.0);
    (
        (width as f64 * scale).floor().max(1.0) as u32,
        (height as f64 * scale).floor().max(1.0) as u32,
    )
}

/// 校验内联图片可被本地解码且未超过体积与像素上限；远端 URL 原样放行。
///
/// 供 `moc-core` 在用户消息或工具图片落库前预检，避免损坏或不受支持的格式污染会话历史。
pub fn validate_image(source: &ImageSource) -> Result<(), LlmError> {
    let Some((_, data)) = inline(source)? else {
        return Ok(());
    };
    let (_, bytes) = decode_base64(data)?;
    decode_image_bytes(&bytes)?;
    Ok(())
}

/// 从原始图片字节探测出的格式与像素尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageBytesInfo {
    pub mime_type: &'static str,
    pub extension: &'static str,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

fn format_meta(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    match format {
        ImageFormat::Png => Some(("image/png", "png")),
        ImageFormat::Jpeg => Some(("image/jpeg", "jpg")),
        ImageFormat::WebP => Some(("image/webp", "webp")),
        ImageFormat::Gif => Some(("image/gif", "gif")),
        _ => None,
    }
}

fn hint_meta(hint: Option<&str>) -> Option<(&'static str, &'static str)> {
    let raw = hint?.split(';').next()?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "image/png" | "png" => Some(("image/png", "png")),
        "image/jpeg" | "image/jpg" | "jpeg" | "jpg" => Some(("image/jpeg", "jpg")),
        "image/webp" | "webp" => Some(("image/webp", "webp")),
        "image/gif" | "gif" => Some(("image/gif", "gif")),
        _ => None,
    }
}

/// 仅读文件头探测格式与宽高（不做全像素解码），供生图工具落盘与展示元信息复用。
pub fn inspect_image_bytes(bytes: &[u8], mime_hint: Option<&str>) -> ImageBytesInfo {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok();
    let detected = reader.as_ref().and_then(ImageReader::format);
    let dims = reader.and_then(|r| r.into_dimensions().ok());
    let (mime_type, extension) = detected
        .and_then(format_meta)
        .or_else(|| hint_meta(mime_hint))
        .unwrap_or(("image/png", "png"));
    ImageBytesInfo {
        mime_type,
        extension,
        width: dims.map(|(w, _)| w),
        height: dims.map(|(_, h)| h),
    }
}

/// 生成适合嵌入工具结果的轻量预览图（长边 ≤1024px、字节 ≤350 KiB），
/// 供多模态主模型自检与 TUI 展示，同时避免 4K 原图 Base64 撑爆会话日志与 WS 帧。
pub fn make_tool_preview_image(bytes: &[u8], mime_hint: Option<&str>) -> Option<ImageSource> {
    const PREVIEW_MAX_EDGE: u32 = 1024;
    const PREVIEW_BUDGET_BYTES: usize = 350 * 1024;

    let (format, orientation, mut image) = decode_image_bytes(bytes).ok()?;
    image.apply_orientation(orientation);
    let (w, h) = (image.width(), image.height());
    let max_edge = w.max(h);
    let resized = max_edge > PREVIEW_MAX_EDGE;
    let (target_w, target_h) = if resized {
        let scale = f64::from(PREVIEW_MAX_EDGE) / f64::from(max_edge);
        (
            (f64::from(w) * scale).round().max(1.0) as u32,
            (f64::from(h) * scale).round().max(1.0) as u32,
        )
    } else {
        (w, h)
    };
    let original_ok = !resized
        && orientation == image::metadata::Orientation::NoTransforms
        && matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        );
    if original_ok && bytes.len() <= PREVIEW_BUDGET_BYTES {
        let (mime, _) = format_meta(format)
            .or_else(|| hint_meta(mime_hint))
            .unwrap_or(("image/png", "png"));
        return Some(ImageSource::Base64 {
            media_type: mime.into(),
            data: STANDARD.encode(bytes),
        });
    }
    if resized {
        image = image.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
    }
    let alpha =
        image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel.0[3] != 255);
    let original = original_ok.then(|| (bytes.to_vec(), format.to_mime_type()));
    let mut best = encode_candidates(&image, alpha, original, PREVIEW_BUDGET_BYTES).ok()?;
    for scale in [0.75, 0.55] {
        if best.0.len() <= PREVIEW_BUDGET_BYTES {
            break;
        }
        let sw = (f64::from(target_w) * scale).round().max(1.0) as u32;
        let sh = (f64::from(target_h) * scale).round().max(1.0) as u32;
        let smaller = image.resize_exact(sw, sh, image::imageops::FilterType::Lanczos3);
        if let Ok(candidate) = encode_candidates(&smaller, alpha, None, PREVIEW_BUDGET_BYTES)
            && candidate.0.len() < best.0.len()
        {
            best = candidate;
        }
    }
    if alpha && best.0.len() > PREVIEW_BUDGET_BYTES {
        let mut webp = Cursor::new(Vec::new());
        if image.write_to(&mut webp, ImageFormat::WebP).is_ok() {
            let webp_bytes = webp.into_inner();
            if webp_bytes.len() < best.0.len() {
                best = (webp_bytes, "image/webp");
            }
        }
    }
    Some(ImageSource::Base64 {
        media_type: best.1.into(),
        data: STANDARD.encode(best.0),
    })
}

/// 校验原始图片字节可被本地解码且未超过体积与像素上限。
pub fn validate_image_bytes(bytes: &[u8]) -> Result<(), LlmError> {
    decode_image_bytes(bytes)?;
    Ok(())
}

/// 仅解码内联图片头部（通常 ≤64 KiB）读取尺寸，并套用发送前缩放上限；
/// 远端 URL 或无法识别的图片头返回 `None`。不做完整像素解码。
pub fn image_dimensions(source: &ImageSource) -> Option<(u32, u32)> {
    // 87_384 个 Base64 字符（4 的倍数）对应 65_538 字节，足以覆盖 PNG/GIF/WebP/BMP 与绝大多数 JPEG SOF。
    const HEADER_PROBE_B64_CHARS: usize = 87_384;

    let (_, data) = inline(source).ok()??;
    let (prefix_bytes, truncated) = decode_base64_prefix(data, HEADER_PROBE_B64_CHARS)?;
    let parsed = read_header_dimensions(&prefix_bytes).or_else(|| {
        if !truncated {
            return None;
        }
        let (_, full) = decode_base64(data).ok()?;
        read_header_dimensions(&full)
    })?;
    let (w, h) = parsed;
    if w == 0 || h == 0 {
        return None;
    }
    Some(dimensions(w, h))
}

fn decode_base64_prefix(data: &str, max_chars: usize) -> Option<(Vec<u8>, bool)> {
    debug_assert_eq!(max_chars % 4, 0);
    let raw = data.as_bytes();
    let probe_end = raw.len().min(max_chars);
    if !raw[..probe_end].iter().any(|b| b.is_ascii_whitespace()) {
        let truncated = raw.len() > max_chars;
        let slice = if truncated {
            &raw[..max_chars]
        } else {
            // 完整长度仍可能尾部带空白（例如末尾换行），回退到紧凑过滤分支。
            if raw[probe_end..].iter().any(|b| b.is_ascii_whitespace()) {
                return decode_base64_prefix_compact(data, max_chars);
            }
            raw
        };
        let bytes = STANDARD.decode(slice).ok()?;
        return Some((bytes, truncated));
    }
    decode_base64_prefix_compact(data, max_chars)
}

fn decode_base64_prefix_compact(data: &str, max_chars: usize) -> Option<(Vec<u8>, bool)> {
    let mut compact = Vec::with_capacity(data.len().min(max_chars));
    let mut truncated = false;
    for &b in data.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if compact.len() == max_chars {
            truncated = true;
            break;
        }
        compact.push(b);
    }
    if truncated {
        compact.truncate(compact.len() / 4 * 4);
    }
    let bytes = STANDARD.decode(&compact).ok()?;
    Some((bytes, truncated))
}

fn read_header_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

fn decode_base64(data: &str) -> Result<(Cow<'_, str>, Vec<u8>), LlmError> {
    // 常见输入不含空白时零分配直解；兼容 MCP/ACP 等按 MIME 折行的 Base64。
    let compact: Cow<'_, str> = if data.bytes().any(|b| b.is_ascii_whitespace()) {
        Cow::Owned(data.chars().filter(|c| !c.is_ascii_whitespace()).collect())
    } else {
        Cow::Borrowed(data)
    };
    if compact.len() > MAX_INPUT_BYTES.div_ceil(3) * 4 {
        return Err(image_error(t!("llm.img.image_too_large")));
    }
    let bytes = STANDARD.decode(compact.as_bytes()).map_err(image_error)?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(image_error(t!("llm.img.image_too_large")));
    }
    Ok((compact, bytes))
}

fn decode_image_bytes(
    bytes: &[u8],
) -> Result<(ImageFormat, image::metadata::Orientation, DynamicImage), LlmError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(image_error(t!("llm.img.image_too_large")));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(image_error)?;
    let format = reader
        .format()
        .ok_or_else(|| image_error(t!("llm.img.unrecognized")))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(image_error)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_INPUT_PIXELS {
        return Err(image_error(t!("llm.img.pixels_cap")));
    }
    let orientation = decoder.orientation().map_err(image_error)?;
    let image = DynamicImage::from_decoder(decoder).map_err(image_error)?;
    Ok((format, orientation, image))
}

fn normalize(source: &ImageSource, budget: usize) -> Result<ImageSource, LlmError> {
    let Some((_, data)) = inline(source)? else {
        return Ok(source.clone());
    };
    let (compact, bytes) = decode_base64(data)?;
    let (format, orientation, mut image) = decode_image_bytes(&bytes)?;
    image.apply_orientation(orientation);
    let (width, height) = dimensions(image.width(), image.height());
    let resized = (width, height) != (image.width(), image.height());
    let original_ok = !resized
        && orientation == image::metadata::Orientation::NoTransforms
        && matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        );
    if original_ok && bytes.len() <= budget.min(MAX_IMAGE_BYTES / 4) {
        return Ok(ImageSource::Base64 {
            media_type: format.to_mime_type().into(),
            data: compact.into_owned(),
        });
    }
    if resized {
        image = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
    }
    // 透明通道可能全为 255；这样的截图可用 JPEG，实际透明像素必须保留。
    let alpha =
        image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel.0[3] != 255);
    let original = if original_ok {
        Some((bytes, format.to_mime_type()))
    } else {
        None
    };
    let mut best = encode_candidates(&image, alpha, original, budget)?;
    let mut final_dimensions = (width, height);
    // 保留至少初始预览的 70% 边长，质量不低于 60；不为塞满上下文无限缩成小图。
    for scale in [0.85, 0.70] {
        if best.0.len() <= budget {
            break;
        }
        let width = (width as f64 * scale).round().max(1.0) as u32;
        let height = (height as f64 * scale).round().max(1.0) as u32;
        let smaller = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
        let candidate = encode_candidates(&smaller, alpha, None, budget)?;
        if candidate.0.len() < best.0.len() {
            best = candidate;
            final_dimensions = (width, height);
        }
    }
    // 透明截图优先保留 PNG 以提升代理/网关兼容性；仅当 PNG 缩到 70% 仍超出预算时，回退无损 WebP。
    if alpha && best.0.len() > budget {
        for scale in [1.0, 0.85, 0.70] {
            let (target_w, target_h, candidate_img) = if scale == 1.0 {
                (width, height, Cow::Borrowed(&image))
            } else {
                let w = (width as f64 * scale).round().max(1.0) as u32;
                let h = (height as f64 * scale).round().max(1.0) as u32;
                (
                    w,
                    h,
                    Cow::Owned(image.resize_exact(w, h, image::imageops::FilterType::Lanczos3)),
                )
            };
            let mut webp = Cursor::new(Vec::new());
            candidate_img
                .write_to(&mut webp, ImageFormat::WebP)
                .map_err(image_error)?;
            let webp_bytes = webp.into_inner();
            if webp_bytes.len() <= budget {
                best = (webp_bytes, "image/webp");
                final_dimensions = (target_w, target_h);
                break;
            }
            if webp_bytes.len() < best.0.len() {
                best = (webp_bytes, "image/webp");
                final_dimensions = (target_w, target_h);
            }
        }
    }
    let (bytes, media) = best;
    if bytes.len() > budget {
        return Err(image_error(t!(
            "llm.img.fit_note",
            w = final_dimensions.0,
            h = final_dimensions.1,
            need = bytes.len(),
            have = budget
        )));
    }
    Ok(ImageSource::Base64 {
        media_type: media.into(),
        data: STANDARD.encode(bytes),
    })
}

fn encode_candidates(
    image: &DynamicImage,
    alpha: bool,
    mut best: Option<(Vec<u8>, &'static str)>,
    budget: usize,
) -> Result<(Vec<u8>, &'static str), LlmError> {
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .map_err(image_error)?;
    keep_smallest(&mut best, png.into_inner(), "image/png");
    if !alpha {
        let rgb = image.to_rgb8();
        for quality in [85, 75, 60] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode_image(&rgb)
                .map_err(image_error)?;
            keep_smallest(&mut best, jpeg, "image/jpeg");
            if best
                .as_ref()
                .is_some_and(|(bytes, _)| bytes.len() <= budget)
            {
                break;
            }
        }
    }
    Ok(best.expect("PNG 编码成功"))
}

fn keep_smallest(best: &mut Option<(Vec<u8>, &'static str)>, bytes: Vec<u8>, media: &'static str) {
    if best
        .as_ref()
        .is_none_or(|(current, _)| bytes.len() < current.len())
    {
        *best = Some((bytes, media));
    }
}
