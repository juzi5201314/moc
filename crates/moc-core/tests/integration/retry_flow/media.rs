//! 多媒体拒收后应能在同一会话继续，不能把重试用的视图写回历史。
use super::*;
use serde_json::json;

async fn vision(upstream: &MockServer) -> Harness {
    Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/vision:off",
        "test/vision:off",
        "[providers.test.models.vision]\ncontext_window=100000\ninput=['text','image']\n[compaction]\nenabled=false",
    )
    .await
}

fn pictures(id: &str, names: &[&str]) -> PromptParams {
    let mut input = vec![InputPart::Text {
        text: "看图".into(),
    }];
    input.extend(names.iter().map(|name| InputPart::Image {
        number: None,
        source: moc_llm::ImageSource::Url(format!("https://example.invalid/{name}.png")),
        detail: None,
    }));
    PromptParams {
        session_id: id.into(),
        input,
        mode: None,
        enter_plan: false,
        enter_goal: false,
        grill: None,
        agent_message: None,
        goal_round: None,
        max_turns: None,
    }
}

fn reject_limit() -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!({
        "error": {"type": "invalid_request_error", "message": "At most 2 images are allowed per request"}
    }))
}

fn sent(req: &Request) -> String {
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    body["messages"].to_string()
}

#[tokio::test]
async fn user_image_numbers_span_turns_and_follow_commit_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let h = vision(&server).await;
    let id = h.session(SessionEngine::Standard).await;
    h.client
        .call::<SessionPrompt>(pictures(&id, &["a", "b"]))
        .await
        .unwrap();
    // 编辑第二批时已引用 #1，原本排在 #3、#4 的两张图被插队的消息推后。
    let mut queued = pictures(&id, &["c", "d"]);
    queued.input[0] = InputPart::Text {
        text: "比较 #1、#3 和 #4，保留 C#3".into(),
    };
    for (index, part) in queued.input.iter_mut().enumerate() {
        if let InputPart::Image { number, .. } = part {
            *number = Some(index + 2);
        }
    }
    h.client
        .call::<SessionPrompt>(pictures(&id, &["earlier"]))
        .await
        .unwrap();
    h.client.call::<SessionPrompt>(queued).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let wire = sent(requests.last().unwrap());
    for number in 1..=5 {
        assert_eq!(wire.matches(&format!("[Image #{number}]")).count(), 1);
    }
    assert!(wire.contains("比较 #1、#4 和 #5，保留 C#3"));
    assert_eq!(h.load(&id).await.user_image_count, 5);
    h.close().await;
}
#[tokio::test]
async fn image_limit_rebuilds_wire_request_and_reuses_success_only_in_same_session() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|req: &Request| {
            if sent(req).matches("example.invalid/").count() > 2 {
                reject_limit()
            } else {
                ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream")
            }
        })
        .mount(&server)
        .await;
    let h = vision(&server).await;
    let id = h.session(SessionEngine::Standard).await;
    h.client
        .call::<SessionPrompt>(pictures(&id, &["a", "b"]))
        .await
        .unwrap();
    h.client
        .call::<SessionPrompt>(pictures(&id, &["c"]))
        .await
        .unwrap();
    h.prompt(&id, "继续").await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4, "仅第一次超限时需要改写后重发");
    assert!(sent(&requests[1]).contains("/a.png"));
    for req in &requests[2..] {
        let text = sent(req);
        assert!(!text.contains("/a.png"));
        assert!(text.contains("omitted") && text.contains("/b.png") && text.contains("/c.png"));
    }
    assert!(
        serde_json::to_string(&h.load(&id).await)
            .unwrap()
            .contains("/a.png")
    );
    let other = h.session(SessionEngine::Standard).await;
    h.client
        .call::<SessionPrompt>(pictures(&other, &["a", "b"]))
        .await
        .unwrap();
    h.client
        .call::<SessionPrompt>(pictures(&other, &["c"]))
        .await
        .unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
    h.close().await;
}

#[tokio::test]
async fn shake_media_is_local_idempotent_and_survives_restart_and_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|req: &Request| {
            if sent(req).contains("/a.png") {
                reject_limit()
            } else {
                ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream")
            }
        })
        .mount(&server)
        .await;
    let h = vision(&server).await;
    let id = h.session(SessionEngine::Standard).await;
    let error = h
        .client
        .call::<SessionPrompt>(pictures(&id, &["a", "b", "c"]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("/shake media"), "{error}");
    for expected in [3, 0] {
        let result = h
            .client
            .call::<SessionShakeMedia>(SessionShakeMediaParams {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(result.removed, expected);
    }
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "不能自动舍弃用户本轮图片，手动裁剪也不应访问上游"
    );
    let h = h.restart().await;
    let history = h.load(&id).await;
    assert!(serde_json::to_string(&history).unwrap().contains("/a.png"));
    crate::support::attach_control(&h.client, &id).await;
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    h.client
        .call::<SessionPrompt>(pictures(&id, &["new"]))
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[1]).contains("看图"));
    assert!(!sent(&requests[1]).contains("image_url"));
    assert!(sent(&requests[2]).contains("/new.png"));
    assert_eq!(sent(&requests[2]).matches("example.invalid/").count(), 1);
    h.close().await;
}

#[tokio::test]
async fn shrinking_stops_after_three_rejections_and_never_remembers_a_failed_limit() {
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(move |req: &Request| {
            if (1..=4).contains(&calls.fetch_add(1, Ordering::SeqCst)) {
                let count = sent(req).matches("example.invalid/").count();
                let message = format!("Maximum number of images is {}", count - 1);
                return ResponseTemplate::new(422)
                    .set_body_json(json!({"error": {"message": message}}));
            }
            ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream")
        })
        .mount(&server)
        .await;
    let h = vision(&server).await;
    let id = h.session(SessionEngine::Standard).await;
    h.client
        .call::<SessionPrompt>(pictures(&id, &["a", "b", "c", "d", "e"]))
        .await
        .unwrap();
    h.client
        .call::<SessionPrompt>(pictures(&id, &[]))
        .await
        .expect_err("不能无限重试");
    h.prompt(&id, "继续").await;
    let counts: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|req| sent(req).matches("example.invalid/").count())
        .collect();
    assert_eq!(counts, [5, 5, 4, 3, 2, 5]);
    h.close().await;
}
