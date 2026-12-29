//! 只根据上游明确拒绝的图片载荷降档，不把鉴权、限流或一般参数错误当作图片问题。
use super::{MAX_DIMENSION, MAX_IMAGE_BYTES, MAX_REQUEST_IMAGE_BYTES, append_note};
use crate::{ApiError, ApiErrorKind, ContentPart, LlmError, Message, RequestDiagnostics, Role};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rejection {
    Count(Option<usize>),
    Dimensions,
    Size,
    Body,
}

fn count_hint(text: &str) -> Option<usize> {
    // 区分“最多 5 张图片”和“图片最多 5 MB”，不采用请求中实际收到的图片数。
    for prefix in [
        "maximum number of images is ",
        "maximum number of images:",
        "image count limit:",
        "max images:",
        "图片数量上限为",
        "at most ",
        "maximum of ",
        "maximum ",
        "max ",
        "limit of ",
        "up to ",
        "more than ",
        "supports ",
        "最多",
        "不超过",
        "不能超过",
    ] {
        let Some((_, tail)) = text.split_once(prefix) else {
            continue;
        };
        let tail = tail.trim_start();
        let end = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        let unit = tail[end..].trim_start();
        if (prefix.contains("image")
            || prefix.contains("图片")
            || unit.starts_with("image")
            || unit.starts_with("input image")
            || unit.starts_with('张'))
            && let Ok(n) = tail[..end].parse()
        {
            return Some(n);
        }
    }
    None
}

fn rejection(api: &ApiError) -> Option<Rejection> {
    if !matches!(api.status, None | Some(200 | 400 | 413 | 422))
        || !matches!(
            api.kind,
            ApiErrorKind::InvalidRequest | ApiErrorKind::RequestTooLarge | ApiErrorKind::Unknown
        )
    {
        return None;
    }
    let text = format!(
        "{} {}",
        api.code.as_deref().unwrap_or_default(),
        api.message
    )
    .to_ascii_lowercase()
    .replace('_', " ");
    let has = |terms: &[&str]| terms.iter().any(|term| text.contains(term));
    if has(&["image", "图片", "图像"]) {
        let limit = has(&[
            "exceed",
            "too large",
            "too big",
            "too high",
            "too long",
            "maximum",
            "limit",
            "at most",
            "must be less",
            "more than",
            "up to",
            "超出",
            "超过",
            "过大",
            "过高",
            "上限",
            "最多",
        ]);
        if limit
            && has(&[
                "dimension",
                "width",
                "height",
                "pixel",
                "resolution",
                "longest side",
                "px",
                "尺寸",
                "像素",
                "分辨率",
                "宽度",
                "高度",
            ])
        {
            return Some(Rejection::Dimensions);
        }
        let count = count_hint(&text);
        if count.is_some()
            || has(&[
                "too many images",
                "too many input images",
                "max images",
                "图片过多",
                "图像过多",
            ])
            || (limit
                && has(&[
                    "number of images",
                    "image count",
                    "image limit",
                    "图片数量",
                    "图像数量",
                    "张图片",
                    "张图像",
                ]))
        {
            return Some(Rejection::Count(count));
        }
        let byte_unit = text
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|unit| matches!(unit, "mb" | "mib" | "kb" | "kib" | "bytes"));
        if limit
            && (byte_unit
                || has(&[
                    "image too large",
                    "image is too large",
                    "image too big",
                    "image exceeds",
                    "image size",
                    "image data",
                    "图片过大",
                    "图像过大",
                    "图片大小",
                    "图像大小",
                ]))
        {
            return Some(Rejection::Size);
        }
    }
    (api.status == Some(413) || api.kind == ApiErrorKind::RequestTooLarge)
        .then_some(Rejection::Body)
}

impl LlmError {
    /// 摘要请求遇到确定的图片限制时可直接换用无附件视图。一般 413 仍走容量恢复。
    pub fn is_image_limit(&self) -> bool {
        self.api_error().is_some_and(ApiError::is_image_limit)
    }
}

impl ApiError {
    pub(crate) fn is_image_limit(&self) -> bool {
        matches!(
            rejection(self),
            Some(Rejection::Count(_) | Rejection::Dimensions | Rejection::Size)
        )
    }
}

/// 一次推理使用的图片上限。只影响发送副本，不写入配置或历史。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    pub(super) count: usize,
    pub(super) edge: u32,
    pub(super) bytes: usize,
    pub(super) total: usize,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            count: usize::MAX,
            edge: MAX_DIMENSION,
            bytes: MAX_IMAGE_BYTES,
            total: MAX_REQUEST_IMAGE_BYTES,
        }
    }
}

impl ImageLimits {
    /// 依据实际发出的图片而非原图缩减。最新用户直接提交的图片不允许自动省略。
    pub fn reduced(mut self, error: &LlmError, sent: RequestDiagnostics) -> Option<Self> {
        if sent.images == 0 {
            return None;
        }
        match rejection(error.api_error()?)? {
            Rejection::Count(hint) => {
                if hint.is_some_and(|limit| sent.user_images > limit) {
                    return None;
                }
                let keep = hint.filter(|n| *n < sent.images).unwrap_or_else(|| {
                    if self.count == usize::MAX {
                        sent.images / 2
                    } else {
                        1
                    }
                });
                self.count = keep.max(sent.user_images).max(1);
                if self.count >= sent.images {
                    return None;
                }
            }
            kind @ (Rejection::Dimensions | Rejection::Size) => {
                if sent.longest_image_edge <= 1 {
                    return None;
                }
                self.edge = (sent.longest_image_edge / 2).min(2048);
                if kind == Rejection::Size && sent.largest_image_bytes > 2048 {
                    self.bytes = self.bytes.min(sent.largest_image_bytes / 2);
                }
            }
            Rejection::Body => {
                // 极小图继续挤压没有意义；交给原有的上下文容量恢复。
                let inline = sent.images - sent.remote_images;
                if sent.image_bytes <= inline * 2048 {
                    return None;
                }
                self.total = sent.image_bytes / 2;
            }
        }
        Some(self)
    }

    /// 413 的总预算还受本次文本和工具大小影响，不能当成模型固定限制。
    pub fn reusable(self) -> Self {
        Self {
            total: MAX_REQUEST_IMAGE_BYTES,
            ..self
        }
    }

    /// 按出现顺序精确移除超出的张数，包括 URL 和工具截图，不移除消息本身或工具回执。
    pub(super) fn limit_count(
        self,
        messages: &mut [Message],
        indices: &[usize],
        latest: usize,
        total: usize,
    ) {
        let mut remove = total.saturating_sub(self.count);
        for &index in indices {
            if remove == 0 {
                break;
            }
            let message = &mut messages[index];
            if index == latest && message.role == Role::User {
                continue;
            }
            for part in &mut message.content {
                if remove == 0 {
                    break;
                }
                match part {
                    ContentPart::Image { .. } => {
                        *part = ContentPart::Text(
                            "[Image omitted to fit the upstream image count limit]".into(),
                        );
                        remove -= 1;
                    }
                    ContentPart::ToolResult(result) if !result.images.is_empty() => {
                        let n = remove.min(result.images.len());
                        result.images.drain(..n);
                        remove -= n;
                        append_note(
                            &mut result.content,
                            "[Tool images omitted to fit the upstream image count limit; re-read if needed]",
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}
