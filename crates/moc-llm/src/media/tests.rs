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
    let req = original.clone();
    let media = cache.prepare(client, cfg, &req).await.unwrap();
    assert_eq!(
        serde_json::to_value(&req).unwrap(),
        serde_json::to_value(original).unwrap()
    );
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
    let prepared = PreparedMedia(vec![
        (earlier, json!({"file_id":"first"})),
        (later.clone(), json!({"file_id":"second"})),
    ]);

    assert_eq!(
        prepared.blocks().next(&later).unwrap(),
        json!({"file_id":"second"})
    );
}

#[tokio::test]
async fn video_reference_is_reused_and_scoped_to_provider_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .and(body_string_contains("user_data"))
        .and(body_string_contains("video/mp4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"file-example"})))
        .expect(2)
        .mount(&server)
        .await;
    let client = Client::new();
    let cache = UploadCache::default();
    let mut cfg = LlmConfig {
        protocol: Protocol::OpenAiResponses,
        base_url: server.uri(),
        ..Default::default()
    };
    let req = request("mp4").await;
    for account in ["first", "first", "second"] {
        cfg.headers.insert("x-account".into(), account.into());
        let wire = body(&client, &cache, &cfg, &req).await;
        assert_eq!(
            wire["tools"],
            json!([{"type":"video_read","execution":"server"}])
        );
        assert_eq!(
            wire["input"][0]["content"][1],
            json!({"type":"input_video_reference","execution":"server","file_id":"file-example"})
        );
    }
    for upload in server.received_requests().await.unwrap() {
        assert!(!String::from_utf8_lossy(&upload.body).contains("expires_after"));
    }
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
