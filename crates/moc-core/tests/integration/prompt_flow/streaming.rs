use super::*;
use crate::support::recovery::{self, Stage, assert_finished, single_turn};

#[tokio::test]
async fn single_turn_signature_repair_is_independent_of_failure_stage() {
    for stage in Stage::ALL {
        let upstream = MockServer::builder().start().await;
        let h = Harness::new(
            &upstream.uri(),
            "openai_responses",
            "[compaction]\nenabled=false",
        )
        .await;
        let id = recovery::seed(&h, &upstream).await;
        Mock::given(method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                let body = String::from_utf8_lossy(&request.body);
                if body.contains("old-signature") {
                    return stage.invalid_signature();
                }
                let done = serde_json::json!({"type":"response.completed", "response":{"status":"completed",
                    "output":[{"type":"message","content":[{"type":"output_text","text":"签名已修复"}]}]}});
                ResponseTemplate::new(200).set_body_raw(format!("data: {done}\n\n"), "text/event-stream")
            })
            .mount(&upstream)
            .await;
        let result = h
            .client
            .call::<SessionPrompt>(single_turn(&id, "继续实现"))
            .await
            .unwrap();
        recovery::assert_recovered(&h, stage, &result).await;
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(result.finish_reason, moc_llm::FinishReason::Stop);
        assert_eq!(result.message.text(), "签名已修复");
        assert_eq!(requests.len(), 2);
        assert!(String::from_utf8_lossy(&requests[0].body).contains("old-signature"));
        let body = String::from_utf8_lossy(&requests[1].body);
        assert!(!body.contains("old-signature"));
        assert!(body.contains("已记录"));
        assert!(!body.contains("失败草稿"));
        assert_eq!(body.matches("继续实现").count(), 1);
        let stripped = support::transcript_entries(&h, &id)
            .await
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    moc_core::session::entries::Entry::ReasoningBoundary { .. }
                )
            })
            .count();
        assert_eq!(stripped, 1);
        h.close().await;
    }
}

#[tokio::test]
async fn invalid_signature_requires_a_replayed_block_and_can_only_be_repaired_once() {
    for echo in [false, true] {
        let upstream = MockServer::builder().start().await;
        let config = if echo {
            ""
        } else {
            "[providers.test.models.gpt-test.compat]\necho_reasoning='never'"
        };
        let h = Harness::new(&upstream.uri(), "openai_responses", config).await;
        let id = recovery::seed(&h, &upstream).await;
        Mock::given(method("POST"))
            .respond_with(Stage::Terminal.invalid_signature())
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&upstream)
            .await;
        Mock::given(method("POST"))
            .respond_with(Stage::Http.invalid_signature())
            .mount(&upstream)
            .await;
        let error = h
            .client
            .call::<SessionPrompt>(single_turn(&id, "继续实现"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("invalid thinking signature"),
            "{error}"
        );
        let failure = recovery::failure(&h, &id).await;
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1 + usize::from(echo));
        assert_eq!(failure.http_status, echo.then_some(400));
        assert!(!String::from_utf8_lossy(&requests.last().unwrap().body).contains("old-signature"));
        h.close().await;
    }
}

#[tokio::test]
async fn single_turn_redirect_and_incomplete_stream_only_commit_the_accepted_tool_batch() {
    use serde_json::json;
    let upstream = MockServer::builder().start().await;
    let extra = format!(
        "[providers.limited]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
         retry={{max_attempts=2,initial_backoff_secs=0.001,jitter=false}}\n\
         [providers.limited.models.gpt-test]\ncontext_window=1000000\n[compaction]\nenabled=false",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "limited/gpt-test:off",
        "none",
        &extra,
    )
    .await;
    std::fs::write(h.root.path().join("work/accepted.txt"), "已执行").unwrap();
    let repeated = json!({"choices":[{"delta":{
        "reasoning_content":"反复检查现有情况，然后再次确认当前结果。".repeat(150)
    }}]});
    // 没有协议终态，工具参数即使已经完整也只是预览。由 stream.finish() 判定失败。
    let incomplete = json!({"choices":[{"delta":{"content":"失败草稿", "tool_calls":[{
        "index":0, "id":"discarded", "type":"function", "function":{"name":"read", "arguments":"{}"}
    }]}}], "usage":{"prompt_tokens":12,"completion_tokens":3}});
    support::mount_tool_rounds(
        &upstream,
        [
            format!("data: {repeated}\n\n"),
            format!("data: {incomplete}\n\n"),
            support::tool_stream(vec![("accepted", "read", json!({"path":"accepted.txt"}))]),
        ],
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h
        .client
        .call::<SessionPrompt>(single_turn(&id, "读取文件"))
        .await
        .unwrap();
    assert_eq!(result.finish_reason, moc_llm::FinishReason::MaxTurns);
    assert_eq!(
        (result.usage.input_tokens, result.usage.output_tokens),
        (12, 3)
    );
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        let body = String::from_utf8_lossy(&request.body);
        assert_eq!(body.matches("thinking_loop").count(), 1);
        assert_eq!(body.matches("读取文件").count(), 1);
        assert!(!body.contains("失败草稿"));
    }
    let events = h.updates.lock().clone();
    assert_finished(&events, &result);
    let dispatched: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionUpdate::ToolStarted { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(dispatched, ["accepted"]);
    let loaded = h.load(&id).await;
    assert_eq!(
        loaded
            .entries
            .iter()
            .filter(|e| e.message.role == moc_llm::Role::User)
            .count(),
        1
    );
    let replies: Vec<_> = loaded
        .entries
        .iter()
        .filter(|e| e.message.role == moc_llm::Role::Assistant)
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message, result.message);
    let results = support::tool_result_texts(&loaded);
    assert_eq!(results.len(), 1);
    assert!(results[0].contains("已执行"));
    assert_eq!(
        loaded.entries.last().unwrap().finish_reason,
        Some(moc_llm::FinishReason::MaxTurns)
    );
    h.close().await;
}

#[tokio::test]
async fn actual_length_uses_its_own_continuation_limit() {
    let upstream = MockServer::builder().start().await;
    let truncated = text_stream("未完").replace("\"stop\"", "\"length\"");
    support::mount_tool_rounds(&upstream, [truncated.clone(), truncated]).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[limits]\nmax_length_continues=1",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h.prompt(&id, "继续").await;
    assert_eq!(result.finish_reason, moc_llm::FinishReason::Length);
    assert_finished(&h.updates.lock(), &result);
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(String::from_utf8_lossy(&requests[1].body).contains("Continue from the cut"));
    h.close().await;
}

#[tokio::test]
async fn next_request_retry_follows_committed_text_and_tool_execution() {
    let upstream = MockServer::builder().start().await;
    let extra = format!(
        "[providers.retried]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\nretry={{max_attempts=3,initial_backoff_secs=0.001,jitter=false}}\n[providers.retried.models.model]\ncontext_window=100000\n[compaction]\nenabled=false\n",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "retried/model:off",
        "retried/model:off",
        &extra,
    )
    .await;
    let file = h.root.path().join("work/test.txt");
    std::fs::write(&file, "文件内容").unwrap();
    let first = format!(
        "data: {}\n\n{}",
        serde_json::json!({"choices":[{"index":0,"delta":{"content":"先检查文件"},"finish_reason":null}]}),
        support::tool_stream(vec![("read", "read", serde_json::json!({"path":file}))])
    );
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(first, "text/event-stream"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(serde_json::json!({"error":{"message":"connection unavailable"}})),
        )
        .mount(&upstream)
        .await;
    let id = h.session(SessionEngine::Standard).await;
    assert!(
        h.client
            .call::<SessionPrompt>(PromptParams {
                session_id: id,
                input: vec![InputPart::Text {
                    text: "检查文件".into()
                }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None
            })
            .await
            .is_err()
    );
    let events = h.updates.lock().clone();
    let text = events.iter().position(|event| matches!(event, SessionUpdate::AssistantDelta { delta: moc_protocol::AssistantDelta::Text { delta }, .. } if delta == "先检查文件")).unwrap();
    let tool = events
        .iter()
        .position(|event| matches!(event, SessionUpdate::ToolStarted { .. }))
        .unwrap();
    let retry = events
        .iter()
        .position(|event| matches!(event, SessionUpdate::GenerationRetry { .. }))
        .unwrap();
    assert!(text < tool && tool < retry);
    assert!(events.iter().any(|event| matches!(event, SessionUpdate::PromptFinished { message, finish_reason: moc_protocol::FinishReason::Other(reason), .. } if message.text().is_empty() && reason == "error")));
    assert_eq!(upstream.received_requests().await.unwrap().len(), 4);
    h.close().await;
}

#[tokio::test]
async fn connection_retry_is_visible_during_backoff_and_can_be_cancelled() {
    use moc_protocol::methods::{SessionCancel, SessionCancelParams};
    // 主机名用 localhost 而不是 127.0.0.1：reqwest 不识别 no_proxy 的 `127.*`
    // 通配语法，裸 IP 在带代理环境中会被吞掉连接拒绝并回 502，而 localhost 能命中直连。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://localhost:{port}");
    drop(listener);
    let extra = format!(
        "[providers.refused]\napi='openai_chat'\nbase_url='{url}/v1'\napi_key=''\nretry={{max_attempts=3,initial_backoff_secs=60,max_backoff_secs=60,jitter=false}}\n[providers.refused.models.model]\ncontext_window=100000\n[compaction]\nenabled=false\n"
    );
    let h = Harness::with_roles(
        &url,
        "openai_chat",
        "refused/model:off",
        "refused/model:off",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    let session_id = id.clone();
    let task = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id,
                input: vec![InputPart::Text {
                    text: "连接测试".into(),
                }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
    });
    let notice = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let update @ SessionUpdate::GenerationRetry { .. } = events.recv().await.unwrap() {
                break update;
            }
        }
    })
    .await
    .expect("退避尚未结束就必须显示重试提示");
    if let SessionUpdate::GenerationRetry {
        message,
        retry_in_ms,
        ..
    } = notice
    {
        assert_eq!(retry_in_ms, 60000);
        assert!(message.contains("2/3"), "{message}");
        assert!(message.contains(&format!("localhost:{port}")), "{message}");
    }
    assert!(!task.is_finished());
    h.client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: id.clone(),
            operation_id: None,
        })
        .await
        .unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.finish_reason, moc_llm::FinishReason::Cancelled);
    assert!(
        !h.updates
            .lock()
            .iter()
            .any(|event| matches!(event, SessionUpdate::Error { .. }))
    );
    let loaded = h.load(&id).await;
    let terminal = loaded.entries.last().expect("取消有持久化终态");
    assert_eq!(
        terminal.finish_reason,
        Some(moc_llm::FinishReason::Cancelled)
    );
    assert_eq!(terminal.message.role, moc_llm::Role::Custom);
    assert!(terminal.context_message().is_none(), "终态不进入模型上下文");
    let persisted = crate::support::transcript_entries(&h, &id).await;
    let restored = persisted.last().unwrap().transcript_entry().unwrap();
    assert_eq!(restored, *terminal, "磁盘与历史协议保留同一终态");
    h.close().await;
}

#[tokio::test]
async fn first_byte_retry_notification_precedes_recovered_generation() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(serde_json::json!({"error":{"message":"暂时不可用"}})),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("重试成功"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let extra = format!(
        "[providers.recovered]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\nretry={{max_attempts=3,initial_backoff_secs=0.001,jitter=false}}\n[providers.recovered.models.model]\ncontext_window=100000\n[compaction]\nenabled=false\n",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "recovered/model:off",
        "recovered/model:off",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "恢复测试").await.message.text(), "重试成功");
    let updates = h.updates.lock().clone();
    let retry = updates.iter().position(|event| matches!(event, SessionUpdate::GenerationRetry { retry_in_ms: 1, message, .. } if message.contains("2/3"))).expect("显示下一次尝试及等待时长");
    let generation = updates
        .iter()
        .position(|event| matches!(event, SessionUpdate::GenerationStarted { .. }))
        .unwrap();
    assert!(retry < generation);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    h.close().await;
}

#[tokio::test]
async fn authentication_failure_finishes_prompt_and_allows_recovery() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Invalid API key; update provider credentials", "type": "authentication_error"}
        })))
        .expect(1)
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "你好".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect_err("401 必须返回可操作的认证错误");
    assert!(error.to_string().contains("Invalid API key"), "{error}");
    let updates = h.updates.lock().clone();
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::Error { .. }))
            .count(),
        1
    );
    let (started, user_entry_id) = updates
        .iter()
        .find_map(|update| match update {
            SessionUpdate::PromptStarted {
                prompt_id,
                user_entry_id,
                ..
            } => Some((prompt_id, user_entry_id)),
            _ => None,
        })
        .expect("请求已经开始");
    assert!(
        user_entry_id.is_some(),
        "普通用户提示的 PromptStarted 必须携带落库的 user_entry_id"
    );
    let finishes: Vec<_> = updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::PromptFinished {
                prompt_id,
                message,
                finish_reason,
                ..
            } => Some((prompt_id, message, finish_reason)),
            _ => None,
        })
        .collect();
    assert_eq!(
        finishes.len(),
        1,
        "认证失败也必须有且只有一次收尾：{updates:?}"
    );
    assert_eq!(finishes[0].0, started);
    assert_eq!(*finishes[0].2, moc_llm::FinishReason::Other("error".into()));
    assert!(finishes[0].1.content.is_empty());
    upstream.reset().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("认证已恢复"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    assert_eq!(h.prompt(&id, "重试").await.message.text(), "认证已恢复");
    h.close().await;
}

/// 上游暂停在参数中间时必须已有预览，且尚未创建文件或开始执行。
#[tokio::test]
async fn tool_preview_arrives_before_response_finishes() {
    use serde_json::json;
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (release, gate) = tokio::sync::oneshot::channel();
    let frame = |delta: serde_json::Value, reason: serde_json::Value| {
        format!(
            "data: {}\n\n",
            json!({
                "id":"preview-response", "choices":[{"index":0,"delta":delta,"finish_reason":reason}]
            })
        )
    };
    let prefix = frame(
        json!({"tool_calls":[{"index":3,"id":"call_preview","type":"function","function":{"name":"write","arguments":"{\"path\":\"preview.txt\",\"content\":\"生成中\\n半行"}}]}),
        json!(null),
    );
    let suffix = frame(
        json!({"tool_calls":[{"index":3,"function":{"arguments":"，完成\"}"}}]}),
        json!(null),
    ) + &frame(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        support::steering::request(&mut socket).await;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{prefix}", prefix.len()+suffix.len()).as_bytes()).await.unwrap();
        gate.await.unwrap();
        socket.write_all(suffix.as_bytes()).await.unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().await.unwrap();
        support::steering::request(&mut socket).await;
        let body = text_stream("完成");
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    });
    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let session_id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    let task = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id,
                input: vec![InputPart::Text {
                    text: "写入测试文件".into(),
                }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .unwrap()
    });
    let preview_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            assert!(!matches!(event, SessionUpdate::ToolStarted { .. }));
            if let SessionUpdate::ToolPreview {
                preview_id,
                preview,
                ..
            } = event
                && preview.target == "preview.txt"
                && let Some(diff) = preview.diff.as_ref()
                && let Some(lines) = diff
                    .files
                    .first()
                    .and_then(|file| file.hunks.first())
                    .map(|hunk| &hunk.lines)
                && lines.len() == 1
                && lines[0].text == "生成中"
            {
                break preview_id;
            }
        }
    })
    .await
    .expect("响应未结束时应收到按完整行渲染的 diff 预览");
    let file = h.root.path().join("work/preview.txt");
    assert!(!file.exists(), "生成预览不能提前执行写入");
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "生成中\n半行，完成");
    let updates = h.updates.lock().clone();
    let resolved = updates.iter().position(|event| matches!(event,
        SessionUpdate::ToolPreviewsResolved { calls, .. } if calls.iter().any(|call| call.preview_id == preview_id && call.tool_call_id == "call_preview")
    )).unwrap();
    let started = updates.iter().position(|event| matches!(event, SessionUpdate::ToolStarted { tool_call_id, .. } if tool_call_id == "call_preview")).unwrap();
    assert!(resolved < started);
    server.await.unwrap();
    h.close().await;
}

#[tokio::test]
async fn upstream_model_and_effort_rewrites_are_reported_over_rpc() {
    moc_core::i18n::init("zh");
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            concat!(
                "data: {\"id\":\"chatcmpl-rewrite\",\"model\":\"model-lite\",\"reasoning_effort\":\"low\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6}}\n\n",
                "data: [DONE]\n\n",
            ),
            "text/event-stream",
        ))
        .mount(&upstream)
        .await;

    let root = tempfile::tempdir().expect("temporary project root");
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&cwd).expect("create workspace");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "language='zh'\n[models.roles]\ndefault='test/model:high'\nexplore='test/model:high'\nplan='test/model:high'\n\
             [providers.test]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             [providers.test.models.model]\ncontext_window=100000\nmax_output_tokens=4096\nreasoning=true\n\
             [sandbox]\ndefault_mode='full'\n\
             [session]\ndir={:?}\n\
             [context_files]\nenabled=false\n\
             [compaction]\nenabled=false\n",
            upstream.uri(),
            sessions.to_string_lossy(),
        ),
    )
    .expect("write config");

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: Client::new(),
        ptc_worker: None,
    })
    .expect("construct core");
    let (core_side, frontend_side) = transport::duplex(64 * 1024);
    let server = core.server(ServerOptions::default());
    let connection = server.spawn(core_side);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = Arc::clone(&updates);
    let (client, _handshake) = ClientBuilder::new(ClientInfo {
        name: "moc-core-test".into(),
        version: "0.1.0".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        update_sink.lock().push(params.update);
        std::future::ready(())
    })
    .connect(frontend_side)
    .await
    .expect("connect embedded protocol client");

    let session = client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
        })
        .await
        .expect("create session");
    support::attach_control(&client, &session.id).await;
    client
        .call::<SessionPrompt>(PromptParams {
            session_id: session.id.clone(),
            input: vec![InputPart::Text {
                text: "Say hello".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect("run model prompt");

    let fields = updates
        .lock()
        .iter()
        .find_map(|update| match update {
            SessionUpdate::UpstreamMismatch { fields, .. } => Some(fields.clone()),
            _ => None,
        })
        .expect("上游改写必须上报 UpstreamMismatch");
    assert!(
        fields
            .iter()
            .any(|field| field.field == UpstreamField::Model
                && field.requested == "model"
                && field.reported == "model-lite"),
        "{fields:?}"
    );
    assert!(
        fields
            .iter()
            .any(|field| field.field == UpstreamField::Effort
                && field.requested == "high"
                && field.reported == "low"),
        "{fields:?}"
    );

    core.shutdown().await;
    drop(client);
    drop(connection);
    drop(server);
}

/// 流式请求把首 token 等待记进 usage：TTFT 包含上游延迟，生成时间 = 总用时 − TTFT，
/// 且这条记录随 usage entry 写入磁盘，恢复会话后仍能拆分。
#[tokio::test]
async fn usage_records_first_token_wait_for_streaming_calls() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|_request: &wiremock::Request| {
            ResponseTemplate::new(200)
                .set_body_raw(text_stream("答复"), "text/event-stream")
                .set_delay(std::time::Duration::from_millis(60))
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = h.session(SessionEngine::Standard).await;
    h.prompt(&session, "你好").await;

    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: session.clone(),
        })
        .await
        .expect("读取会话用量");
    assert_eq!(usage.total.calls, 1);
    assert_eq!(usage.total.ttft_calls, 1, "流式请求必须记录首 token");
    assert!(
        usage.total.ttft_ms >= 40,
        "首 token 等待必须包含上游延迟：{}",
        usage.total.ttft_ms
    );
    assert_eq!(
        usage.total.gen_ms,
        usage.total.active_ms - usage.total.ttft_ms,
        "生成时间 = 总用时 − 首 token 等待"
    );

    // 拆分数落在 usage entry 里，随 JSONL 保存。
    let ttft = support::transcript_entries(&h, &session)
        .await
        .iter()
        .find_map(|entry| match entry {
            moc_core::session::entries::Entry::Usage { ttft_ms, .. } => Some(*ttft_ms),
            _ => None,
        })
        .expect("usage entry 已落盘");
    assert!(ttft.is_some(), "首 token 等待必须随 usage entry 持久化");
    h.close().await;
}
