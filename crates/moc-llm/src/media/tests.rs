use super::*;
use crate::{Message, codec};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

async fn request(extension: &str) -> ChatRequest {
    let file = std::env::temp_dir().join(format!("moc-media-{}.{extension}", std::process::id()));
    std::fs::write(&file, b"abc").unwrap();
    let media = local(&file, 3).await.unwrap();
    let mut message = Message::user_text("Describe this recording");
    message.content.push(ContentPart::Media(Box::new(media)));
    ChatRequest {
        messages: vec![message],
        ..Default::default()
    }
}

async fn body(
    client: &Client,
    cache: &UploadCache,
    cfg: &LlmConfig,
    original: &ChatRequest,
) -> Value {
    let before = serde_json::to_value(original).unwrap();
    let media = cache.prepare(client, cfg, original).await.unwrap();
    assert_eq!(serde_json::to_value(original).unwrap(), before);
    let encoder = codec::Encoder {
        cfg,
        stream: true,
        media: media.blocks(),
    };
    serde_json::from_slice(&encoder.encode(original).unwrap().body).unwrap()
}

fn file(req: &ChatRequest) -> &str {
    let ContentPart::Media(media) = &req.messages[0].content[1] else {
        panic!()
    };
    &media.path
}

#[test]
fn prepared_media_survives_removed_earlier_messages() {
    let earlier = Media {
        path: "earlier.wav".into(),
        size: 1,
        sha256: "a".into(),
    };
    let later = Media {
        path: "later.wav".into(),
        size: 1,
        sha256: "b".into(),
    };
    let prepared = PreparedMedia {
        blocks: vec![
            (earlier, json!({"file_id":"first"})),
            (later.clone(), json!({"file_id":"second"})),
        ],
    };

    assert_eq!(
        prepared.blocks().next(&later).unwrap(),
        json!({"file_id":"second"})
    );
}

#[test]
fn video_view_limits_the_source_window_and_modalities() {
    let mut args = json!({"source_ref":format!("video_{}", "a".repeat(64)),"modalities":[]});
    assert!(video::VideoView::parse(args.clone(), false).is_ok());
    for invalid in [
        json!({"file_id":"file-secret"}),
        json!({"source_ref":"/tmp/anything.mp4"}),
        json!({"start":-1}),
        json!({"start":5,"end":5}),
        json!({"end":10801}),
        json!({"fps":0}),
        json!({"fps":61}),
        json!({"resolution":15}),
        json!({"resolution":{"width":300,"height":2049}}),
        json!({"cursor":""}),
        json!({"modalities":["audio"]}),
        json!({"modalities":["frames","frames"]}),
    ] {
        let mut input = args.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(video::VideoView::parse(input, false).is_err(), "{invalid}");
    }
    args["modalities"] = json!(["audio"]);
    assert!(video::VideoView::parse(args, true).is_ok());
}
#[tokio::test]
async fn video_upload_is_scoped_to_the_account_and_never_runs_side_inference() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .and(body_string_contains("user_data"))
        .and(body_string_contains("video/mp4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-example"})))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let client = Client::new();
    let cache = UploadCache::default();
    let mut cfg = LlmConfig {
        protocol: Protocol::OpenAiResponses,
        websocket: true,
        model: "video-model".into(),
        base_url: server.uri(),
        ..Default::default()
    };
    cfg.extra_body
        .insert("instructions".into(), json!("main only"));
    let mut req = request("mp4").await;
    req.tools
        .push(crate::ToolDef::new("lookup", json!({"type":"object"})));
    req.tools.push(video::definition(true));
    req.tool_choice = Some(crate::ToolChoice::Required);
    req.messages.push(Message::user_text("later turn"));
    let original = serde_json::to_value(&req).unwrap();
    client.inspect_request(&cfg, &req, true).unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    for account in ["first", "first", "second"] {
        cfg.headers.insert("x-account".into(), account.into());
        let wire = body(&client, &cache, &cfg, &req).await;
        let (frame, _) = codec::responses::websocket::create(
            &serde_json::to_vec(&wire).unwrap(),
            None,
            true,
            Default::default(),
            None,
        )
        .unwrap();
        let main: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(main["stream"], true);
        assert_eq!(main["tools"][0]["name"], "lookup");
        assert_eq!(main["tool_choice"], "required");
        let block = &main["input"][0]["content"][1];
        assert_eq!(block["type"], "input_text");
        assert_eq!(main["tools"][1]["name"], "video_view");
        assert_eq!(main["tools"][1]["type"], "function");
        assert!(block["text"].as_str().unwrap().contains("video_ba7816bf"));
        for private in [
            "video_read",
            "input_video_reference",
            "file-example",
            file(&req),
        ] {
            assert!(!frame.contains(private), "{frame}");
        }
    }
    assert_eq!(serde_json::to_value(&req).unwrap(), original);
    std::fs::remove_file(file(&req)).unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for (upload, account) in requests.iter().zip(["first", "second"]) {
        let multipart = String::from_utf8_lossy(&upload.body);
        assert!(!multipart.contains("expires_after"));
        assert!(!multipart.contains(file(&req)));
        assert!(multipart.contains("\r\n\r\nabc\r\n"));
        assert_eq!(upload.headers["x-account"], account);
    }
}

#[tokio::test]
async fn video_view_rejects_unsupported_or_text_only_pages_and_replays_media_in_order() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-once"})))
        .expect(1)
        .mount(&server)
        .await;
    for (status, body) in [
        (404, json!({"error":{"message":"missing route"}})),
        (
            200,
            json!({"content":[{"type":"text","text":"A blue car."}]}),
        ),
        (
            200,
            json!({"content":[
            {"type":"text","text":"t=2s"},
            {"type":"image","mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII="},
            {"type":"audio","mimeType":"audio/wav","data":"UklGRg=="}
        ],"next_cursor":"page-2"}),
        ),
    ] {
        Mock::given(path("/v1/video/view"))
            .and(body_string_contains("file-once"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    let cfg = LlmConfig {
        protocol: Protocol::OpenAiResponses,
        base_url: server.uri(),
        ..Default::default()
    };
    let client = Client::new();
    let mut req = request("avi").await;
    req.tools.push(video::definition(true));
    let ContentPart::Media(media) = &req.messages[0].content[1] else {
        panic!()
    };
    let args = json!({"source_ref":video::source_ref(media),"start":2,"end":3,
        "modalities":["frames","audio"],"fps":4,"resolution":{"width":640,"height":360}});
    let view = video::VideoView::parse(args.clone(), true).unwrap();
    client.prepare_stream(&cfg, &req).await.unwrap();
    let denied = client.video_view(&cfg, media, &view).await.unwrap_err();
    assert_eq!(denied.status(), Some(404));
    assert!(denied.to_string().contains("/v1/video/view"));
    assert!(client.video_view(&cfg, media, &view).await.is_err());
    let page = client.video_view(&cfg, media, &view).await.unwrap();
    let receipt = page.receipt();
    req.messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentPart::ToolCall(crate::ToolCall::new(
            "v",
            "video_view",
            args.to_string(),
        ))]
        .into(),
    });
    req.messages.push(Message::tool_result("v", receipt, false));
    req.options.video_outputs.insert("v".into(), Arc::new(page));
    assert!(!serde_json::to_string(&req).unwrap().contains("UklGRg=="));
    let preview = client.inspect_request(&cfg, &req, true).unwrap();
    assert!(!preview.body.to_string().contains("UklGRg=="));
    for _ in 0..2 {
        client.prepare_stream(&cfg, &req).await.unwrap();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    Mock::given(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status":"completed",
            "output":[{"type":"message","content":[{"type":"output_text","text":"Main answer"}]}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let answer = client.complete(&cfg, &req).await.unwrap();
    assert_eq!(answer.message.text(), "Main answer");
    let requests = server.received_requests().await.unwrap();
    let upstream: Value = requests[3].body_json().unwrap();
    assert_eq!(upstream["file_id"], "file-once");
    assert!(upstream.get("source_ref").is_none());
    assert!(upstream.get("input").is_none());
    let main: Value = requests[4].body_json().unwrap();
    let input = main["input"].as_array().unwrap();
    assert_eq!(input.len(), 3);
    assert_eq!(input[2]["type"], "function_call_output");
    assert_eq!(input[2]["call_id"], "v");
    let output = &input[2]["output"];
    assert_eq!(output[0], json!({"type":"input_text","text":"t=2s"}));
    assert_eq!(output[1]["type"], "input_image");
    assert!(
        output[1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,iVBOR")
    );
    assert_eq!(
        output[2],
        json!({"type":"input_audio","audio_url":"data:audio/wav;base64,UklGRg=="})
    );
    assert!(output[3]["text"].as_str().unwrap().contains("page-2"));
    assert!(!main.to_string().contains("file-once"));
    let (frame, _) = codec::responses::websocket::create(
        &requests[4].body,
        None,
        true,
        Default::default(),
        None,
    )
    .unwrap();
    let frame: Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(&frame["input"][2]["output"], output);
    std::fs::remove_file(file(&req)).unwrap();
}

#[tokio::test]
async fn inline_audio_uses_each_protocol_and_refuses_changed_files() {
    let client = Client::new();
    let cache = UploadCache::default();
    let req = request("wav").await;
    let mut cfg = LlmConfig::default();
    let wire = body(&client, &cache, &cfg, &req).await;
    assert_eq!(
        wire["messages"][0]["content"][1]["input_audio"],
        json!({"data":"YWJj","format":"wav"})
    );
    cfg.protocol = Protocol::OpenAiResponses;
    let wire = body(&client, &cache, &cfg, &req).await;
    assert_eq!(
        wire["input"][0]["content"][1]["audio_url"],
        "data:audio/wav;base64,YWJj"
    );
    assert!(wire.get("tools").is_none());
    cfg.protocol = Protocol::GeminiGenerateContent;
    let wire = body(&client, &cache, &cfg, &req).await;
    assert_eq!(
        wire["contents"][0]["parts"][1]["inlineData"],
        json!({"mimeType":"audio/wav","data":"YWJj"})
    );
    std::fs::write(file(&req), b"xyz").unwrap();
    assert!(cache.prepare(&client, &cfg, &req).await.is_err());
    std::fs::remove_file(file(&req)).unwrap();
}

#[tokio::test]
async fn gemini_uses_files_when_video_exceeds_inline_budget() {
    let server = MockServer::start().await;
    Mock::given(path("/upload/v1beta/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-goog-upload-url", format!("{}/upload", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/upload"))
        .and(body_string_contains("abc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"file":{"state":"ACTIVE","uri":"https://example.test/files/abc"}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        protocol: Protocol::GeminiGenerateContent,
        base_url: server.uri(),
        model: "gemini-4".into(),
        ..Default::default()
    };
    let mut req = request("webm").await;
    req.options.max_request_bytes = Some(6);
    let wire = body(&Client::new(), &UploadCache::default(), &cfg, &req).await;
    assert_eq!(
        wire["contents"][0]["parts"][1]["fileData"],
        json!({"mimeType":"video/webm","fileUri":"https://example.test/files/abc"})
    );
    std::fs::remove_file(file(&req)).unwrap();
}

#[tokio::test]
async fn empty_upload_failure_identifies_files_api_before_inference() {
    moc_i18n::set_locale("zh");
    let server = MockServer::start().await;
    Mock::given(path("/v1/files"))
        .respond_with(ResponseTemplate::new(404).insert_header("x-request-id", "upload-1"))
        .expect(1)
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        protocol: Protocol::OpenAiResponses,
        base_url: server.uri(),
        provider_id: "gateway".into(),
        model: "astra".into(),
        ..Default::default()
    };
    let req = request("mov").await;
    let err = Client::new().complete(&cfg, &req).await.unwrap_err();
    std::fs::remove_file(file(&req)).unwrap();
    assert_eq!(err.status(), Some(404));
    assert!(!err.is_retryable());
    assert!(err.summary().contains("视频上传"));
    assert!(!err.summary().contains('\n'));
    let text = err.to_string();
    for part in [
        "空响应体",
        "request_id=upload-1",
        "Files API",
        "video/view",
        "gateway",
        "astra",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert!(
        text.contains(&format!("POST {}/v1/files", server.uri())),
        "{text}"
    );
    assert!(!text.contains("/responses"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
