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
    let mut req = original.clone();
    let media = cache.prepare(client, cfg, &mut req).await.unwrap();
    assert_eq!(serde_json::to_value(original).unwrap(), before);
    let encoder = codec::Encoder {
        cfg,
        stream: true,
        media: media.blocks(),
    };
    serde_json::from_slice(&encoder.encode(&req).unwrap().body).unwrap()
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
        ..Default::default()
    };

    assert_eq!(
        prepared.blocks().next(&later).unwrap(),
        json!({"file_id":"second"})
    );
}

#[tokio::test]
async fn video_read_is_isolated_from_the_main_stream_and_scoped_to_the_account() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .and(body_string_contains("user_data"))
        .and(body_string_contains("video/mp4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-example"})))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_string_contains("video_read"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status":"completed", "output":[
                {"type":"reasoning","id":"side-reasoning"},
                {"type":"message","content":[{"type":"output_text","text":"At 0:03 the door opens."}]}
            ]
        })))
        .expect(2)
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
        assert!(
            block["text"]
                .as_str()
                .unwrap()
                .contains("At 0:03 the door opens.")
        );
        for private in [
            "video_read",
            "input_video_reference",
            "file-example",
            "side-reasoning",
        ] {
            assert!(!frame.contains(private), "{frame}");
        }
    }
    assert_eq!(serde_json::to_value(&req).unwrap(), original);
    std::fs::remove_file(file(&req)).unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    for (pair, account) in requests.chunks_exact(2).zip(["first", "second"]) {
        let [upload, read] = pair else { unreachable!() };
        assert!(!String::from_utf8_lossy(&upload.body).contains("expires_after"));
        assert_eq!(read.headers["x-account"], account);
        let body: Value = read.body_json().unwrap();
        assert_eq!(body["model"], "video-model");
        assert_eq!(body["stream"], false);
        assert_eq!(
            body["tools"],
            json!([{"type":"video_read","execution":"server"}])
        );
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["input"][0]["role"], "user");
        let parts = body["input"][0]["content"].as_array().unwrap();
        assert!(parts.contains(
            &json!({"type":"input_video_reference","execution":"server","file_id":"file-example"})
        ));
        assert!(body.to_string().contains("Describe this recording"));
        assert!(!body.to_string().contains("later turn"));
        for key in ["instructions", "tool_choice", "previous_response_id"] {
            assert!(body.get(key).is_none());
        }
    }
}

#[tokio::test]
async fn failed_video_read_does_not_start_the_main_request_or_cache_empty_text() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-once"})))
        .expect(1)
        .mount(&server)
        .await;
    for (status, body) in [
        (400, json!({"error":{"message":"video denied"}})),
        (200, json!({"status":"completed", "output":[]})),
        (
            200,
            json!({
                "status":"completed", "usage":{"input_tokens":17,"output_tokens":8},
                "output":[{"type":"message","content":[{"type":"output_text","text":"A blue car."}]}]
            }),
        ),
    ] {
        Mock::given(path("/v1/responses"))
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
    let req = request("avi").await;
    let denied = client.complete(&cfg, &req).await.unwrap_err();
    assert_eq!(denied.status(), Some(400));
    assert!(denied.to_string().contains("video denied"));
    let empty = client.complete(&cfg, &req).await.unwrap_err();
    assert!(matches!(empty, LlmError::Decode { .. }), "{empty}");
    let first = client.prepare_stream(&cfg, &req).await.unwrap();
    assert_eq!(first.video_reads().len(), 1);
    assert_eq!(first.video_reads()[0].usage.input_tokens, 17);
    let replay = client.prepare_stream(&cfg, &req).await.unwrap();
    assert!(replay.video_reads().is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    Mock::given(path("/v1/responses"))
        .and(body_string_contains("A blue car."))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status":"completed",
            "output":[{"type":"message","content":[{"type":"output_text","text":"Main answer"}]}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let answer = client.complete(&cfg, &req).await.unwrap();
    assert_eq!(answer.message.text(), "Main answer");
    std::fs::remove_file(file(&req)).unwrap();
}

#[tokio::test]
async fn inline_audio_uses_each_protocol_and_refuses_changed_files() {
    let client = Client::new();
    let cache = UploadCache::default();
    let mut req = request("wav").await;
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
    assert!(cache.prepare(&client, &cfg, &mut req).await.is_err());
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
        "video_read",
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
