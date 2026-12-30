//! 所有入口共用的发送前图片预处理；仅改请求副本，原始会话保留高清图片。
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Mutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader};
use moc_i18n::t;
use sha2::{Digest, Sha256};

use crate::codec::{self, EncodedRequest};
use crate::{ChatRequest, ContentPart, ImageSource, LlmConfig, LlmError, Role};

mod recovery;
pub use recovery::ImageLimits;
#[cfg(test)]
mod tests;

pub(crate) const DEFAULT_MAX_REQUEST_BYTES: usize = 50 * 1024 * 1024;
const MAX_REQUEST_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: usize = 1024 * 1024;
/// 仅 64 KiB 以下且尺寸/方向/格式均合规的小图免重编码直通，更大图片进入自适应压缩尽量压小体积。
const PASSTHROUGH_BYTES: usize = 64 * 1024;
/// 含真实透明通道的图片在 512 KiB 以内优先保留 PNG 以兼顾代理/网关兼容性。
const ALPHA_PNG_PREFER_BYTES: usize = 512 * 1024;
/// 动态缩放保护下限：长边缩至 64 px 仍无法装入极端极小预算时停止缩放并报告容量不足。
const MIN_SCALE_EDGE: u32 = 64;
/// 自适应缩放最多迭代轮数，避免极小预算下反复重采样。
const MAX_SCALE_ROUNDS: usize = 8;
/// 有损 JPEG 质量阶梯：首档 78 兼顾视觉模型文字/细节清晰度与紧凑体积，仅在超预算时逐档下探。
const JPEG_QUALITIES: [u8; 5] = [78, 68, 58, 48, 40];
// 总像素限制保留长截图的短边；不能只把长边一律缩到 1568px。
const MAX_PIXELS: u32 = 1568 * 1568;
const MAX_DIMENSION: u32 = 8192;
const MAX_INPUT_BYTES: usize = 20 * 1024 * 1024;
const MAX_INPUT_PIXELS: u64 = 64_000_000;

const HISTORY_IMAGE_PREPROCESS_OMITTED: &str =
    "[Earlier image omitted: failed to preprocess before sending]";
const HISTORY_TOOL_IMAGE_PREPROCESS_OMITTED: &str =
    "[Earlier tool image omitted: failed to preprocess before sending]";
const HISTORY_IMAGE_BUDGET_OMITTED: &str =
    "[Earlier image omitted to fit request size budget; ask the user or re-read if needed]";
const HISTORY_TOOL_IMAGE_BUDGET_OMITTED: &str =
    "[Earlier tool image omitted to fit request size budget; re-read the file if needed]";

/// 只存体积与计数，不包含图片、提示词或鉴权信息。
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestDiagnostics {
    pub body_bytes: usize,
    pub images: usize,
    pub history_images: usize,
    pub remote_images: usize,
    /// 最新用户消息中不可自动移除的图片张数。
    pub user_images: usize,
    /// 内联图片中最大的单图解码体积。
    pub largest_image_bytes: usize,
    /// 规范化并按预算重压后，实际发出的内联图片最长边。
    pub longest_image_edge: u32,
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
    edge: u32,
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
    entries: HashMap<([u8; 32], u64, u32), CacheEntry>,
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

    /// 校验内联图片可被解码并可规范化到单图发送预算内，同时预热缓存供后续发送直接复用。
    pub(crate) fn validate(&self, source: &ImageSource) -> Result<(), LlmError> {
        self.normalize(source, MAX_IMAGE_BYTES).map(|_| ())
    }

    fn normalize(&self, source: &ImageSource, budget: usize) -> Result<ImageSource, LlmError> {
        self.normalize_for(source, budget, MAX_DIMENSION)
            .map(|(image, _)| image)
    }

    fn normalize_for(
        &self,
        source: &ImageSource,
        budget: usize,
        edge: u32,
    ) -> Result<(ImageSource, u32), LlmError> {
        let Some((_, data)) = inline(source)? else {
            return Ok((source.clone(), 0));
        };
        // 体积相同不代表尺寸相同。缩小长边后不得命中此前的高清变体。
        let key = (fingerprint(data), checksum(data), edge);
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
                    return Ok((variant.source.clone(), variant.edge));
                }
            }
        }
        let (value, actual_edge) = normalize(source, budget, edge)?;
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
                    edge: actual_edge,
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
        Ok((value, actual_edge))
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

fn append_note(content: &mut String, note: &str) {
    if !content.contains(note) {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(note);
    }
}

/// 在请求副本中剥离单条历史消息的全部内联图片，替换为明确占位文本，绝不修改原始会话记录。
fn strip_message_images(message: &mut crate::Message, user_note: &str, tool_note: &str) -> usize {
    let mut removed = 0;
    for part in &mut message.content {
        match part {
            ContentPart::Image { source, .. } if inline(source).ok().flatten().is_some() => {
                *part = ContentPart::Text(user_note.into());
                removed += 1;
            }
            ContentPart::ToolResult(result) if !result.images.is_empty() => {
                let before = result.images.len();
                result
                    .images
                    .retain(|source| inline(source).ok().flatten().is_none());
                let dropped = before - result.images.len();
                if dropped > 0 {
                    removed += dropped;
                    append_note(&mut result.content, tool_note);
                }
            }
            _ => {}
        }
    }
    removed
}

/// 第一阶段规范化：按单图上限（1 MiB）压缩请求中的每张图片。
/// 历史旧图（`index < latest_user`）预处理失败时在请求副本与 `clean_original` 中同步降级为占位文本，
/// 避免历史损坏图锁死整个会话，也确保第二阶段从原图重压时与保留图片列表严格一一对应；
/// 当前轮图片（`index >= latest_user`）照常报错，不静默丢弃。
fn normalize_initial(
    cache: &ImageCache,
    clean_original: &mut Cow<'_, ChatRequest>,
    req: &mut ChatRequest,
    image_messages: &[usize],
    latest_user: usize,
) -> Result<u32, LlmError> {
    let limits = req.options.image_limits;
    let mut longest = 0;
    let mut normalize = |source: &ImageSource| {
        let (image, edge) = cache.normalize_for(source, limits.bytes, limits.edge)?;
        longest = longest.max(edge);
        Ok::<_, LlmError>(image)
    };
    for &index in image_messages {
        let is_history = index < latest_user;
        let message = &mut req.messages[index];
        for (part_index, part) in message.content.iter_mut().enumerate() {
            match part {
                ContentPart::Image { source, .. } => match normalize(source) {
                    Ok(normalized) => *source = normalized,
                    Err(error) if is_history => {
                        tracing::warn!(
                            message_index = index,
                            %error,
                            "历史消息图片预处理失败，仅在本次请求副本中降级为占位文本"
                        );
                        *part = ContentPart::Text(HISTORY_IMAGE_PREPROCESS_OMITTED.into());
                        clean_original.to_mut().messages[index].content[part_index] =
                            ContentPart::Text(HISTORY_IMAGE_PREPROCESS_OMITTED.into());
                    }
                    Err(error) => return Err(error),
                },
                ContentPart::ToolResult(result) if !result.images.is_empty() => {
                    let mut kept = Vec::with_capacity(result.images.len());
                    let mut kept_original = Vec::with_capacity(result.images.len());
                    let mut dropped = 0usize;
                    for source in &result.images {
                        match normalize(source) {
                            Ok(normalized) => {
                                kept.push(normalized);
                                kept_original.push(source.clone());
                            }
                            Err(error) if is_history => {
                                tracing::warn!(
                                    message_index = index,
                                    %error,
                                    "历史工具图片预处理失败，仅在本次请求副本中降级为占位文本"
                                );
                                dropped += 1;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    result.images = kept;
                    if dropped > 0 {
                        append_note(&mut result.content, HISTORY_TOOL_IMAGE_PREPROCESS_OMITTED);
                        if let ContentPart::ToolResult(orig_result) =
                            &mut clean_original.to_mut().messages[index].content[part_index]
                        {
                            orig_result.images = kept_original;
                            append_note(
                                &mut orig_result.content,
                                HISTORY_TOOL_IMAGE_PREPROCESS_OMITTED,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(longest)
}

fn collect_inline_lengths(req: &ChatRequest, image_messages: &[usize]) -> Vec<usize> {
    let mut lengths = Vec::new();
    for &index in image_messages {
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
    lengths
}

fn count_wire_diagnostics(
    req: &ChatRequest,
    image_messages: &[usize],
    latest_user: usize,
    diagnostics: &mut RequestDiagnostics,
    body_bytes: usize,
) {
    diagnostics.body_bytes = body_bytes;
    diagnostics.images = 0;
    diagnostics.history_images = 0;
    diagnostics.remote_images = 0;
    diagnostics.image_bytes = 0;
    diagnostics.user_images = 0;
    diagnostics.largest_image_bytes = 0;
    for &index in image_messages {
        let message = &req.messages[index];
        message.content.with_parts(|parts| {
            for source in parts.iter().flat_map(sources) {
                diagnostics.images += 1;
                diagnostics.history_images += usize::from(index < latest_user);
                diagnostics.user_images +=
                    usize::from(index == latest_user && message.role == Role::User);
                diagnostics.largest_image_bytes =
                    diagnostics.largest_image_bytes.max(decoded_len(source));
                diagnostics.image_bytes += inline_len(source);
                diagnostics.remote_images += usize::from(
                    matches!(source, ImageSource::Url(url) if !url.starts_with("data:")),
                );
            }
        });
    }
}

/// 按给定配额从 `clean_original` 重新压缩当前仍保留的图片并编码。
/// 不变量：`stripped_history` 严格按升序记录因预算不足而被剥离的历史消息下标，供二分查找。
#[allow(clippy::too_many_arguments)]
fn try_fit_budget(
    cache: &ImageCache,
    encoder: codec::Encoder<'_>,
    clean_original: &ChatRequest,
    image_messages: &[usize],
    stripped_history: &[usize],
    latest_user: usize,
    lengths: &[usize],
    budget: usize,
    overhead: usize,
    max_bytes: usize,
    diagnostics: &RequestDiagnostics,
) -> Result<(ChatRequest, EncodedRequest, u32), LlmError> {
    debug_assert!(stripped_history.windows(2).all(|w| w[0] < w[1]));
    let limits = clean_original.options.image_limits;
    let caps = allocate(lengths, budget);
    let mut req = clean_original.clone();
    for &index in stripped_history {
        strip_message_images(
            &mut req.messages[index],
            HISTORY_IMAGE_BUDGET_OMITTED,
            HISTORY_TOOL_IMAGE_BUDGET_OMITTED,
        );
    }
    let mut img_index = 0usize;
    let map_budget_err = |idx: usize, error: LlmError| {
        LlmError::RequestTooLarge(
            t!(
                "llm.img.budget_short",
                count = diagnostics.images,
                history = diagnostics.history_images,
                budget = budget,
                other = overhead,
                index = idx,
                error = error
            )
            .into_owned(),
        )
    };
    let mut longest = 0;
    let mut fit = |source: &ImageSource| {
        let cap = quantize_cap(caps[img_index].min(limits.bytes));
        img_index += 1;
        let (image, edge) = cache
            .normalize_for(source, cap, limits.edge)
            .map_err(|error| map_budget_err(img_index, error))?;
        longest = longest.max(edge);
        Ok::<_, LlmError>(image)
    };
    for &msg_index in image_messages {
        if stripped_history.binary_search(&msg_index).is_ok() {
            continue;
        }
        let message = &mut req.messages[msg_index];
        for part in &mut message.content {
            match part {
                ContentPart::Image { source, .. } => {
                    if inline(source)?.is_none() {
                        continue;
                    }
                    *source = fit(source)?;
                }
                ContentPart::ToolResult(result) if !result.images.is_empty() => {
                    let mut kept = Vec::with_capacity(result.images.len());
                    for source in &result.images {
                        if inline(source)?.is_none() {
                            kept.push(source.clone());
                            continue;
                        }
                        kept.push(fit(source)?);
                    }
                    result.images = kept;
                }
                _ => {}
            }
        }
    }
    let encoded = encoder.encode(&req)?;
    let wire_image_bytes: usize = collect_inline_lengths(&req, image_messages).iter().sum();
    if encoded.body.len() > max_bytes || wire_image_bytes > limits.total {
        let mut diag = *diagnostics;
        count_wire_diagnostics(
            &req,
            image_messages,
            latest_user,
            &mut diag,
            encoded.body.len(),
        );
        return Err(LlmError::RequestTooLarge(
            t!(
                "llm.img.over_limit",
                diagnostics = diag.to_string(),
                budget = limits.total
            )
            .into_owned(),
        ));
    }
    Ok((req, encoded, longest))
}

fn quantize_cap(cap: usize) -> usize {
    // 预算随历史增长逐轮微缩；向下量化到 1/8 档位后，
    // 同档预算直接命中缓存变体，不至于每张图每轮都重压缩。
    // 档位不超过预算本身：小预算（< 4 KiB）保持原值，量化到 0/1 会阻断请求。
    let quantum = (cap / 8).max(4 * 1024).min(cap.max(1));
    (cap / quantum * quantum).max(1)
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
    let encoder = codec::Encoder {
        cfg,
        stream,
        media: crate::media::Blocks::Preview,
    };
    prepare_inner(cache, encoder, original, true)
}

pub(crate) fn prepare_wire(
    cache: &ImageCache,
    cfg: &LlmConfig,
    original: &ChatRequest,
    stream: bool,
    media: &crate::media::PreparedMedia,
) -> Result<PreparedRequest, LlmError> {
    let encoder = codec::Encoder {
        cfg,
        stream,
        media: media.blocks(),
    };
    prepare_inner(cache, encoder, original, false)
}

fn prepare_inner(
    cache: &ImageCache,
    encoder: codec::Encoder<'_>,
    original: &ChatRequest,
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
        let encoded = encoder.encode(original)?;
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
    let mut clean_original = Cow::Borrowed(original);
    let limits = original.options.image_limits;
    if diagnostics.images > limits.count {
        limits.limit_count(
            &mut clean_original.to_mut().messages,
            &image_messages,
            latest_user,
            diagnostics.images,
        );
    }
    let mut req = clean_original.as_ref().clone();
    diagnostics.longest_image_edge = normalize_initial(
        cache,
        &mut clean_original,
        &mut req,
        &image_messages,
        latest_user,
    )?;
    let mut encoded = encoder.encode(&req)?;
    let mut lengths = collect_inline_lengths(&req, &image_messages);
    let mut image_bytes: usize = lengths.iter().sum();
    // 图片 MIME 变化最多多几个字节；预留逐图封套差额，最终再按精确编码长度验收。
    let mut overhead = encoded
        .body
        .len()
        .saturating_sub(image_bytes)
        .saturating_add(lengths.len() * 32);
    let mut budget = limits.total.min(max_bytes.saturating_sub(overhead));
    if image_bytes > budget || encoded.body.len() > max_bytes {
        let mut stripped_history: Vec<usize> = Vec::new();
        let history_candidates: Vec<usize> = image_messages
            .iter()
            .copied()
            .filter(|&index| index < latest_user)
            .collect();
        let mut next_strip = 0usize;
        // 优先保留全部历史与当前图片并联合降配压缩；仅当预算确实装不下时，
        // 才按从最旧到最新顺序在请求副本中剥离历史旧图，绝不让历史积图锁死会话，也绝不静默丢弃当前轮图片。
        let (fitted_req, fitted_encoded, longest) = loop {
            if lengths.is_empty() {
                let reencoded = encoder.encode(&req)?;
                if reencoded.body.len() <= max_bytes {
                    break (req, reencoded, 0);
                }
                count_wire_diagnostics(
                    &req,
                    &image_messages,
                    latest_user,
                    &mut diagnostics,
                    reencoded.body.len(),
                );
                return Err(LlmError::RequestTooLarge(
                    t!(
                        "llm.img.over_limit",
                        diagnostics = diagnostics.to_string(),
                        budget = MAX_REQUEST_IMAGE_BYTES
                    )
                    .into_owned(),
                ));
            }
            match try_fit_budget(
                cache,
                encoder,
                &clean_original,
                &image_messages,
                &stripped_history,
                latest_user,
                &lengths,
                budget,
                overhead,
                max_bytes,
                &diagnostics,
            ) {
                Ok(pair) => break pair,
                Err(error) => {
                    if next_strip >= history_candidates.len() {
                        return Err(error);
                    }
                    // 若均分预算已低于单图 32 KiB，一次性多剥几条最旧历史，避免几十轮重复编解码。
                    let mut dropped_any = false;
                    while next_strip < history_candidates.len() {
                        let victim = history_candidates[next_strip];
                        next_strip += 1;
                        let removed = strip_message_images(
                            &mut req.messages[victim],
                            HISTORY_IMAGE_BUDGET_OMITTED,
                            HISTORY_TOOL_IMAGE_BUDGET_OMITTED,
                        );
                        stripped_history.push(victim);
                        if removed > 0 {
                            dropped_any = true;
                            tracing::warn!(
                                message_index = victim,
                                removed,
                                budget,
                                "图片总预算不足，已在本次请求副本中剥离最旧历史图片"
                            );
                            lengths = collect_inline_lengths(&req, &image_messages);
                            // 至少释放一条含图历史消息；若剩余图片过多导致人均不足 32 KiB，继续剥下一条最旧历史。
                            if lengths.is_empty() || budget / lengths.len() >= 32 * 1024 {
                                break;
                            }
                        }
                    }
                    if !dropped_any {
                        return Err(error);
                    }
                    encoded = encoder.encode(&req)?;
                    image_bytes = lengths.iter().sum();
                    overhead = encoded
                        .body
                        .len()
                        .saturating_sub(image_bytes)
                        .saturating_add(lengths.len() * 32);
                    budget = limits.total.min(max_bytes.saturating_sub(overhead));
                    if image_bytes <= budget && encoded.body.len() <= max_bytes {
                        // 仅当剥离历史后无需再压缩时，需重新测量剩余图片，避免沿用已删除图片的长边。
                        let longest = image_messages
                            .iter()
                            .filter_map(|&index| {
                                req.messages[index].content.with_parts(|parts| {
                                    parts
                                        .iter()
                                        .flat_map(sources)
                                        .filter_map(image_dimensions)
                                        .map(|(w, h)| w.max(h))
                                        .max()
                                })
                            })
                            .max()
                            .unwrap_or(0);
                        break (req, encoded, longest);
                    }
                }
            }
        };
        req = fitted_req;
        encoded = fitted_encoded;
        diagnostics.longest_image_edge = longest;
    }
    count_wire_diagnostics(
        &req,
        &image_messages,
        latest_user,
        &mut diagnostics,
        encoded.body.len(),
    );
    if encoded.body.len() > max_bytes || diagnostics.image_bytes > limits.total {
        return Err(LlmError::RequestTooLarge(
            t!(
                "llm.img.over_limit",
                diagnostics = diagnostics.to_string(),
                budget = limits.total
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
    dimensions_with_edge(width, height, MAX_DIMENSION)
}

fn dimensions_with_edge(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let scale = (MAX_PIXELS as f64 / (width as f64 * height as f64))
        .sqrt()
        .min(edge as f64 / width.max(height) as f64)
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

/// 仅读文件头探测格式与宽高（不做全像素解码），供生图工具保存与展示元信息复用。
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
    let alpha = analyze_alpha(&image);
    let original = original_ok.then(|| (bytes.to_vec(), format.to_mime_type()));
    let mut best = encode_for_budget(
        &image,
        alpha,
        format == ImageFormat::Jpeg,
        original,
        PREVIEW_BUDGET_BYTES,
    )
    .ok()?;
    let mut scale = 1.0f64;
    for _ in 0..4 {
        if best.0.len() <= PREVIEW_BUDGET_BYTES {
            break;
        }
        let ratio = (PREVIEW_BUDGET_BYTES as f64 / best.0.len() as f64).sqrt() * 0.90;
        scale *= ratio.clamp(0.45, 0.78);
        let sw = (f64::from(target_w) * scale).round().max(1.0) as u32;
        let sh = (f64::from(target_h) * scale).round().max(1.0) as u32;
        let smaller = image.resize_exact(sw, sh, image::imageops::FilterType::Lanczos3);
        let rgb = if alpha.has_alpha {
            flatten_rgba(&smaller, alpha.avg_luma)
        } else {
            smaller.to_rgb8()
        };
        if let Ok(candidate) = encode_opaque_rgb(&rgb, false, None, PREVIEW_BUDGET_BYTES)
            && candidate.0.len() < best.0.len()
        {
            best = candidate;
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

pub(crate) fn decode_image_bytes(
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

#[derive(Debug, Clone, Copy)]
struct AlphaInfo {
    has_alpha: bool,
    /// 非完全透明像素按 alpha 加权的平均亮度（0..=255），用于在铺底转 JPEG 时避开前景同色隐身。
    avg_luma: u8,
}

fn analyze_alpha(image: &DynamicImage) -> AlphaInfo {
    if !image.color().has_alpha() {
        return AlphaInfo {
            has_alpha: false,
            avg_luma: 0,
        };
    }
    let owned;
    let rgba = match image {
        DynamicImage::ImageRgba8(buf) => buf,
        other => {
            owned = other.to_rgba8();
            &owned
        }
    };
    let mut has_alpha = false;
    let mut luma_sum = 0u64;
    let mut weight_sum = 0u64;
    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        if a != 255 {
            has_alpha = true;
        }
        if a > 0 {
            let luma = (77u64 * u64::from(r) + 150 * u64::from(g) + 29 * u64::from(b)) >> 8;
            let w = u64::from(a);
            luma_sum += luma * w;
            weight_sum += w;
        }
    }
    let avg_luma = luma_sum.checked_div(weight_sum).unwrap_or(0) as u8;
    AlphaInfo {
        has_alpha,
        avg_luma,
    }
}

/// 将带透明通道的图像合成到与主体高对比度的纯色不透明底（浅色前景铺深灰，其余铺白底）。
fn flatten_rgba(image: &DynamicImage, avg_luma: u8) -> image::RgbImage {
    let bg: u32 = if avg_luma > 180 { 34 } else { 255 };
    let owned;
    let rgba = match image {
        DynamicImage::ImageRgba8(buf) => buf,
        other => {
            owned = other.to_rgba8();
            &owned
        }
    };
    let (w, h) = rgba.dimensions();
    let mut out = image::RgbImage::new(w, h);
    for (src, dst) in rgba.pixels().zip(out.pixels_mut()) {
        let [r, g, b, a] = src.0;
        if a == 255 {
            dst.0 = [r, g, b];
        } else if a == 0 {
            let c = bg as u8;
            dst.0 = [c, c, c];
        } else {
            let a = u32::from(a);
            let inv = 255 - a;
            dst.0 = [
                ((u32::from(r) * a + bg * inv + 127) / 255) as u8,
                ((u32::from(g) * a + bg * inv + 127) / 255) as u8,
                ((u32::from(b) * a + bg * inv + 127) / 255) as u8,
            ];
        }
    }
    out
}

fn encode_png_rgb(rgb: &image::RgbImage) -> Result<Vec<u8>, LlmError> {
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Default, FilterType::Adaptive)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(image_error)?;
    Ok(buf)
}

fn encode_png_rgba(image: &DynamicImage) -> Result<Vec<u8>, LlmError> {
    let owned;
    let rgba = match image {
        DynamicImage::ImageRgba8(buf) => buf,
        other => {
            owned = other.to_rgba8();
            &owned
        }
    };
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Default, FilterType::Adaptive)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(image_error)?;
    Ok(buf)
}

fn encode_webp_lossless(image: &DynamicImage) -> Result<Vec<u8>, LlmError> {
    let mut webp = Cursor::new(Vec::new());
    image
        .write_to(&mut webp, ImageFormat::WebP)
        .map_err(image_error)?;
    Ok(webp.into_inner())
}

fn encode_opaque_rgb(
    rgb: &image::RgbImage,
    original_was_jpeg: bool,
    mut best: Option<(Vec<u8>, &'static str)>,
    budget: usize,
) -> Result<(Vec<u8>, &'static str), LlmError> {
    // 原本就是 JPEG 的照片类图像跳过高开销且几乎必输的无损 PNG 尝试；其余格式（如 PNG 截图）先与 PNG 对比。
    if !original_was_jpeg {
        keep_smallest(&mut best, encode_png_rgb(rgb)?, "image/png");
    }
    for &quality in &JPEG_QUALITIES {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(rgb)
            .map_err(image_error)?;
        keep_smallest(&mut best, jpeg, "image/jpeg");
        // 首档 JPEG（q=78）始终参与对比以尽量压小体积；只要已满足预算即可停止降质。
        if best
            .as_ref()
            .is_some_and(|(bytes, _)| bytes.len() <= budget)
        {
            break;
        }
    }
    Ok(best.expect("JPEG 编码成功"))
}

fn encode_for_budget(
    image: &DynamicImage,
    alpha: AlphaInfo,
    original_was_jpeg: bool,
    original: Option<(Vec<u8>, &'static str)>,
    budget: usize,
) -> Result<(Vec<u8>, &'static str), LlmError> {
    if !alpha.has_alpha {
        let rgb = image.to_rgb8();
        return encode_opaque_rgb(&rgb, original_was_jpeg, original, budget);
    }
    let mut best = original;
    keep_smallest(&mut best, encode_png_rgba(image)?, "image/png");
    // 含真实透明通道的图在 512 KiB 以内优先保留 PNG，兼顾网关兼容性与透明度完整。
    if best
        .as_ref()
        .is_some_and(|(bytes, _)| bytes.len() <= budget.min(ALPHA_PNG_PREFER_BYTES))
    {
        return Ok(best.expect("PNG 编码成功"));
    }
    // 超过 512 KiB 或超预算时先试无损 WebP，尽量不损失透明通道也不缩分辨率。
    keep_smallest(&mut best, encode_webp_lossless(image)?, "image/webp");
    if best
        .as_ref()
        .is_some_and(|(bytes, _)| bytes.len() <= budget)
    {
        return Ok(best.expect("WebP 编码成功"));
    }
    // 无损格式仍超出预算：在当前分辨率下铺自适应底色转 JPEG，保留清晰度并大幅压缩体积。
    let flat = flatten_rgba(image, alpha.avg_luma);
    encode_opaque_rgb(&flat, true, best, budget)
}

fn normalize(
    source: &ImageSource,
    budget: usize,
    edge: u32,
) -> Result<(ImageSource, u32), LlmError> {
    let Some((_, data)) = inline(source)? else {
        return Ok((source.clone(), 0));
    };
    let (compact, bytes) = decode_base64(data)?;
    let (format, orientation, mut image) = decode_image_bytes(&bytes)?;
    image.apply_orientation(orientation);
    let (width, height) = dimensions_with_edge(image.width(), image.height(), edge);
    let resized = (width, height) != (image.width(), image.height());
    let original_ok = !resized
        && orientation == image::metadata::Orientation::NoTransforms
        && matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        );
    if original_ok && bytes.len() <= budget.min(PASSTHROUGH_BYTES) {
        return Ok((
            ImageSource::Base64 {
                media_type: format.to_mime_type().into(),
                data: compact.into_owned(),
            },
            width.max(height),
        ));
    }
    if resized {
        image = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
    }
    // 透明通道可能全为 255；这样的截图可用 JPEG，实际透明像素先尝试保真无损再按预算降级铺底。
    let alpha = analyze_alpha(&image);
    let original = if original_ok {
        Some((bytes, format.to_mime_type()))
    } else {
        None
    };
    let mut best = encode_for_budget(&image, alpha, format == ImageFormat::Jpeg, original, budget)?;
    let mut final_dimensions = (width, height);
    // 初始尺寸下所有格式仍超出预算时，按目标字节比估算缩放系数连续下探，直至装入预算或触及最小清晰度边长。
    let mut scale = 1.0f64;
    for _ in 0..MAX_SCALE_ROUNDS {
        if best.0.len() <= budget {
            break;
        }
        if final_dimensions.0.max(final_dimensions.1) <= MIN_SCALE_EDGE {
            break;
        }
        let ratio = (budget as f64 / best.0.len() as f64).sqrt() * 0.90;
        scale *= ratio.clamp(0.35, 0.85);
        let next_w = ((width as f64 * scale).round() as u32).max(1);
        let next_h = ((height as f64 * scale).round() as u32).max(1);
        if (next_w, next_h) == final_dimensions {
            break;
        }
        let smaller = image.resize_exact(next_w, next_h, image::imageops::FilterType::Lanczos3);
        let rgb = if alpha.has_alpha {
            flatten_rgba(&smaller, alpha.avg_luma)
        } else {
            smaller.to_rgb8()
        };
        let candidate = encode_opaque_rgb(&rgb, false, None, budget)?;
        if candidate.0.len() < best.0.len() {
            best = candidate;
            final_dimensions = (next_w, next_h);
        }
    }
    let (bytes, media) = best;
    if bytes.len() > budget {
        // 预算不足本质是请求容量超限，不能归为不可恢复的本地编码错误。
        return Err(LlmError::RequestTooLarge(
            t!(
                "llm.img.preprocess",
                message = t!(
                    "llm.img.fit_note",
                    w = final_dimensions.0,
                    h = final_dimensions.1,
                    need = bytes.len(),
                    have = budget
                )
            )
            .into_owned(),
        ));
    }
    Ok((
        ImageSource::Base64 {
            media_type: media.into(),
            data: STANDARD.encode(bytes),
        },
        final_dimensions.0.max(final_dimensions.1),
    ))
}

fn keep_smallest(best: &mut Option<(Vec<u8>, &'static str)>, bytes: Vec<u8>, media: &'static str) {
    if best
        .as_ref()
        .is_none_or(|(current, _)| bytes.len() < current.len())
    {
        *best = Some((bytes, media));
    }
}
