//! 图片请求策略：覆盖历史/当前消息、工具图片及真实线上预算。
use super::*;
use crate::{Message, Role, ToolCall};

fn normalize(source: &ImageSource, budget: usize) -> Result<ImageSource, LlmError> {
    super::normalize(source, budget, MAX_DIMENSION).map(|(image, _)| image)
}

fn rejection(status: u16, message: &str) -> LlmError {
    LlmError::Api(
        crate::ApiError::new(
            Some(status),
            crate::ApiErrorKind::from_status(status),
            message,
            "",
        )
        .into(),
    )
}

#[test]
fn adapt_size_without_reusing_larger_cached_images_or_mutating_history() {
    let cache = ImageCache::default();
    let original = request(vec![png(320, 640, true)]);
    for protocol in [
        crate::Protocol::OpenAiChat,
        crate::Protocol::OpenAiResponses,
        crate::Protocol::AnthropicMessages,
        crate::Protocol::GeminiGenerateContent,
    ] {
        let cfg = LlmConfig {
            protocol,
            ..Default::default()
        };
        let before = prepare(&cache, &cfg, &original, true).unwrap();
        for (status, reason) in [
            (422, "Image dimensions exceed the allowed maximum"),
            (400, "image_too_large"),
            (413, "Payload too large"),
        ] {
            let mut retry = original.clone();
            retry.options.image_limits = ImageLimits::default()
                .reduced(&rejection(status, reason), before.diagnostics)
                .unwrap();
            let after = prepare(&cache, &cfg, &retry, true).unwrap();
            assert_eq!(after.diagnostics.images, 1);
            if status == 422 {
                let ContentPart::Image { source, .. } =
                    &after.request.as_ref().unwrap().messages[0].content[0]
                else {
                    panic!()
                };
                assert_eq!(image_dimensions(source), Some((160, 320)));
            } else {
                assert!(after.diagnostics.image_bytes <= before.diagnostics.image_bytes / 2);
            }
        }
        assert_eq!(
            prepare(&cache, &cfg, &original, true)
                .unwrap()
                .diagnostics
                .image_bytes,
            before.diagnostics.image_bytes
        );
    }
}

#[test]
fn count_limit_protects_user_and_keeps_recent_tool_images() {
    let cache = ImageCache::default();
    let cfg = LlmConfig::default();
    let url = |n: u8| ImageSource::Url(format!("https://example.invalid/{n}.png"));
    let mut req = request(vec![url(1)]);
    req.messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentPart::ToolCall(ToolCall {
            id: "call".into(),
            name: "read".into(),
            arguments: "{}".into(),
        })]
        .into(),
    });
    req.messages.push(Message::tool_result_with_images(
        "call",
        "text",
        false,
        vec![url(2), url(3)],
    ));
    let before = prepare(&cache, &cfg, &req, true).unwrap();
    for (status, message) in [
        (400, "Invalid image format"),
        (400, "Image URL not found"),
        (429, "Too many images"),
        (403, "Image limit"),
        (524, "Image too large"),
    ] {
        assert!(
            ImageLimits::default()
                .reduced(&rejection(status, message), before.diagnostics)
                .is_none()
        );
    }
    let limit = rejection(400, "A maximum of 2 images is allowed");
    req.options.image_limits = ImageLimits::default()
        .reduced(&limit, before.diagnostics)
        .unwrap();
    let after = prepare(&cache, &cfg, &req, true).unwrap();
    assert_eq!(after.diagnostics.images, 2);
    let wire = after.request.unwrap();
    let tool = wire.messages[2].tool_results().next().unwrap();
    assert!(tool.content.contains("text") && tool.content.contains("omitted"));
    assert_eq!(tool.images, [url(3)]);
    assert_eq!(
        req.messages[2].tool_results().next().unwrap().images.len(),
        2
    );
}
fn png(width: u32, height: u32, alpha: bool) -> ImageSource {
    let image = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
            (x % 251) as u8,
            (y % 251) as u8,
            ((x + y) % 251) as u8,
            if alpha { 100 } else { 255 },
        ])
    });
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(bytes.into_inner()),
    }
}

fn request(images: Vec<ImageSource>) -> ChatRequest {
    ChatRequest {
        messages: images
            .into_iter()
            .map(|source| Message {
                role: Role::User,
                content: vec![ContentPart::Image {
                    source,
                    detail: None,
                }]
                .into(),
            })
            .collect(),
        max_output_tokens: Some(100),
        ..Default::default()
    }
}

#[test]
fn fifteen_images_keep_every_occurrence_and_original_history() {
    let cache = ImageCache::default();
    let image = png(360, 460, false);
    let original = request(vec![image; 15]);
    let snapshot = original.clone();
    for protocol in [
        crate::Protocol::OpenAiChat,
        crate::Protocol::OpenAiResponses,
        crate::Protocol::AnthropicMessages,
        crate::Protocol::GeminiGenerateContent,
    ] {
        let cfg = LlmConfig {
            protocol,
            ..Default::default()
        };
        let prepared = prepare(&cache, &cfg, &original, true).unwrap();
        assert_eq!(prepared.diagnostics.images, 15);
        assert_eq!(prepared.diagnostics.history_images, 14);
        assert!(prepared.diagnostics.image_bytes <= MAX_REQUEST_IMAGE_BYTES);
        assert!(prepared.encoded.body.len() <= DEFAULT_MAX_REQUEST_BYTES);
        assert_eq!(original, snapshot);
    }
}

#[test]
fn budget_counts_duplicates_and_reserves_text_tools_and_envelope() {
    moc_i18n::set_locale("zh");
    let cache = ImageCache::default();
    let cfg = LlmConfig::default();
    let image = png(80, 120, true);
    let mut req = request(vec![image.clone(); 5]);
    req.messages
        .insert(0, Message::system("长指令".repeat(100)));
    let normal = prepare(&cache, &cfg, &req, true).unwrap();
    assert_eq!(normal.diagnostics.images, 5);
    req.options.max_request_bytes = Some(100);
    let error = prepare(&cache, &cfg, &req, true).unwrap_err();
    assert!(error.to_string().contains("请求体"));
    assert!(error.to_string().contains("未发送"));
    assert_eq!(req.messages.len(), 6);
}

#[test]
fn small_gateway_does_not_silently_drop_even_the_latest_image() {
    moc_i18n::set_locale("zh");
    let cache = ImageCache::default();
    let mut req = request(vec![png(180, 240, true)]);
    req.options.max_request_bytes = Some(400);
    let error = prepare(&cache, &LlmConfig::default(), &req, false).unwrap_err();
    assert!(error.to_string().contains("未发送"));
    assert!(matches!(
        req.messages[0].content[0],
        ContentPart::Image { .. }
    ));
}

#[test]
fn transparent_image_keeps_alpha_and_tall_image_keeps_aspect_ratio() {
    let source = png(40, 400, true);
    let result = normalize(&source, 500 * 1024).unwrap();
    let ImageSource::Base64 { data, .. } = result else {
        panic!()
    };
    let decoded = image::load_from_memory(&STANDARD.decode(data).unwrap()).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (40, 400));
    assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 100);
    let (width, height) = dimensions(1000, 8000);
    assert!(width * height <= MAX_PIXELS);
    assert!((height as f64 / width as f64 - 8.0).abs() < 0.02);
    assert!(width > 500, "长截图不能按 1568px 长边缩到不可辨认");
    // 仅解码头部读取真实尺寸并套用发送缩放上限。
    assert_eq!(image_dimensions(&png(40, 400, true)), Some((40, 400)));
    assert_eq!(
        image_dimensions(&png(2000, 2000, false)),
        Some(dimensions(2000, 2000))
    );
    assert_eq!(
        image_dimensions(&ImageSource::Url("https://example.invalid/a.png".into())),
        None
    );
}

#[test]
fn cache_reuses_variants_across_drifted_budgets() {
    let cache = ImageCache::default();
    let source = png(400, 500, false);
    let first = cache.normalize(&source, 500 * 1024).unwrap();
    let decoded = decoded_len(&first);
    // 预算落在已有变体的 [decoded, limit] 区间内：复用而非重压缩。
    assert_eq!(cache.normalize(&source, decoded).unwrap(), first);
    assert_eq!(cache.normalize(&source, 500 * 1024).unwrap(), first);
    let cache = cache.0.lock().unwrap();
    let entry = cache.entries.values().next().unwrap();
    assert_eq!(entry.variants.len(), 1);
    assert_eq!(entry.variants[0].limit, 500 * 1024);
}

#[test]
fn malformed_image_fails_locally_instead_of_sending_original() {
    moc_i18n::set_locale("zh");
    let req = request(vec![ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(b"broken"),
    }]);
    let error = prepare(&ImageCache::default(), &LlmConfig::default(), &req, true).unwrap_err();
    assert!(error.to_string().contains("图片"));
}

#[test]
fn allocation_spends_small_images_first_and_counts_every_occurrence() {
    let lengths = [400, 400_000, 400_000, 400_000, 400_000];
    let caps = allocate(&lengths, 800_400);
    assert_eq!(caps, [300, 150_000, 150_000, 150_000, 150_000]);
    assert!(caps.iter().map(|n| n.div_ceil(3) * 4).sum::<usize>() <= 800_400);
    let fifteen = allocate(&[700_000; 15], MAX_REQUEST_IMAGE_BYTES);
    assert_eq!(fifteen.len(), 15);
    assert!(fifteen.iter().all(|&cap| cap > 400 * 1024));
    assert!(fifteen.iter().map(|n| n.div_ceil(3) * 4).sum::<usize>() <= MAX_REQUEST_IMAGE_BYTES);
}

#[test]
fn tight_budget_reencodes_five_images_without_dropping_or_shrinking() {
    let mut state = 12345u32;
    let image = image::RgbImage::from_fn(96, 96, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgb([state as u8, (state >> 8) as u8, (state >> 16) as u8])
    });
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    let source = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(bytes.into_inner()),
    };
    let mut req = request(Vec::new());
    req.messages.push(Message {
        role: Role::User,
        content: (0..5)
            .map(|_| ContentPart::Image {
                source: source.clone(),
                detail: None,
            })
            .collect::<Vec<_>>()
            .into(),
    });
    req.options.max_request_bytes = Some(100_000);
    let prepared = prepare(&ImageCache::default(), &LlmConfig::default(), &req, true).unwrap();
    assert_eq!(prepared.diagnostics.images, 5);
    assert_eq!(prepared.diagnostics.history_images, 0);
    assert!(prepared.encoded.body.len() <= 100_000);
    assert!(prepared.diagnostics.original_image_bytes > 100_000);
    for source in prepared
        .request
        .as_ref()
        .expect("prepare() 保留请求副本")
        .messages[0]
        .content
        .iter()
        .flat_map(sources)
    {
        let (_, data) = inline(source).unwrap().unwrap();
        let decoded = image::load_from_memory(&STANDARD.decode(data).unwrap()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (96, 96));
    }
}

#[test]
fn inspection_matches_the_prepared_wire_image() {
    let req = request(vec![png(400, 500, false)]);
    let cfg = LlmConfig::default();
    let wire = prepare(&ImageCache::default(), &cfg, &req, true).unwrap();
    let inspection = crate::Client::new()
        .inspect_request(&cfg, &req, true)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&wire.encoded.body).unwrap(),
        inspection.body
    );
}

#[test]
fn tool_images_and_data_urls_use_the_same_preprocessor() {
    let source = png(80, 100, false);
    let ImageSource::Base64 { media_type, data } = &source else {
        panic!()
    };
    let mut req = request(vec![ImageSource::Url(format!(
        "data:{media_type};base64,{data}"
    ))]);
    req.messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentPart::ToolCall(ToolCall {
            id: "call_1".into(),
            name: "screenshot".into(),
            arguments: "{}".into(),
        })]
        .into(),
    });
    req.messages.push(Message::tool_result_with_images(
        "call_1",
        "截图",
        false,
        vec![source],
    ));
    let prepared = prepare(&ImageCache::default(), &LlmConfig::default(), &req, true).unwrap();
    assert_eq!(prepared.diagnostics.images, 2);
    assert_eq!(prepared.diagnostics.remote_images, 0);
    assert!(prepared.diagnostics.image_bytes > 0);
}

#[test]
fn alpha_over_125kib_prefers_png_and_base64_allows_whitespace() {
    // 生成 >125 KiB 且 ≤512 KiB 的含真实透明通道 PNG，验证优先保留 PNG 而非转 WebP 或 JPEG。
    let mut state = 0x9E37_79B9u32;
    let img = image::RgbaImage::from_fn(260, 260, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgba([state as u8, (state >> 8) as u8, (state >> 16) as u8, 180])
    });
    let mut raw = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut raw, ImageFormat::Png)
        .unwrap();
    let raw = raw.into_inner();
    assert!(
        raw.len() > 125 * 1024 && raw.len() <= ALPHA_PNG_PREFER_BYTES,
        "测试夹具需位于 (125 KiB, 512 KiB]，实际 {}",
        raw.len()
    );
    let source = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(&raw),
    };
    let normalized = normalize(&source, MAX_IMAGE_BYTES).unwrap();
    let ImageSource::Base64 { media_type, data } = normalized else {
        panic!("预期 Base64 输出");
    };
    assert_eq!(media_type, "image/png");
    let decoded = image::load_from_memory(&STANDARD.decode(&data).unwrap()).unwrap();
    assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 180);

    // 兼容按 MIME 折行的 Base64，且透传结果不含空白；损坏图片在预检阶段即报错。
    let small = png(16, 16, false);
    let ImageSource::Base64 {
        media_type: small_mime,
        data: small_data,
    } = small
    else {
        panic!()
    };
    let wrapped = small_data
        .as_bytes()
        .chunks(20)
        .map(|chunk| std::str::from_utf8(chunk).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n");
    let wrapped_source = ImageSource::Base64 {
        media_type: small_mime,
        data: wrapped,
    };
    validate_image(&wrapped_source).expect("含换行的合法 Base64 应通过校验");
    let ImageSource::Base64 { data: clean, .. } =
        normalize(&wrapped_source, MAX_IMAGE_BYTES).unwrap()
    else {
        panic!()
    };
    assert!(!clean.bytes().any(|b| b.is_ascii_whitespace()));
    assert!(
        validate_image(&ImageSource::Base64 {
            media_type: "image/png".into(),
            data: STANDARD.encode(b"not-a-png"),
        })
        .is_err()
    );
}

#[test]
fn inspect_image_bytes_and_tool_preview_downscale_large_images() {
    let big = image::RgbaImage::from_fn(1600, 900, |x, y| {
        image::Rgba([(x % 251) as u8, (y % 251) as u8, ((x + y) % 251) as u8, 255])
    });
    let mut raw = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(big)
        .write_to(&mut raw, ImageFormat::Png)
        .unwrap();
    let bytes = raw.into_inner();

    let info = inspect_image_bytes(&bytes, Some("image/jpeg"));
    assert_eq!(info.mime_type, "image/png");
    assert_eq!(info.extension, "png");
    assert_eq!(info.width, Some(1600));
    assert_eq!(info.height, Some(900));

    let preview = make_tool_preview_image(&bytes, Some("image/png")).expect("应生成轻量预览图");
    let ImageSource::Base64 { media_type, data } = preview else {
        panic!("预览图应为 Base64")
    };
    assert!(matches!(
        media_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp"
    ));
    let decoded_bytes = STANDARD.decode(&data).unwrap();
    assert!(decoded_bytes.len() <= 350 * 1024);
    let preview_info = inspect_image_bytes(&decoded_bytes, Some(&media_type));
    assert!(preview_info.width.unwrap() <= 1024);
    assert!(preview_info.height.unwrap() <= 1024);
}

#[test]
fn large_1080p_rgba_screenshot_flattens_to_compact_jpeg_within_1mib() {
    // 复现 1920×1080 含透明通道的高熵 RGBA PNG（无损 PNG 与无损 WebP 均远超 1 MiB）：
    // 新策略应将其在原分辨率下铺底转为紧凑 JPEG，避免旧版在 1344×756 直接失败卡死会话。
    let mut state = 0x1234_5678u32;
    let img = image::RgbaImage::from_fn(1920, 1080, |x, y| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        // 边缘带半透明圆角阴影，主体为带噪声纹理（防止无损压小）。
        let alpha = if x < 16 || y < 16 { 180 } else { 255 };
        image::Rgba([
            ((x * 3 + (state & 0x3f)) & 0xff) as u8,
            ((y * 5 + ((state >> 8) & 0x3f)) & 0xff) as u8,
            (((x ^ y) + ((state >> 16) & 0x3f)) & 0xff) as u8,
            alpha,
        ])
    });
    let mut raw = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut raw, ImageFormat::Png)
        .unwrap();
    let raw = raw.into_inner();
    assert!(
        raw.len() > MAX_IMAGE_BYTES,
        "测试夹具原始 PNG 应大于 1 MiB，实际 {}",
        raw.len()
    );
    let source = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(&raw),
    };
    let normalized = normalize(&source, MAX_IMAGE_BYTES).expect("1080p 透明图必须可规范化发送");
    let ImageSource::Base64 { media_type, data } = normalized else {
        panic!("预期 Base64 输出");
    };
    let out_bytes = STANDARD.decode(&data).unwrap();
    assert_eq!(media_type, "image/jpeg");
    assert!(
        out_bytes.len() <= MAX_IMAGE_BYTES,
        "压缩结果不应超 1 MiB，实际 {}",
        out_bytes.len()
    );
    let decoded = image::load_from_memory(&out_bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1920, 1080));
}

#[test]
fn light_foreground_alpha_image_flattens_onto_dark_background() {
    // 浅色前景（白字/白图标）配透明背景：超无损预算铺底转 JPEG 时应选深底，防止前景隐身。
    let mut state = 0xCAFE_BABEu32;
    let img = image::RgbaImage::from_fn(240, 240, |x, y| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        if (60..180).contains(&x) && (60..180).contains(&y) {
            let jitter = (state & 0x0f) as u8;
            image::Rgba([240 + jitter, 240 + jitter, 240 + jitter, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let mut raw = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut raw, ImageFormat::Png)
        .unwrap();
    let source = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(raw.into_inner()),
    };
    // 给一个小于无损 PNG/WebP 但足够 JPEG 的预算，迫使其走铺底转 JPEG 路径。
    let normalized = normalize(&source, 8 * 1024).unwrap();
    let ImageSource::Base64 { media_type, data } = normalized else {
        panic!("预期 Base64 输出");
    };
    assert_eq!(media_type, "image/jpeg");
    let decoded = image::load_from_memory(&STANDARD.decode(&data).unwrap())
        .unwrap()
        .to_rgb8();
    let corner = decoded.get_pixel(5, 5).0;
    let center = decoded.get_pixel(120, 120).0;
    assert!(
        corner[0] < 80 && corner[1] < 80 && corner[2] < 80,
        "浅色透明图铺底应为深色背景，实际角落像素 {corner:?}"
    );
    assert!(
        center[0] > 200 && center[1] > 200 && center[2] > 200,
        "浅色前景应保持明亮可见，实际中心像素 {center:?}"
    );
}

#[test]
fn tight_budget_uses_adaptive_downscale_and_reports_capacity_error_when_impossible() {
    let mut state = 0x55AA_1122u32;
    let img = image::RgbImage::from_fn(640, 640, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgb([state as u8, (state >> 8) as u8, (state >> 16) as u8])
    });
    let mut raw = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(img)
        .write_to(&mut raw, ImageFormat::Png)
        .unwrap();
    let source = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(raw.into_inner()),
    };
    // 12 KiB 预算对 640×640 满屏噪声而言需突破 70% 缩放才能装下。
    let normalized = normalize(&source, 12 * 1024).expect("动态缩放应将复杂图压入 12 KiB");
    let ImageSource::Base64 { data, .. } = normalized else {
        panic!("预期 Base64 输出");
    };
    let out_bytes = STANDARD.decode(&data).unwrap();
    assert!(out_bytes.len() <= 12 * 1024);
    let decoded = image::load_from_memory(&out_bytes).unwrap();
    assert!(
        decoded.width() < 448,
        "应突破 70% 边长下限，实际宽度 {}",
        decoded.width()
    );

    // 极端不可能装入任何图片的预算（100 B）应返回容量错误而非编码错误。
    let err = normalize(&source, 100).unwrap_err();
    assert!(
        matches!(err, LlmError::RequestTooLarge(_)) && err.is_capacity_error(),
        "预算不足应归类为 RequestTooLarge，实际 {err:?}"
    );
}

#[test]
fn broken_or_oversized_history_images_degrade_in_wire_copy_without_blocking_session() {
    let broken = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(b"corrupted-history-image"),
    };
    let valid = png(120, 120, false);

    // 场景 A：历史消息与历史工具结果里残留损坏图片，当前最新用户消息合法 -> 仅在请求副本中剥离历史坏图。
    let mut req = ChatRequest {
        messages: vec![
            Message {
                role: Role::User,
                content: vec![ContentPart::Image {
                    source: broken.clone(),
                    detail: None,
                }]
                .into(),
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentPart::ToolCall(ToolCall {
                    id: "call_hist".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                })]
                .into(),
            },
            Message::tool_result_with_images("call_hist", "读图", false, vec![broken]),
            Message {
                role: Role::User,
                content: vec![ContentPart::Image {
                    source: valid.clone(),
                    detail: None,
                }]
                .into(),
            },
        ],
        max_output_tokens: Some(100),
        ..Default::default()
    };
    let snapshot = req.clone();
    let prepared = prepare(&ImageCache::default(), &LlmConfig::default(), &req, true)
        .expect("历史损坏图片不应阻断后续正常对话");
    assert_eq!(req, snapshot, "原始会话请求不得被就地篡改");
    assert_eq!(prepared.diagnostics.images, 1, "应保留当前轮合法图片");
    assert_eq!(prepared.diagnostics.history_images, 0);
    let wire = prepared.request.as_ref().unwrap();
    assert!(wire.messages[0].text().contains("omitted"));
    assert!(
        wire.messages[2]
            .tool_results()
            .next()
            .unwrap()
            .images
            .is_empty()
    );
    assert!(
        wire.messages[2]
            .tool_results()
            .next()
            .unwrap()
            .content
            .contains("omitted")
    );

    // 场景 B：多条历史大图加当前图超出严格 max_request_bytes -> 从最旧历史开始剥离，保住当前轮图片。
    let mut state = 0x7788_99AAu32;
    let noisy = image::RgbImage::from_fn(200, 200, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgb([state as u8, (state >> 8) as u8, (state >> 16) as u8])
    });
    let mut noisy_raw = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(noisy)
        .write_to(&mut noisy_raw, ImageFormat::Png)
        .unwrap();
    let noisy_src = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: STANDARD.encode(noisy_raw.into_inner()),
    };
    // 场景 B：多条历史大图加当前图超出连全员缩至最低边长都无法容纳的 max_request_bytes ->
    // 应从最旧历史开始剥离，保住当前轮图片。
    req = request(vec![noisy_src; 6]);
    req.options.max_request_bytes = Some(4_500);
    let prepared = prepare(&ImageCache::default(), &LlmConfig::default(), &req, true)
        .expect("历史超量积图应自动退让以保住当前轮图片");
    assert!(prepared.encoded.body.len() <= 4_500);
    let wire = prepared.request.as_ref().unwrap();
    assert!(
        matches!(wire.messages[5].content[0], ContentPart::Image { .. }),
        "最新当前轮图片必须完整保留"
    );
    assert!(
        wire.messages[0].text().contains("omitted"),
        "最旧历史图片应先退让为占位说明"
    );
}
