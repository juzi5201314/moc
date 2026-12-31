//! 图片视觉 token 计费与显式历史归档的图片清除。
//!
//! HTTP 请求图片压缩与字节预算统一由 moc-llm 发送边界处理；这里不再按估算体积静默删图。
use moc_llm::{ContentPart, ImageDetail, ImageSource, Message, Protocol};

/// 远端 URL 或无法解析头部的图片回退估算值（对齐 OpenAI 2×2 tile / Grok Build 基准）。
pub const IMAGE_TOKEN_ESTIMATE: u64 = 765;
const USER_IMAGE_PLACEHOLDER: &str =
    "[Earlier image removed during history compaction; provide it again if needed]";
const TOOL_IMAGE_NOTE: &str =
    "[Image in tool result removed during history compaction; do not describe it from memory]";

/// 按图片真实像素尺寸与目标协议估算视觉 token；无法读取尺寸时回退到 [`IMAGE_TOKEN_ESTIMATE`]。
pub fn image_tokens(
    source: &ImageSource,
    detail: Option<ImageDetail>,
    protocol: Option<Protocol>,
) -> u64 {
    if matches!(detail, Some(ImageDetail::Low))
        && matches!(
            protocol,
            None | Some(Protocol::OpenAiChat | Protocol::OpenAiResponses)
        )
    {
        return 85;
    }
    let Some((width, height)) = moc_llm::image_dimensions(source) else {
        return IMAGE_TOKEN_ESTIMATE;
    };
    dimensions_tokens(width, height, detail, protocol)
}

/// 按已解析的发送尺寸与协议公式计算视觉 token。
pub fn dimensions_tokens(
    width: u32,
    height: u32,
    detail: Option<ImageDetail>,
    protocol: Option<Protocol>,
) -> u64 {
    if width == 0 || height == 0 {
        return IMAGE_TOKEN_ESTIMATE;
    }
    match protocol {
        Some(Protocol::AnthropicMessages) => anthropic_image_tokens(width, height),
        Some(Protocol::GeminiGenerateContent) => gemini_image_tokens(width, height),
        None | Some(Protocol::OpenAiChat | Protocol::OpenAiResponses) => {
            if matches!(detail, Some(ImageDetail::Low)) {
                85
            } else {
                openai_image_tokens(width, height)
            }
        }
    }
}

/// Anthropic 官方公式：最长边 ≤ 1568 且总像素 ≤ 1.15MP 等比缩放后 `ceil(w * h / 750)`。
fn anthropic_image_tokens(width: u32, height: u32) -> u64 {
    const MAX_EDGE: f64 = 1568.0;
    const MAX_AREA: f64 = 1_150_000.0;
    let w = f64::from(width);
    let h = f64::from(height);
    let scale = (MAX_EDGE / w.max(h))
        .min((MAX_AREA / (w * h)).sqrt())
        .min(1.0);
    let sw = (w * scale).floor().max(1.0) as u64;
    let sh = (h * scale).floor().max(1.0) as u64;
    sw.saturating_mul(sh).div_ceil(750).max(1)
}

/// OpenAI Vision high-detail 公式：先缩至 2048×2048 内，再令短边 ≤ 768，按 512×512 切片计 `85 + 170 * tiles`。
fn openai_image_tokens(width: u32, height: u32) -> u64 {
    let mut w = f64::from(width);
    let mut h = f64::from(height);
    if w > 2048.0 || h > 2048.0 {
        let scale = 2048.0 / w.max(h);
        w = (w * scale).floor().max(1.0);
        h = (h * scale).floor().max(1.0);
    }
    let short = w.min(h);
    if short > 768.0 {
        let scale = 768.0 / short;
        w = (w * scale).floor().max(1.0);
        h = (h * scale).floor().max(1.0);
    }
    let tiles_x = (w as u64).div_ceil(512).max(1);
    let tiles_y = (h as u64).div_ceil(512).max(1);
    85u64.saturating_add(170u64.saturating_mul(tiles_x.saturating_mul(tiles_y)))
}

/// Gemini 官方视觉切片公式：双边均 ≤ 384 固定 258；否则按 768×768 切片每片 258。
fn gemini_image_tokens(width: u32, height: u32) -> u64 {
    if width <= 384 && height <= 384 {
        return 258;
    }
    let tiles_x = u64::from(width).div_ceil(768).max(1);
    let tiles_y = u64::from(height).div_ceil(768).max(1);
    258u64.saturating_mul(tiles_x.saturating_mul(tiles_y))
}

/// 仅修改回放副本。路径和工具回执正文已在独立文本块中，不依赖媒体文件仍可读取。
pub(crate) fn omit_media(message: &mut Message) {
    if !message.content.has_images() && !message.content.has_media() {
        return;
    }
    for part in &mut message.content {
        match part {
            ContentPart::Image { .. } => {
                *part = ContentPart::Text("[Image omitted from context]".into())
            }
            ContentPart::Media(media) => {
                let kind = if media.is_video() { "Video" } else { "Audio" };
                *part = ContentPart::Text(format!("[{kind} omitted from context]"));
            }
            ContentPart::ToolResult(result) if !result.images.is_empty() => {
                result.images.clear();
                result
                    .content
                    .push_str("\n[Tool images omitted from context; re-read if needed]");
            }
            _ => {}
        }
    }
}

/// 仅扫描上次操作之后新增的记录，包括可能在后续压缩中被重新引用的用户输入。
pub(crate) fn pending_media(state: &crate::session::state::SessionState) -> usize {
    state.transcript[state.media_start..]
        .iter()
        .filter(|e| {
            e.in_context() && (e.message.content.has_images() || e.message.content.has_media())
        })
        .map(|e| {
            e.message.content.with_parts(|parts| {
                parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Image { .. } | ContentPart::Media(_) => 1,
                        ContentPart::ToolResult(result) => result.images.len(),
                        _ => 0,
                    })
                    .sum::<usize>()
            })
        })
        .sum()
}

pub fn strip_images(message: &mut Message) -> usize {
    match message.role {
        moc_llm::Role::User => {
            let mut evicted = 0;
            for part in &mut message.content {
                if matches!(part, ContentPart::Image { .. }) {
                    *part = ContentPart::Text(USER_IMAGE_PLACEHOLDER.into());
                    evicted += 1;
                }
            }
            evicted
        }
        moc_llm::Role::Tool => {
            let mut evicted = 0;
            for part in &mut message.content {
                if let ContentPart::ToolResult(result) = part
                    && !result.images.is_empty()
                {
                    evicted += result.images.len();
                    result.images.clear();
                    if !result.content.contains(TOOL_IMAGE_NOTE) {
                        result.content.push('\n');
                        result.content.push_str(TOOL_IMAGE_NOTE);
                    }
                }
            }
            evicted
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_compaction_keeps_text_and_marks_removed_images() {
        let source = moc_llm::ImageSource::Url("https://example.com/image.png".into());
        let mut message = Message::tool_result_with_images("id", "正文", false, vec![source]);
        let original = message.clone();
        assert_eq!(strip_images(&mut message), 1);
        assert_eq!(strip_images(&mut message), 0);
        assert_eq!(original.tool_results().next().unwrap().images.len(), 1);
        let result = message.tool_results().next().unwrap();
        assert!(result.content.starts_with("正文"));
        assert!(result.content.contains("history compaction"));
    }

    #[test]
    fn image_tokens_price_real_png_dimensions_per_protocol() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        // 构造合法 1024×1024 PNG 头部（PNG 签名 + IHDR + 空 IDAT + IEND），校验头解码与三协议视觉公式。
        let mut png_bytes = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        let push_chunk = |out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]| {
            let mut crc = flate2::Crc::new();
            crc.update(chunk_type);
            crc.update(data);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(chunk_type);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        };
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&1024u32.to_be_bytes());
        ihdr.extend_from_slice(&1024u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        push_chunk(&mut png_bytes, b"IHDR", &ihdr);
        push_chunk(&mut png_bytes, b"IDAT", &[]);
        push_chunk(&mut png_bytes, b"IEND", &[]);
        let source = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: STANDARD.encode(png_bytes),
        };
        assert_eq!(moc_llm::image_dimensions(&source), Some((1024, 1024)));
        // OpenAI high: 1024×1024 缩至短边 768 → 768×768 → 2×2 tiles → 85 + 170*4 = 765。
        assert_eq!(
            image_tokens(
                &source,
                Some(ImageDetail::High),
                Some(Protocol::OpenAiResponses)
            ),
            765
        );
        // OpenAI low 固定 85。
        assert_eq!(
            image_tokens(&source, Some(ImageDetail::Low), Some(Protocol::OpenAiChat)),
            85
        );
        // Anthropic: ceil(1024*1024 / 750) = 1399。
        assert_eq!(
            image_tokens(&source, None, Some(Protocol::AnthropicMessages)),
            1399
        );
        // Gemini: >384 → ceil(1024/768) * ceil(1024/768) * 258 = 4 * 258 = 1032。
        assert_eq!(
            image_tokens(&source, None, Some(Protocol::GeminiGenerateContent)),
            1032
        );
        // 远端 URL 回退默认估值。
        assert_eq!(
            image_tokens(
                &ImageSource::Url("https://example.invalid/pic.png".into()),
                None,
                Some(Protocol::AnthropicMessages),
            ),
            IMAGE_TOKEN_ESTIMATE
        );
    }
}
