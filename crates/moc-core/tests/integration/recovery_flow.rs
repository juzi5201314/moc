//! 真实协议连接与固定本地上游下的中断、压缩和计划状态转移。
use crate::support;

use crate::support::recovery::{self, Stage, assert_finished, single_turn};
use crate::support::{Harness, complete, text_stream, tool_stream};
use moc_protocol::{FinishReason, Role, methods::*};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn strict_chat_provider_omits_unsupported_prompt_cache_key() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body.get("prompt_cache_key").is_some() {
                return ResponseTemplate::new(400).set_body_json(json!({
                    "error": {"message": "未知请求字段：prompt_cache_key", "code": "UNKNOWN_FIELD"}
                }));
            }
            ResponseTemplate::new(200).set_body_raw(text_stream("请求已接受"), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat",
        "[compaction]\nenabled=false\n[providers.test.models.gpt-test.compat]\nsupports_prompt_cache_key=false").await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "执行").await.message.text(), "请求已接受");
    h.close().await;
}

#[tokio::test]
async fn all_assistant_reasoning_constraint_repairs_text_only_history() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("已记录"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat",
        "[compaction]\nenabled=false\n[providers.test.models.gpt-test.compat]\necho_reasoning='never'\nrequires_reasoning_content_for_all_assistant_turns=true").await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "第一轮").await;
    h.prompt(&id, "继续").await;
    let requests = upstream.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["content"], "已记录");
    assert_eq!(assistant["reasoning_content"], "");
    assert!(
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "user")
            .all(|message| message.get("reasoning_content").is_none())
    );
    h.close().await;
}

#[tokio::test]
async fn cancel_persists_partial_output_and_repairs_unexecuted_calls() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (release, gate) = tokio::sync::oneshot::channel();
    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 65536];
        let mut used = 0;
        loop {
            used += socket.read(&mut buffer[used..]).await.unwrap();
            if buffer[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        let data = format!(
            "data: {}\n\n",
            json!({"id":"partial","model":"gpt-test","choices":[{
                "index":0,"delta":{"role":"assistant","content":"已收到部分正文","tool_calls":[{
                    "index":0,"id":"unfinished","type":"function","function":{"name":"read","arguments":"{\"path\":\"pending.txt\"}"}
                }]},"finish_reason":null
            }]})
        );
        socket
            .write_all(format!("{:x}\r\n{data}\r\n", data.len()).as_bytes())
            .await
            .unwrap();
        let _ = gate.await;
    });
    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    let sid = id.clone();
    let prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text {
                    text: "开始".into(),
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
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            // 同一帧里的正文与工具调用由累加器一并消化，正文增量到达前端即代表
            // 这次工具调用已经进入待修复集合。
            if matches!(
                events.recv().await.unwrap(),
                SessionUpdate::AssistantDelta {
                    delta: AssistantDelta::Text { .. },
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await
    .expect("上游数据已到达前端才发送取消");
    assert!(
        h.client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None,
            })
            .await
            .unwrap()
            .cancelled
    );
    let result = prompt.await.unwrap().unwrap();
    assert_eq!(result.finish_reason, FinishReason::Cancelled);
    assert_eq!(result.message.text(), "已收到部分正文");
    let loaded = h.load(&id).await;
    // [0] 用户消息、[1] 首轮运行时提醒、[2] 被中断的助手消息、[3] 未执行调用的占位结果。
    assert_eq!(loaded.entries[2].message, result.message);
    let repair = loaded.entries[3].message.tool_results().next().unwrap();
    assert_eq!(repair.tool_call_id, "unfinished");
    assert!(repair.is_error);
    assert_eq!(
        loaded.entries[3].tool.as_ref().unwrap().status,
        ToolStatus::Cancelled
    );
    let _ = release.send(());
    upstream.await.unwrap();
    h.close().await;
}

#[tokio::test]
async fn single_turn_overflow_is_independent_of_failure_stage() {
    use moc_core::service::{CallOutcome, CallPhase};
    for auto_continue in [true, false] {
        for stage in Stage::ALL {
            let upstream = MockServer::builder().start().await;
            let config = format!(
                "[compaction]\nmethod='moc'\nauto_continue={auto_continue}\nkeep_recent_tokens=100\nthreshold={{mode='tokens',value=900000}}"
            );
            let h = Harness::new(&upstream.uri(), "openai_responses", &config).await;
            let id = recovery::seed(&h, &upstream).await;
            let step = AtomicUsize::new(0);
            Mock::given(method("POST"))
                .respond_with(move |request: &wiremock::Request| {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    if body["stream"] != true {
                        return recovery::summary("保留用户纠正。");
                    }
                    if step.fetch_add(1, Ordering::SeqCst) == 0 {
                        return stage.overflow();
                    }
                    ResponseTemplate::new(200)
                        .set_body_raw(responses_stream("恢复成功"), "text/event-stream")
                })
                .mount(&upstream)
                .await;
            let calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let observed = calls.clone();
            assert!(h.core.observe_model_calls(move |_, call| {
                observed.lock().push((call.phase, call.outcome));
            }));
            let result = h
                .client
                .call::<SessionPrompt>(single_turn(&id, "继续实现"))
                .await
                .unwrap();
            recovery::assert_recovered(&h, stage, &result).await;
            let requests = upstream.received_requests().await.unwrap();
            let mut expected = vec![
                (CallPhase::Prompt, CallOutcome::CapacityRejected),
                (
                    CallPhase::Summary,
                    CallOutcome::Finished(FinishReason::Stop),
                ),
            ];
            if auto_continue {
                assert_eq!(result.finish_reason, FinishReason::Stop);
                assert_eq!(result.message.text(), "恢复成功");
                expected.push((CallPhase::Prompt, CallOutcome::Finished(FinishReason::Stop)));
                let body = String::from_utf8_lossy(&requests[2].body);
                assert!(body.contains("compaction-summary"));
                assert!(!body.contains("失败草稿"));
                assert_eq!(body.matches("继续实现").count(), 1);
            } else {
                assert_eq!(
                    result.finish_reason,
                    FinishReason::Other("compacted".into())
                );
                assert!(result.message.content.is_empty());
            }
            assert_eq!(requests.len(), expected.len());
            assert_eq!(*calls.lock(), expected);
            h.close().await;
        }
    }
}

#[tokio::test]
async fn capacity_rejection_keeps_the_failure_phase_instead_of_returning_length() {
    for stage in Stage::ALL {
        for (config, reject_summary, diagnostic) in [
            ("enabled=false", false, None),
            (
                "threshold={mode='tokens',value=1}",
                false,
                Some("did not create enough context space"),
            ),
            (
                "threshold={mode='tokens',value=900000}",
                true,
                Some("摘要服务拒绝请求"),
            ),
        ] {
            let upstream = MockServer::builder().start().await;
            let config =
                format!("[compaction]\nmethod='moc'\nauto=false\nkeep_recent_tokens=100\n{config}");
            let h = Harness::new(&upstream.uri(), "openai_responses", &config).await;
            let id = recovery::seed(&h, &upstream).await;
            Mock::given(method("POST"))
                .respond_with(move |request: &wiremock::Request| {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    if body["stream"] == true {
                        stage.overflow()
                    } else if reject_summary {
                        ResponseTemplate::new(400)
                            .set_body_json(json!({"error":{"message":"摘要服务拒绝请求"}}))
                    } else {
                        recovery::summary("保留用户纠正。")
                    }
                })
                .mount(&upstream)
                .await;
            let error = h
                .client
                .call::<SessionPrompt>(single_turn(&id, "继续实现"))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("maximum context length exceeded"), "{error}");
            let failure = recovery::failure(&h, &id).await;
            if let Some(detail) = diagnostic {
                assert!(error.contains(detail), "{error}");
                assert_eq!(failure.phase, FailurePhase::Compaction);
            } else {
                assert!(!error.contains("overflow recovery"));
                let phase = if stage == Stage::Http {
                    FailurePhase::Request
                } else {
                    FailurePhase::Stream
                };
                assert_eq!(failure.phase, phase);
            }
            assert_eq!(
                upstream.received_requests().await.unwrap().len(),
                1 + usize::from(diagnostic.is_some())
            );
            h.close().await;
        }
    }
}

async fn limited_provider(upstream: &MockServer, backoff: f64) -> Harness {
    let config = format!(
        "[providers.limited]\napi='openai_responses'\nbase_url='{}/v1'\napi_key=''\nmax_concurrency=1\n\
         retry={{max_attempts=2,initial_backoff_secs={backoff:?},max_backoff_secs={backoff:?},jitter=false}}\n\
         [providers.limited.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096\n\
         [compaction]\nmethod='moc'\nauto=false\nkeep_recent_tokens=100",
        upstream.uri()
    );
    Harness::with_roles(
        &upstream.uri(),
        "openai_responses",
        "limited/gpt-test:off",
        "none",
        &config,
    )
    .await
}

#[tokio::test]
async fn mixed_rejections_share_turn_limits_and_each_request_has_paired_hooks() {
    use moc_core::service::CallOutcome::{CapacityRejected, Failed, Finished};
    use moc_core::session::entries::Entry;
    let upstream = MockServer::builder().start().await;
    let h = limited_provider(&upstream, 0.001).await;
    crate::plugin_flow::install_plugin(
        &h,
        "attempts",
        r#"
        export default {
          hooks: {
            beforePrompt(_, ctx) { ctx.state.calls = ''; },
            beforeModelCall({attempt}, ctx) { ctx.state.calls += 'b' + attempt; },
            afterModelCall({attempt, error}, ctx) { ctx.state.calls += (error ? 'e' : 's') + attempt; }
          },
          commands: { attempts: { description: '读取请求记录', run(_, ctx) { return ctx.state.calls; } } }
        };
    "#,
    );
    let id = recovery::seed(&h, &upstream).await;
    let step = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(
            move |_: &wiremock::Request| match step.fetch_add(1, Ordering::SeqCst) {
                0 => ResponseTemplate::new(503)
                    .set_body_json(json!({"error":{"message":"暂时不可用"}})),
                1 => Stage::Stream.invalid_signature(),
                2 => Stage::Stream.reject("server_error", "暂时不可用"),
                3 => Stage::Terminal.overflow(),
                4 => recovery::summary("首次压缩"),
                5 => Stage::Http.overflow(),
                6 => recovery::summary("再次压缩"),
                _ => Stage::Stream.overflow(),
            },
        )
        .mount(&upstream)
        .await;
    let error = h
        .client
        .call::<SessionPrompt>(single_turn(&id, "继续实现"))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("maximum context length exceeded"),
        "{error}"
    );
    let failure = recovery::failure(&h, &id).await;
    assert_eq!(
        (failure.phase, failure.attempts),
        (FailurePhase::Stream, Some(1))
    );
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 8, "六次主请求，两次摘要");
    for (index, request) in requests.iter().enumerate() {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["stream"] == true, !matches!(index, 4 | 6));
        let input = body["input"].to_string();
        assert_eq!(input.contains("old-signature"), index < 2);
        assert!(!input.contains("失败草稿"));
    }
    let retries: Vec<_> = h
        .updates
        .lock()
        .iter()
        .filter_map(|event| match event {
            SessionUpdate::GenerationRetry { attempt, .. } => *attempt,
            _ => None,
        })
        .collect();
    assert_eq!(retries, [2, 2]);
    let outcomes: Vec<_> = support::transcript_entries(&h, &id)
        .await
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Usage { outcome, .. } => outcome,
            _ => None,
        })
        .skip(1)
        .collect();
    assert_eq!(
        outcomes,
        [
            Failed,
            Failed,
            Failed,
            CapacityRejected,
            Finished(FinishReason::Stop),
            CapacityRejected,
            Finished(FinishReason::Stop),
            CapacityRejected
        ]
    );
    let hooks = h
        .client
        .call::<PluginRunCommand>(PluginRunCommandParams {
            session_id: id,
            name: "attempts".into(),
            args: String::new(),
        })
        .await
        .unwrap();
    assert_eq!(hooks.text, "b1e1b2e2b3e3b4e4b5e5b6e6");
    h.close().await;
}

#[tokio::test]
async fn cancellation_during_backoff_or_compaction_frees_the_only_provider_slot() {
    use std::time::Duration;
    use tokio::time::timeout;

    for compacting in [false, true] {
        let upstream = MockServer::builder().start().await;
        let h = limited_provider(&upstream, 30.0).await;
        let id = recovery::seed(&h, &upstream).await;
        let peer_id = h.session(SessionEngine::Standard).await;
        let gate = support::Gate::new();
        let blocked = gate.clone();
        let arrived = Arc::new(tokio::sync::Notify::new());
        let signal = arrived.clone();
        Mock::given(method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                if body["stream"] != true {
                    signal.notify_one();
                    blocked.wait();
                    return recovery::summary("不应被采纳");
                }
                if body["input"].to_string().contains("并发探针") {
                    if !compacting {
                        signal.notify_one();
                        blocked.wait();
                    }
                    return ResponseTemplate::new(200)
                        .set_body_raw(responses_stream("探针完成"), "text/event-stream");
                }
                if compacting {
                    Stage::Terminal.overflow()
                } else {
                    Stage::Stream.reject("server_error", "暂时不可用")
                }
            })
            .mount(&upstream)
            .await;
        let mut events = h.events.subscribe();
        let start = |params| {
            let client = h.client.clone();
            tokio::spawn(async move { client.call::<SessionPrompt>(params).await })
        };
        let prompt = start(single_turn(&id, "继续实现"));
        let done = timeout(Duration::from_secs(5), async {
            if compacting {
                arrived.notified().await;
            } else {
                while !matches!(
                    events.recv().await.unwrap(),
                    SessionUpdate::GenerationRetry {
                        retry_in_ms: 30000,
                        ..
                    }
                ) {}
            }
            let peer = start(single_turn(&peer_id, "并发探针"));
            if compacting {
                // 摘要正在使用唯一名额，待它被取消后，排队中的请求必须获准发送。
                while !matches!(
                    events.recv().await.unwrap(),
                    SessionUpdate::ProviderWaiting { wait: Some(_), .. }
                ) {}
            } else {
                // 退避尚未取消时，另一个会话的请求就应抵达上游。
                arrived.notified().await;
            }
            let cancelled = h
                .client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: id.clone(),
                    operation_id: None,
                })
                .await
                .unwrap();
            assert!(cancelled.cancelled);
            let result = prompt.await.unwrap().unwrap();
            if compacting {
                while !matches!(
                    events.recv().await.unwrap(),
                    SessionUpdate::ProviderWaiting { wait: None, .. }
                ) {}
            }
            (result, peer)
        })
        .await;
        gate.open();
        let (result, peer) = done.expect("取消不能等待门控的上游响应");
        let peer = timeout(Duration::from_secs(3), peer)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(peer.message.text(), "探针完成");
        assert_ne!(result.prompt_id, peer.prompt_id);
        assert_eq!(result.finish_reason, FinishReason::Cancelled);
        assert!(result.message.content.is_empty());
        assert_finished(&h.updates.lock(), &result);
        assert_finished(&h.updates.lock(), &peer);
        let loaded = h.load(&id).await;
        assert_eq!(
            loaded.entries.last().unwrap().finish_reason,
            Some(FinishReason::Cancelled)
        );
        assert!(
            !loaded
                .entries
                .iter()
                .any(|entry| entry.message.text().contains("失败草稿"))
        );
        assert_eq!(
            upstream.received_requests().await.unwrap().len(),
            2 + usize::from(compacting)
        );
        h.close().await;
    }
}

#[tokio::test]
async fn overflow_summarizes_the_old_prefix_and_retries_with_smaller_input() {
    let upstream = MockServer::builder().start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let seen = counter.clone();
    Mock::given(method("POST")).and(path("/v1/chat/completions")).respond_with(move |request: &wiremock::Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["stream"] != true { return ResponseTemplate::new(200).set_body_json(complete(&support::soft_checkpoint("保留用户纠正、文件路径与尚未完成的目标。"))); }
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 => ResponseTemplate::new(200).set_body_raw(text_stream("已记录"), "text/event-stream"),
            1 => ResponseTemplate::new(400).set_body_json(json!({"error":{"message":"maximum context length exceeded","code":"context_length_exceeded","type":"invalid_request_error"}})),
            _ => ResponseTemplate::new(200).set_body_raw(text_stream("恢复成功"), "text/event-stream"),
        }
    }).mount(&upstream).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nkeep_recent_tokens=100\nthreshold={mode='tokens',value=900000}",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, &"重要的历史文件和用户纠正。".repeat(2000))
        .await;
    assert_eq!(h.prompt(&id, "继续实现").await.message.text(), "恢复成功");
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    let failed: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let retried: Value = serde_json::from_slice(&requests[3].body).unwrap();
    assert!(
        requests[3].body.len() < requests[1].body.len() / 2,
        "压缩请求大小 {} -> {}",
        requests[1].body.len(),
        requests[3].body.len()
    );
    assert!(!retried.to_string().contains("重要的历史文件和用户纠正。"));
    assert!(retried.to_string().contains("compaction-summary"));
    assert!(retried.to_string().contains("继续实现"));
    assert_eq!(failed["messages"][0], retried["messages"][0]);
    let updates = h.updates.lock().clone();
    let started = updates
        .iter()
        .position(|update| matches!(update, SessionUpdate::ContextCompactionStarted))
        .expect("摘要压缩应先报开始");
    let compacted = updates
        .iter()
        .position(|update| {
            matches!(update, SessionUpdate::ContextCompacted { method, tokens_before, tokens_after, full, .. } if method == "soft" && *full && tokens_before > tokens_after)
        })
        .expect("摘要压缩应报完成");
    assert!(started < compacted, "开始必须早于完成：{updates:?}");
    let SessionUpdate::ContextCompacted {
        entry_id: Some(entry_id),
        duration_ms: Some(duration_ms),
        tokens_before,
        tokens_after,
        ..
    } = &updates[compacted]
    else {
        panic!("完成通知必须携带持久条目 ID 和实际耗时");
    };
    let loaded = h.load(&id).await;
    let records: Vec<_> = loaded
        .entries
        .iter()
        .filter(|entry| &entry.id == entry_id)
        .collect();
    assert_eq!(records.len(), 1);
    let stats = records[0]
        .compaction
        .as_ref()
        .expect("压缩结果进入历史快照");
    assert_eq!(
        (stats.tokens_before, stats.tokens_after, stats.duration_ms),
        (*tokens_before, *tokens_after, Some(*duration_ms))
    );
    assert!(records[0].context_message().is_none());
    h.close().await;
}

#[tokio::test]
async fn fatal_upstream_error_emits_error_and_releases_session_lock() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({"error":{"message":"bad request from fixture","type":"invalid_request_error"}}),
        ))
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "失败请求".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await;
    assert!(result.is_err());
    assert!(h.updates.lock().iter().any(|update| matches!(update, SessionUpdate::Error { message, retryable: false, .. } if message.contains("bad request"))));
    // 失败请求不释放写租约；租约随会话卸载或进程退出释放，后续操作仍可继续。
    h.assert_write_lease_held(&id).await;
    assert!(
        h.load(&id).await.session.lock.is_none(),
        "自身持锁不应投影为外部只读锁"
    );
    h.client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: id,
            active: true,
        })
        .await
        .unwrap();
    h.close().await;
}

#[tokio::test]
async fn tool_batch_preserves_order_and_disabled_tools_are_not_executed() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let response = if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                tool_stream(vec![
                    ("one", "read", json!({"path":"one.txt"})),
                    ("two", "read", json!({"path":"two.txt"})),
                    ("three", "todo", json!({"op":"init","items":["不应创建"]})),
                ])
            } else {
                text_stream("批次完成")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n[tools.todo]\nenabled=false",
    )
    .await;
    std::fs::write(h.root.path().join("work/one.txt"), "第一文件").unwrap();
    std::fs::write(h.root.path().join("work/two.txt"), "第二文件").unwrap();
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "并发读两个文件").await;
    let batch = h
        .updates
        .lock()
        .iter()
        .find_map(|update| match update {
            SessionUpdate::ToolBatchStarted { calls, .. } => Some(calls.clone()),
            _ => None,
        })
        .expect("工具批次事件");
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[0].name, "read");
    assert_eq!(batch[2].name, "todo");
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .filter(|entry| entry.message.role == Role::Tool)
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    assert_eq!(
        results
            .iter()
            .map(|result| result.tool_call_id.as_str())
            .collect::<Vec<_>>(),
        ["one", "two", "three"]
    );
    assert!(results[0].content.contains("第一文件"));
    assert!(results[1].content.contains("第二文件"));
    assert!(results[2].is_error);
    assert!(loaded.todos.is_empty());
    let requests = upstream.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let ids: Vec<_> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["tool_call_id"].as_str())
        .collect();
    assert_eq!(ids, ["one", "two", "three"]);
    assert!(
        !body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "todo")
    );
    h.close().await;
}

#[tokio::test]
async fn execute_compacted_and_reject_keep_plan_state_consistent() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] != true {
                return ResponseTemplate::new(200).set_body_json(complete(
                    &support::soft_checkpoint("计划和关键决策：保留接口。"),
                ));
            }
            ResponseTemplate::new(200).set_body_raw(
                tool_stream(vec![
                    (
                        "plan",
                        "plan",
                        json!({"title":"实施计划","markdown":"# 保留接口\n1. 完成实现\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
                    ),
                    ("exit", "exit_plan", json!({"recommended_execution_strategy":"normal",})),
                ]),
                "text/event-stream",
            )
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "[compaction]\nmethod='moc'").await;
    let approval_events = || {
        h.updates
            .lock()
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::PlanUpdated { plan } if plan.status == PlanStatus::Approved => {
                    Some("已批准")
                }
                SessionUpdate::PlanUpdated { plan } if plan.status == PlanStatus::Submitted => {
                    Some("待审")
                }
                SessionUpdate::ContextCompactionStarted => Some("开始压缩"),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for action in [PlanAction::Execute, PlanAction::ExecuteCompacted] {
        let id = h.session_plan(SessionEngine::Standard).await;
        h.prompt(&id, "提交计划").await;
        let plan = h.load(&id).await.plans.pop().unwrap();
        h.updates.lock().clear();
        let result = h
            .client
            .call::<SessionPlanApprove>(SessionPlanApproveParams {
                execution_strategy: None,
                approval_snapshot: Some(
                    h.client
                        .call::<moc_protocol::SessionPlanContract>(
                            moc_protocol::SessionPlanContractParams {
                                session_id: id.clone(),
                                plan_ids: vec![],
                            },
                        )
                        .await
                        .unwrap()
                        .approvals
                        .pop()
                        .unwrap()
                        .snapshot,
                ),
                session_id: id.clone(),
                plan_id: plan.plan_id,
                action,
                execution_engine: None,
                execution_model: None,
                auto_execute: false,
                accept_risk: None,
            })
            .await
            .unwrap();
        let loaded = h.load(&id).await;
        if action == PlanAction::ExecuteCompacted {
            assert_eq!(approval_events(), ["已批准", "开始压缩"]);
        }
        assert_eq!(loaded.plans[0].status, PlanStatus::Approved);
        assert_eq!(loaded.session.engine, SessionEngine::Standard);
        assert_eq!(
            result.auto_prompt,
            Some(format!(
                "Read the approved plan at {} in full, then implement it.",
                plan.path
            ))
        );
    }
    upstream.reset().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).expect("请求 JSON");
            if body["stream"] != true {
                ResponseTemplate::new(500)
                    .set_body_json(json!({"error": {"message": "upstream down"}}))
            } else {
                ResponseTemplate::new(200).set_body_raw(
                    tool_stream(vec![
                        (
                            "save",
                            "plan",
                            json!({"title":"失败后重试", "markdown":"# 保留计划\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
                        ),
                        ("exit", "exit_plan", json!({"recommended_execution_strategy":"normal",})),
                    ]),
                    "text/event-stream",
                )
            }
        })
        .mount(&upstream)
        .await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "保存计划").await;
    let before = h.load(&id).await;
    h.updates.lock().clear();
    let error = h
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                h.client
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: id.clone(),
                            plan_ids: vec![],
                        },
                    )
                    .await
                    .unwrap()
                    .approvals
                    .pop()
                    .unwrap()
                    .snapshot,
            ),
            session_id: id.clone(),
            plan_id: before.plans[0].plan_id.clone(),
            action: PlanAction::ExecuteCompacted,
            execution_engine: None,
            execution_model: None,
            auto_execute: false,
            accept_risk: None,
        })
        .await;
    assert!(error.is_err(), "空摘要不能批准计划");
    assert_eq!(approval_events(), ["已批准", "开始压缩", "待审"]);
    let after = h.load(&id).await;
    assert_eq!(after.plans[0].status, PlanStatus::Submitted);
    assert!(after.session.plan_active);
    assert_eq!(after.session.pending_plans, 1);
    assert_eq!(after.session.engine, before.session.engine);
    assert_eq!(after.session.model, before.session.model);
    h.close().await;
}

#[tokio::test]
async fn disconnected_frontend_persists_partial_text_before_connection_finishes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (release, gate) = tokio::sync::oneshot::channel();
    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 65536];
        let mut used = 0;
        loop {
            used += socket.read(&mut buffer[used..]).await.unwrap();
            if buffer[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        let data = format!(
            "data: {}\n\n",
            json!({"id":"partial","choices":[{"index":0,"delta":{"role":"assistant","content":"断线前正文"},"finish_reason":null}]})
        );
        socket
            .write_all(format!("{:x}\r\n{data}\r\n", data.len()).as_bytes())
            .await
            .unwrap();
        let _ = gate.await;
    });
    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    let sid = id.clone();
    let pending = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text {
                    text: "开始".into(),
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
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionUpdate::AssistantDelta {
                delta: AssistantDelta::Text { .. },
                ..
            }
        ) {}
    })
    .await
    .unwrap();
    h.client.close().await;
    assert!(pending.await.unwrap().is_err());
    h.connection.wait().await;
    h.core.shutdown().await;
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(&id).await.unwrap().unwrap();
    let entries = store.read_entries(&paths).await.unwrap();
    assert!(entries.iter().any(|entry| matches!(entry, moc_core::session::entries::Entry::Message { message, finish_reason: Some(FinishReason::Cancelled), .. } if message.text() == "断线前正文")));
    assert!(
        paths.lock_file(&id).exists(),
        "锁文件持久保留，持有状态由内核锁判定"
    );
    let _ = release.send(());
    upstream.await.unwrap();
    h.core.shutdown().await;
}

#[tokio::test]
async fn shell_jobs_stdin_and_pty_run_real_processes_and_reap_them() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let response = match seen.fetch_add(1, Ordering::SeqCst) {
                0 => tool_stream(vec![(
                    "background",
                    "bash",
                    json!({"description":"Hold a background shell open","command":"printf '%s' $$ > bg.pid; exec sleep 300","async":true}),
                )]),
                1 => {
                    let result = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|message| message["tool_call_id"] == "background")
                        .unwrap();
                    let content = support::content::content_text(&result["content"]);
                    let id = content
                        .split_once(" job ")
                        .expect("后台任务启动消息")
                        .1
                        .split_whitespace()
                        .next()
                        .unwrap();
                    tool_stream(vec![
                        ("kill", "job", json!({"op":"kill","job_id":id})),
                        (
                            "stdin",
                            "bash",
                            json!({"description":"Count stdin bytes","command":"wc -c","stdin":"a".repeat(200000)}),
                        ),
                        (
                            "pty",
                            "bash",
                            json!({"description":"Print the PTY marker","command":"printf 'terminal-ok'","pty":true,"timeout_secs":5}),
                        ),
                    ])
                }
                _ => text_stream("完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "执行任务").await;
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    assert!(results.iter().all(|result| !result.is_error), "{results:?}");
    assert!(
        results
            .iter()
            .find(|r| r.tool_call_id == "stdin")
            .unwrap()
            .content
            .contains("200000")
    );
    assert!(
        results
            .iter()
            .find(|r| r.tool_call_id == "pty")
            .unwrap()
            .content
            .contains("terminal-ok")
    );
    assert!(
        results
            .iter()
            .find(|r| r.tool_call_id == "kill")
            .unwrap()
            .content
            .contains("Killed")
    );
    h.close().await;
}

#[tokio::test]
async fn todo_rejects_duplicates_atomically_and_blocks_without_a_reason() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let response = if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                tool_stream(vec![
                    (
                        "init",
                        "todo",
                        json!({"op":"init","items":["first","second"]}),
                    ),
                    (
                        "bad",
                        "todo",
                        json!({"op":"append","phase":"任务","items":["first","third"]}),
                    ),
                    ("block", "todo", json!({"op":"block","task":"first"})),
                ])
            } else {
                text_stream("完成")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "管理任务").await;
    let loaded = h.load(&id).await;
    assert_eq!(loaded.todos[0].items.len(), 2);
    assert_eq!(loaded.todos[0].items[0].status, TodoStatus::Blocked);
    assert_eq!(loaded.todos[0].items[1].status, TodoStatus::InProgress);
    assert!(
        loaded
            .entries
            .iter()
            .flat_map(|e| e.message.tool_results())
            .find(|r| r.tool_call_id == "bad")
            .unwrap()
            .is_error
    );
    h.close().await;
}

fn responses_stream(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\n",
        json!({"type":"response.created","response":{"id":"resp_test","model":"gpt-test"}}),
        json!({"type":"response.output_text.delta","output_index":0,"delta":text}),
        json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message"}]}})
    )
}

#[tokio::test]
async fn responses_websocket_switch_applies_to_tool_continuation_without_restarting_prompt() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .and(wiremock::matchers::header("upgrade", "websocket"))
        .respond_with(ResponseTemplate::new(426))
        .mount(&upstream)
        .await;
    let step = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |_: &wiremock::Request| {
            let stream = if step.fetch_add(1, Ordering::Relaxed) == 0 {
                let args = json!({"questions":[{"id":"q","question":"选哪项？",
                    "options":[{"label":"甲"},{"label":"乙"}]}]});
                let done = json!({"type":"response.completed","response":{
                    "status":"completed","output":[{"type":"function_call","name":"ask",
                    "call_id":"call_1","arguments":args.to_string()}]}});
                format!("data: {done}\n\n")
            } else {
                responses_stream("完成")
            };
            ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::with_ask_support(&upstream.uri(), "openai_responses", "").await;
    let id = h.session(SessionEngine::Standard).await;
    let cwd = h.load(&id).await.session.cwd;
    let toggle = async |enabled: bool| {
        let ConfigReply::Settings(view) = h
            .client
            .call::<ConfigManage>(ConfigAction::Read {
                scope: ConfigScope::Global,
                cwd: cwd.clone(),
            })
            .await
            .unwrap()
        else {
            panic!("未返回模型配置")
        };
        let mut document = view.document;
        document["providers"]["test"]["models"]["gpt-test"]["websocket"] = json!(enabled);
        h.client
            .call::<ConfigManage>(ConfigAction::Save {
                scope: ConfigScope::Global,
                cwd: cwd.clone(),
                document,
                revision: view.revision,
            })
            .await
            .unwrap();
    };
    let mut events = h.events.subscribe();
    let switch = async {
        let interaction = loop {
            if let SessionUpdate::InteractionRequested { interaction } =
                events.recv().await.unwrap()
            {
                break interaction;
            }
        };
        toggle(true).await;
        h.client
            .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                session_id: id.clone(),
                operation_id: Some(interaction.operation_id),
                interaction_id: interaction.interaction_id,
                resolution: InteractionResolution::Dismissed,
            })
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(h.prompt(&id, "提问"), switch)
    })
    .await
    .unwrap();
    assert_eq!(result.message.text(), "完成");
    assert_eq!(
        h.prompt(&id, "仍启用 WebSocket").await.message.text(),
        "完成"
    );
    toggle(false).await;
    assert_eq!(h.prompt(&id, "继续").await.message.text(), "完成");
    let requests = upstream.received_requests().await.unwrap();
    // 默认 SSE → 工具续跑升级 → 426 后整场会话走 HTTP，关闭开关也不再升级。
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["POST", "GET", "POST", "POST", "POST"]
    );
    for request in &requests[2..4] {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["store"], false);
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("previous_response_id").is_none());
    }
    let regular: Value = serde_json::from_slice(&requests[4].body).unwrap();
    assert_eq!(regular["max_output_tokens"], 4096);
    assert_finished(&h.updates.lock(), &result);
    h.close().await;
}

#[tokio::test]
async fn responses_websocket_exhaustion_resets_http_retries_and_keeps_next_prompt_on_http() {
    let upstream = MockServer::builder().start().await;
    let busy = ResponseTemplate::new(503)
        .insert_header("retry-after", "0")
        .set_body_json(json!({"error":{"message":"busy"}}));
    Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .respond_with(busy.clone())
        .mount(&upstream)
        .await;
    let posts = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |_: &wiremock::Request| {
            if posts.fetch_add(1, Ordering::Relaxed) == 0 {
                busy.clone()
            } else {
                ResponseTemplate::new(200)
                    .set_body_raw(responses_stream("完成"), "text/event-stream")
            }
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_responses",
        "[defaults.models.gpt-test]\nwebsocket=true\nretry.max_attempts=2",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    for text in ["开始", "继续"] {
        assert_eq!(h.prompt(&id, text).await.message.text(), "完成");
    }
    let requests = upstream.received_requests().await.unwrap();
    // 启动预热不扣正式预算；WS 和 HTTP 分别有一次重试。
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "GET", "GET", "POST", "POST", "POST"]
    );
    {
        let updates = h.updates.lock();
        let fallbacks = updates.iter().filter(|event| {
            matches!(event, SessionUpdate::GuardNotice { transient: false, terminal: false, message, .. }
                if message.contains("WebSocket") && message.contains("HTTP"))
        });
        assert_eq!(fallbacks.count(), 1);
        assert!(
            !updates
                .iter()
                .any(|event| matches!(event, SessionUpdate::GenerationRetry { .. }))
        );
    }
    h.close().await;
}

#[tokio::test]
async fn persistent_codex_uses_local_clock_and_keeps_turn_deadline() {
    let upstream = MockServer::builder().start().await;
    let step = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |_: &wiremock::Request| {
            let index = step.fetch_add(1, Ordering::SeqCst);
            let stream = if index < 2 {
                let done = json!({"type":"response.completed","response":{
                    "status":"completed", "reasoning":{"effort":"disabled"},
                    "output":[{"type":"function_call", "namespace":"clock", "name":"curr_time",
                        "arguments":"{}", "call_id":format!("clock-{}", index + 1)}]
                }});
                format!("data: {done}\n\n")
            } else {
                responses_stream("完成")
            };
            ResponseTemplate::new(200)
                .insert_header(
                    "x-codex-turn-state",
                    if index == 0 { "first" } else { "later" },
                )
                .set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_responses",
        "test/gpt-test:persistent",
        "none",
        "[compaction]\nenabled=false\n[defaults.models.gpt-test]\nthinking_levels=['low','persistent']",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "报时").await.message.text(), "完成");
    let deadline = h
        .updates
        .lock()
        .iter()
        .find_map(|event| match event {
            SessionUpdate::PersistentDeadline {
                deadline,
                local: true,
                ..
            } => Some(deadline.clone()),
            _ => None,
        })
        .unwrap();
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    let header = "x-codex-turn-state";
    assert!(!requests[0].headers.contains_key(header));
    let mut prefix = Vec::new();
    for request in &requests {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["reasoning"]["effort"], "disabled");
        assert!(body.pointer("/reasoning/experimental/persistent").is_none());
        let tools = body["tools"].as_array().unwrap();
        assert!(!tools.iter().any(|t| t["type"] == "clock"));
        let clock = tools
            .iter()
            .find(|t| t["type"] == "namespace" && t["name"] == "clock")
            .unwrap();
        assert_eq!(clock["tools"][0]["name"], "curr_time");
        assert_eq!(clock["tools"][1]["name"], "sleep");
        let input = body["input"].as_array().unwrap();
        if !prefix.is_empty() {
            assert_eq!(request.headers[header], "first");
            assert!(input.len() > prefix.len() && input.starts_with(&prefix));
        }
        prefix.clone_from(input);
        assert!(
            input.last().unwrap()["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&deadline)
        );
    }
    let replay: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let input = replay["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .any(|item| item["namespace"] == "clock" && item["name"] == "curr_time")
    );
    let result = input
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == "clock-1")
        .unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(result["output"].as_str().unwrap()).is_ok());
    assert_eq!(h.prompt(&id, "再报时").await.message.text(), "完成");
    let next = upstream.received_requests().await.unwrap();
    assert!(!next[3].headers.contains_key(header));
    h.close().await;
}

#[tokio::test]
async fn persistent_reports_deadline_once_and_rejects_silent_downgrade() {
    let upstream = MockServer::builder().start().await;
    let step = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |_: &wiremock::Request| {
            let stream = if step.fetch_add(1, Ordering::SeqCst) == 0 {
                let item = json!({"type":"reasoning_deadline","deadline":"2030-01-02T00:00:00Z","reason":"activated"});
                let added = json!({"type":"response.output_item.added","output_index":0,"item":item});
                let done = json!({"type":"response.completed","response":{"status":"completed","output":[
                    item, {"type":"message","content":[{"type":"output_text","text":"已完成"}]}
                ]}});
                format!("data: {added}\n\ndata: {done}\n\n")
            } else {
                responses_stream("普通回答")
            };
            ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_responses",
        "test/gpt-test:persistent",
        "none",
        "[compaction]\nenabled=false\n[defaults.models.gpt-test]\nthinking_levels=['low','persistent']\n[defaults.models.gpt-test.compat]\npersistent_protocol='native'",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "第一轮").await.message.text(), "已完成");
    let result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id,
            input: vec![InputPart::Text {
                text: "第二轮".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await;
    assert!(result.is_err());
    {
        let updates = h.updates.lock();
        let deadlines: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::PersistentDeadline { deadline, .. } => Some(deadline.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deadlines, ["2030-01-02T00:00:00Z"]);
        assert!(updates.iter().any(|update| matches!(update,
            SessionUpdate::Error { message, retryable: false, .. } if message.contains("持续推理")
        )));
    }
    h.close().await;
}

#[tokio::test]
async fn disabled_auto_threshold_keeps_manual_compaction_available() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert!(
                body.get("context_management").is_none(),
                "请求不得携带已移除的服务端压缩参数"
            );
            if body["stream"] == true {
                ResponseTemplate::new(200).set_body_raw(responses_stream("自动已关闭"), "text/event-stream")
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "id": "resp_c",
                    "model": "gpt-test",
                    "status": "completed",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": support::soft_checkpoint("checkpoint")}]}],
                    "usage": {"input_tokens": 10, "output_tokens": 2},
                }))
            }
        })
        .mount(&upstream)
        .await;
    // 一 token 阈值确保 auto=false 确实阻止按阈值压缩。
    let h = Harness::new(
        &upstream.uri(),
        "openai_responses",
        "[compaction]\nmethod='moc'\nthreshold={mode='tokens',value=1}\nauto=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h.prompt(&id, "auto 关闭后不自动压缩").await;
    assert_eq!(result.finish_reason, FinishReason::Stop);
    assert!(
        !h.updates
            .lock()
            .iter()
            .any(|event| { matches!(event, SessionUpdate::ContextCompacted { .. }) })
    );
    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .unwrap();
    assert_eq!(compacted.method, "soft");
    h.close().await;
}

// 工具输出会按自动压缩阈值预分预算。先完整写入待裁剪的历史，再用真实配置切换触发阈值。
async fn set_auto_compaction(h: &Harness, enabled: bool) {
    let cwd = h.root.path().join("work").to_string_lossy().into_owned();
    let ConfigReply::Settings(view) = h
        .client
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("应返回配置文档");
    };
    let mut document = view.document;
    document["compaction"]["auto"] = json!(enabled);
    h.client
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd,
            document,
            revision: view.revision,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn shake_shrinks_repeated_reads_and_keeps_tool_history_replayable() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let step = seen.fetch_add(1, Ordering::SeqCst);
            let response = if step < 4 && step.is_multiple_of(2) {
                tool_stream(vec![(
                    &format!("read{step}"),
                    "read",
                    json!({"path":"large.txt"}),
                )])
            } else {
                text_stream("已读")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nkeep_recent_tokens=0\nprotect_recent_tool_tokens=0\n\
         auto=false\nmid_prompt=false\nthreshold={mode='tokens',value=20000}\n\
         [compaction.shake]\nsoft_trim_chars=64",
    )
    .await;
    std::fs::write(
        h.root.path().join("work/large.txt"),
        // 固定系统提示词约 5k token；单行控制在 read 的 4 KB 限额内，14 行加标题行共 15 行（< 16），
        // 避免触发 sparse 折叠；单份低于 20k、两份超过 20k，裁剪后低于半数 10k。
        format!("{}\n", "内容".repeat(600)).repeat(14),
    )
    .unwrap();
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "第一次读取").await;
    h.prompt(&id, "再次读取").await;
    set_auto_compaction(&h, true).await;
    // 自动压缩在 shake 腾出足够空间时直接结束，不等待摘要模型。
    h.prompt(&id, "验证回放").await;
    let updates = h.updates.lock().clone();
    assert!(
        updates.iter().any(|update| matches!(
            update,
            SessionUpdate::ContextCompacted { tokens_before, tokens_after, full: false, .. }
                if tokens_after * 2 < *tokens_before
        )),
        "本地裁剪应标记为非全量压缩并回收过半占用：{updates:?}"
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, SessionUpdate::ContextCompactionStarted)),
        "本地裁剪瞬时可成，不应出现等待模型中的提示：{updates:?}"
    );
    let loaded = h.load(&id).await;
    let outputs: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].content, "[superseded by a later read]");
    assert_eq!(outputs[1].content, "[tool output pruned]");
    h.close().await;
}

#[tokio::test]
async fn background_pipes_and_pty_reap_killed_jobs_and_keep_logs() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST")).respond_with(move |_: &wiremock::Request| {
        let response = match count.fetch_add(1, Ordering::SeqCst) {
            0 => tool_stream(vec![
                ("pipe_start", "bash", json!({"description":"Start a piped job","command":"printf pipe-ready; exec sleep 60","async":true})),
                ("pty_start", "bash", json!({"description":"Start a PTY job","command":"printf pty-ready; exec sleep 60","async":true,"pty":true})),
            ]),
            1 => tool_stream(vec![
                ("pipe_stop", "job", json!({"op":"kill","job_id":"job_1"})),
                ("pty_stop", "job", json!({"op":"kill","job_id":"job_2"})),
                // 等待窗口覆盖整轮提示的时限，允许慢平台完成进程回收。
                ("pipe_wait", "job", json!({"op":"wait","job_id":"job_1","timeout_secs":30})),
                ("pty_wait", "job", json!({"op":"wait","job_id":"job_2","timeout_secs":30})),
            ]),
            2 => tool_stream(vec![("pty_again", "bash", json!({"description":"Restart the PTY job","command":"exec sleep 60","async":true,"pty":true,"lifecycle":"persistent"}))]),
            3 => tool_stream(vec![("pty_kill", "job", json!({"op":"kill","job_id":"job_3"}))]),
            5 => tool_stream(vec![("after_resume", "bash", json!({"description":"Print the resume marker","command":"printf resumed"}))]),
            _ => text_stream("已回收"),
        };
        ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
    }).mount(&upstream).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        h.prompt(&id, "执行后台生命周期验收"),
    )
    .await
    .unwrap();
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    let output = |id: &str| {
        results
            .iter()
            .find(|result| result.tool_call_id == id)
            .unwrap()
            .content
            .as_str()
    };
    // 停杀回收由 JobFinished 事件佐证；事件流是确定信号，不靠轮询猜时点。
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut reaped = std::collections::HashSet::new();
        while reaped.len() < 2 {
            if let SessionUpdate::JobFinished { job } = events.recv().await.expect("事件流开启")
                && job.status == JobStatus::Killed
                && matches!(job.job_id.as_str(), "job_1" | "job_2")
            {
                reaped.insert(job.job_id.clone());
            }
        }
    })
    .await
    .expect("job_1/job_2 必须被杀并回收");
    for call in ["pipe_wait", "pty_wait"] {
        let text = output(call);
        // 同批 kill 与 wait 并发执行，启动日志和停杀期间的输出都不能提前结束等待。
        assert!(
            text.starts_with("Killed\njob finished"),
            "{call} 应等到任务被回收：{text}"
        );
    }
    assert_eq!(output("pipe_stop"), "Killed");
    assert_eq!(output("pty_stop"), "Killed");
    assert_eq!(output("pty_kill"), "Killed");
    assert!(results.iter().all(|result| !result.is_error));
    let original_uri = output("pipe_start")
        .split("log: ")
        .nth(1)
        .expect("job log URI");
    let file_name = original_uri
        .strip_prefix("artifact://jobs/")
        .expect("job log URI 形状");
    let original_log = h
        .root
        .path()
        .join("sessions")
        .read_dir()
        .expect("sessions")
        .filter_map(Result::ok)
        .find(|entry| entry.path().join(&id).is_dir())
        .expect("session sidecar")
        .path()
        .join(&id)
        .join("jobs")
        .join(file_name);
    let before = std::fs::read(&original_log).unwrap();
    assert_eq!(before, b"pipe-ready", "被杀任务的输出应完整落盘");
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    h.prompt(&id, "恢复后执行新命令").await;
    assert_eq!(std::fs::read(&original_log).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(original_log.with_file_name("job_4.log")).unwrap(),
        "resumed"
    );
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn oversized_read_line_does_not_block_later_anchors_or_replace_symlinks() {
    let upstream = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let response = match count.fetch_add(1, Ordering::SeqCst) {
                0 => tool_stream(vec![("read_link", "read", json!({"path":"alias.txt"}))]),
                1 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let result = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|message| message["tool_call_id"] == "read_link")
                        .unwrap();
                    let output = support::content::content_text(&result["content"]);
                    let notice = output
                        .lines()
                        .find(|line| line.contains("content omitted"))
                        .expect("read 输出应有长行占位通知");
                    assert!(notice.contains("byte_offset=512"));
                    assert!(
                        notice.contains(&format!("] {}…", "x".repeat(512))),
                        "占位通知应附带行首 512 字节只读预览"
                    );
                    let after: usize = output
                        .lines()
                        .find_map(|line| line.strip_suffix("│short"))
                        .expect("read 输出应展示 short 行")
                        .parse()
                        .expect("short 行前缀应是行号");
                    let header = output.lines().next().expect("read 输出应有头部");
                    let tag = &header[header.rfind('#').expect("头部应带 tag") + 1
                        ..header.rfind(']').expect("头部应以 ] 结尾")];
                    tool_stream(vec![(
                        "edit_link",
                        "edit",
                        json!({"path":"alias.txt","tag":tag,"edits":{"insert":[{"after":after,"text":"inserted"}]}}),
                    )])
                }
                _ => text_stream("已编辑真实目标"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let target = h.root.path().join("work/target.txt");
    let link = h.root.path().join("work/alias.txt");
    let prefix = "x".repeat(60_000);
    std::fs::write(&target, format!("{prefix}\nshort\nlast\n")).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "读取并编辑符号链接").await;
    assert!(link.is_symlink());
    assert_eq!(
        std::fs::read_to_string(target).unwrap(),
        format!("{prefix}\nshort\ninserted\nlast\n")
    );
    assert!(
        h.load(&id)
            .await
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .all(|result| !result.is_error)
    );
    h.close().await;
}

#[tokio::test]
async fn disabled_auto_continue_finishes_after_compaction_without_a_stream_request() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_ne!(body["stream"], true);
            ResponseTemplate::new(200)
                .set_body_json(complete(&support::soft_checkpoint("checkpoint")))
        })
        .expect(1)
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nthreshold={mode='tokens',value=1}\nauto_continue=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let result = h.prompt(&id, "保留用户任务，压缩后等待下一次输入").await;
    assert_eq!(
        result.finish_reason,
        FinishReason::Other("compacted".into())
    );
    assert!(h.updates.lock().iter().any(
        |event| matches!(event, SessionUpdate::ContextCompacted { method, .. } if method == "soft")
    ));
    h.close().await;
}

#[tokio::test]
async fn cancellation_during_compaction_finishes_without_waiting_for_the_upstream() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, gate) = tokio::sync::oneshot::channel();
    let upstream = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).await.unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        assert_ne!(request["stream"], true);
        assert!(
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["content"].as_str().is_some_and(|content| {
                        content.contains("You are compressing an agent conversation")
                    })
                })
        );
        entered.send(()).unwrap();
        let _ = gate.await;
    });
    let h = Harness::new(
        &url,
        "openai_chat",
        "[compaction]\nmethod='moc'\nthreshold={mode='tokens',value=1}",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let client = h.client.clone();
    let sid = id.clone();
    let prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text {
                    text: "压缩时取消".into(),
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
    tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(
        h.client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None,
            })
            .await
            .unwrap()
            .cancelled
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), prompt)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.finish_reason, FinishReason::Cancelled);
    // 取消不释放写租约。
    h.assert_write_lease_held(&id).await;
    let loaded = h.load(&id).await;
    assert_eq!(loaded.entries[0].message.text(), "压缩时取消");
    assert!(
        loaded.session.lock.is_none(),
        "自身持锁不应投影为外部只读锁"
    );
    release.send(()).unwrap();
    upstream.await.unwrap();
    h.close().await;
}

#[tokio::test]
async fn failed_manual_compaction_preserves_upstream_error_and_history() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                ResponseTemplate::new(200).set_body_raw(text_stream("已记录"), "text/event-stream")
            } else {
                ResponseTemplate::new(503).set_body_json(json!({
                    "error": {"message": "压缩模型拒绝输入", "code": "invalid_request"}
                }))
            }
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "[compaction]\nmethod='moc'").await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "保留这个用户请求").await;
    let before = h.load(&id).await;
    let error = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("压缩模型拒绝输入"));
    let updates = h.updates.lock().clone();
    let started = updates
        .iter()
        .position(|update| matches!(update, SessionUpdate::ContextCompactionStarted))
        .expect("压缩开始事件");
    let failure = updates
        .iter()
        .position(|update| matches!(update, SessionUpdate::ContextCompactionFailed { .. }))
        .expect("压缩失败事件");
    assert!(started < failure, "开始必须早于失败：{updates:?}");
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, SessionUpdate::ContextCompacted { .. })),
        "失败时不能报完成：{updates:?}"
    );
    // 压缩失败同样不释放写租约。
    h.assert_write_lease_held(&id).await;
    let after = h.load(&id).await;
    assert_eq!(after.entries, before.entries);
    assert!(after.session.lock.is_none(), "自身持锁不应投影为外部只读锁");
    h.close().await;
}

/// 建立一个含可剪枝 `read` 工具结果的会话；`extra` 追加压缩配置。
async fn prunable_session(extra: &str, summary: &str) -> (Harness, String, MockServer) {
    let workspace = tempfile::tempdir().expect("临时目录");
    let long_file = workspace.path().join("long.txt");
    let content = format!("{}\n{}", support::PRUNE_MARKER, "长输出".repeat(800));
    std::fs::write(&long_file, &content).expect("写长文件");
    let upstream = MockServer::builder().start().await;
    support::mount_read_round(&upstream, &long_file, summary).await;
    let h = Harness::new(&upstream.uri(), "openai_chat", extra).await;
    let id = h.session(SessionEngine::Standard).await;
    let loaded = h.prompt(&id, "读取长文件").await;
    assert_eq!(loaded.message.text(), "已读取");
    let texts = support::tool_result_texts(&h.load(&id).await);
    assert!(
        texts
            .iter()
            .any(|text| text.contains(support::PRUNE_MARKER)),
        "会话必须先落下可剪枝的工具结果"
    );
    (h, id, upstream)
}

const PRUNABLE_MOC: &str = "[compaction]\nmethod='moc'\nthreshold={mode='tokens',value=900000}\n\
    protect_recent_tool_tokens=0\n[compaction.shake]\nsoft_trim_chars=100\nhead_chars=10\ntail_chars=10\n";

#[tokio::test]
async fn repeated_shake_replaces_runtime_after_soft_even_after_reload() {
    let upstream = MockServer::builder().start().await;
    let round = AtomicUsize::new(0);
    let trigger_only = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trigger_flag = Arc::clone(&trigger_only);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), dense_shake_input()).unwrap();
    let path = file.path().to_owned();
    Mock::given(method("POST"))
        .respond_with(move |req: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            if body["stream"] != true {
                return ResponseTemplate::new(200)
                    .set_body_json(complete(&support::soft_checkpoint("归档验证")));
            }
            if trigger_flag.load(Ordering::SeqCst) {
                return ResponseTemplate::new(200)
                    .set_body_raw(text_stream("已触发"), "text/event-stream");
            }
            let step = round.fetch_add(1, Ordering::SeqCst);
            let stream = if step % 2 == 0 {
                tool_stream(vec![
                    (
                        "todos",
                        "todo",
                        json!({"op":"init","items":[format!("第{step}次任务"), "检查"]}),
                    ),
                    ("read", "read", json!({"path":path})),
                ])
            } else {
                text_stream("完成")
            };
            ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nkeep_recent_tokens=0\nprotect_recent_tool_tokens=0\n\
         auto=false\nmid_prompt=false\nthreshold={mode='tokens',value=18000}\n\
         [compaction.shake]\nsoft_trim_chars=100\nhead_chars=10\ntail_chars=10\n",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let mut durable = None;
    for index in 0..3 {
        h.prompt(&id, "归档验证").await;
        if index == 0 {
            let result = h
                .client
                .call::<SessionCompact>(SessionCompactParams {
                    session_id: id.clone(),
                    model: None,
                })
                .await
                .unwrap();
            assert!(result.full);
            assert_eq!(result.method, "soft");
        } else {
            // 后续两轮通过阈值自动压缩触发纯 shake。
            set_auto_compaction(&h, true).await;
            trigger_only.store(true, Ordering::SeqCst);
            h.prompt(&id, "触发裁剪").await;
            trigger_only.store(false, Ordering::SeqCst);
            if index == 1 {
                set_auto_compaction(&h, false).await;
            }
        }
        let paths = store.find(&id).await.unwrap().unwrap();
        let entries = store.read_entries(&paths).await.unwrap();
        let (entry_id, method, full, stages) = entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                moc_core::session::entries::Entry::Compaction {
                    id,
                    method,
                    full,
                    stages,
                    ..
                } => Some((id.as_str(), method.as_str(), *full, stages)),
                _ => None,
            })
            .expect("压缩检查点已落盘");
        assert_eq!(full, Some(index == 0), "第 {index} 轮压缩阶段：{stages:?}");
        assert_eq!(method, "soft");
        let adoption = moc_core::compact::diagnostics::Adoption::load(&paths, entry_id).unwrap();
        assert_eq!(adoption.is_some(), index == 0, "纯裁剪不能继承采纳记录");
        let state = store.read_state(&paths).await.unwrap();
        if index == 0 {
            durable.clone_from(&state.summary);
        }
        assert_eq!(state.summary, durable);
        let text: String = moc_core::compact::replay::model_messages(&state, None, None)
            .iter()
            .map(moc_llm::Message::text)
            .collect();
        assert_eq!(text.matches("<compaction-history>").count(), 1);
        assert_eq!(text.matches("<compaction-runtime>").count(), 1);
        let runtime = text
            .split_once("<compaction-runtime>")
            .unwrap()
            .1
            .split_once("</compaction-runtime>")
            .unwrap()
            .0;
        assert!(
            runtime.contains(&format!("第{}次任务", index * 2)),
            "index={index} runtime={runtime:?}"
        );
        assert_eq!(runtime.matches("次任务").count(), 1);
    }
    h.close().await;
}

// 14 行正文避开稀疏摘录，单行低于 read 的 4 KB 限额，整份输出能越过自动压缩阈值。
fn dense_shake_input() -> String {
    let dense_line = (0..650)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{}\n{}",
        support::PRUNE_MARKER,
        format!("{dense_line}\n").repeat(13)
    )
}

#[tokio::test]
async fn shake_archives_the_full_pre_compaction_history() {
    let workspace = tempfile::tempdir().expect("临时目录");
    let long_file = workspace.path().join("long.txt");
    let content = dense_shake_input();
    std::fs::write(&long_file, &content).expect("写长文件");
    let upstream = MockServer::builder().start().await;
    support::mount_read_round(&upstream, &long_file, "压缩摘要").await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nkeep_recent_tokens=0\nprotect_recent_tool_tokens=0\n\
         auto=false\nmid_prompt=false\nthreshold={mode='tokens',value=14000}\n\
         [compaction.shake]\nsoft_trim_chars=100\nhead_chars=10\ntail_chars=10\n",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let loaded = h.prompt(&id, "读取长文件").await;
    assert_eq!(loaded.message.text(), "已读取");
    // 模拟归档介质不可写，不能改写 transcript、提交成功 checkpoint 或改走模型摘要。
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(&id).await.unwrap().unwrap();
    std::fs::create_dir_all(&paths.sidecar).unwrap();
    std::fs::write(paths.compaction(), "不是目录").unwrap();
    let before = h.load(&id).await;
    let requests = upstream.received_requests().await.unwrap().len();
    h.client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect_err("不能归档时必须停止裁剪");
    let failed = h.load(&id).await;
    assert_eq!(
        support::tool_result_texts(&failed),
        support::tool_result_texts(&before)
    );
    assert_eq!(
        failed
            .entries
            .iter()
            .filter(|entry| entry.compaction.is_some())
            .count(),
        0
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), requests);
    std::fs::remove_file(paths.compaction()).unwrap();
    set_auto_compaction(&h, true).await;
    h.prompt(&id, "触发裁剪").await;
    let (method, full, tokens_before, tokens_after, stages) = support::transcript_entries(&h, &id)
        .await
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            moc_core::session::entries::Entry::Compaction {
                method,
                full,
                tokens_before,
                tokens_after,
                stages,
                ..
            } => Some((method, full, tokens_before, tokens_after, stages)),
            _ => None,
        })
        .expect("本地剪枝压缩");
    assert_eq!(method, "shake");
    assert_eq!(full, Some(false));
    assert_eq!(stages.len(), 1, "纯裁剪只有 shake 一段");
    assert_eq!(stages[0].method, "shake");
    assert_eq!(stages[0].tokens_before, tokens_before);
    assert_eq!(stages[0].tokens_after, tokens_after);

    // 整表 rewrite 之后会话里只剩剪枝结果。
    let texts = support::tool_result_texts(&h.load(&id).await);
    assert!(
        texts
            .iter()
            .all(|text| !text.contains(support::PRUNE_MARKER)),
        "压缩后 transcript 不应保留原始长输出"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("[tool output pruned]")),
        "shake 必须真的剪枝"
    );

    // 归档承诺给模型的是完整压缩前历史，不能是剪枝后的内容。
    let mut segments: Vec<_> = std::fs::read_dir(paths.compaction())
        .expect("归档目录")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"segment-"))
        })
        .collect();
    assert!(!segments.is_empty(), "压缩必须写出历史归档");
    segments.sort();
    let mut archive = String::new();
    for segment in segments {
        let data = std::fs::read(&segment).expect("读取归档段");
        let data = if segment.extension().is_some_and(|ext| ext == "zst") {
            zstd::decode_all(&data[..]).expect("解压归档段")
        } else {
            data
        };
        archive.push_str(std::str::from_utf8(&data).expect("归档段应为 UTF-8"));
    }
    assert!(
        archive.contains(support::PRUNE_MARKER),
        "归档必须包含压缩前的完整工具输出"
    );
    assert!(
        !archive.contains("[tool output pruned]"),
        "归档不得记录剪枝后的占位内容"
    );
    h.close().await;
}

/// 手动压缩即使 shake 已腾出足够空间，仍继续走完 soft 摘要并上报两段阶段链。
#[tokio::test]
async fn manual_compact_runs_soft_even_when_shake_creates_headroom() {
    let (h, id, upstream) =
        prunable_session(PRUNABLE_MOC, &support::soft_checkpoint("手动全流程")).await;
    let requests = upstream.received_requests().await.unwrap().len();
    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect("手动压缩应走完 shake 与 soft");
    assert_eq!(compacted.method, "soft");
    assert!(compacted.full);
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        requests + 1,
        "即使 shake 已腾出空间，手动压缩仍应调用摘要模型"
    );
    assert_eq!(compacted.stages.len(), 2, "阶段链应同时包含 shake 与 soft");
    assert_eq!(compacted.stages[0].method, "shake");
    assert_eq!(compacted.stages[0].tokens_before, compacted.tokens_before);
    assert_eq!(compacted.stages[1].method, "soft");
    assert_eq!(
        compacted.stages[1].tokens_before,
        compacted.stages[0].tokens_after
    );
    assert_eq!(compacted.stages[1].tokens_after, compacted.tokens_after);

    let texts = support::tool_result_texts(&h.load(&id).await);
    assert!(
        texts
            .iter()
            .all(|text| !text.contains(support::PRUNE_MARKER))
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("[tool output pruned]"))
    );

    let updates = h.updates.lock().clone();
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::ContextCompactionStarted))
            .count(),
        1
    );
    assert!(updates.iter().any(|update| matches!(
        update,
        SessionUpdate::ContextCompacted {
            method,
            full: true,
            stages,
            ..
        } if method == "soft" && stages.len() == 2
    )));
    h.close().await;
}

/// 关闭 `compaction.shake.enabled` 后跳过本地裁剪，直接由模型生成摘要且只上报一段 `soft`。
#[tokio::test]
async fn shake_disabled_skips_pruning_and_runs_soft_directly() {
    let config = format!("{PRUNABLE_MOC}enabled=false\n");
    let (h, id, upstream) = prunable_session(&config, &support::soft_checkpoint("跳过裁剪")).await;
    let requests = upstream.received_requests().await.unwrap().len();
    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect("关闭 shake 后应直接走完 soft 摘要");
    assert_eq!(compacted.method, "soft");
    assert!(compacted.full);
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        requests + 1
    );
    assert_eq!(compacted.stages.len(), 1, "关闭 shake 后阶段链应只有 soft");
    assert_eq!(compacted.stages[0].method, "soft");

    let texts = support::tool_result_texts(&h.load(&id).await);
    assert!(
        texts
            .iter()
            .any(|text| text.contains(support::PRUNE_MARKER)),
        "关闭 shake 后不得改写原始工具输出"
    );
    assert!(
        texts
            .iter()
            .all(|text| !text.contains("[tool output pruned]"))
    );
    h.close().await;
}

/// 裁剪没腾出空间时会继续走摘要；整条链只报一个终态，且按全量压缩呈现。
#[tokio::test]
async fn shake_without_headroom_rolls_into_soft_and_reports_one_terminal_event() {
    let workspace = tempfile::tempdir().expect("临时目录");
    let long_file = workspace.path().join("long.txt");
    let content = format!("{}\n{}", support::PRUNE_MARKER, "长输出".repeat(800));
    std::fs::write(&long_file, &content).expect("写长文件");
    let upstream = MockServer::builder().start().await;
    support::mount_read_round(&upstream, &long_file, &support::soft_checkpoint("压缩摘要")).await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nauto=false\nmethod='moc'\n\
         threshold={mode='tokens',value=1}\nprotect_recent_tool_tokens=0\n\
         [compaction.shake]\nsoft_trim_chars=100\nhead_chars=10\ntail_chars=10",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let loaded = h.prompt(&id, "读取长文件").await;
    assert_eq!(loaded.message.text(), "已读取");
    // 诊断目录不可写时，已提交的 soft 不能被当成摘要失败而再提交一次 shake。
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(&id).await.unwrap().unwrap();
    std::fs::create_dir_all(&paths.sidecar).unwrap();
    std::fs::write(paths.compaction_diagnostics(), "不是目录").unwrap();
    let requests = upstream.received_requests().await.unwrap().len();

    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect("先裁剪后摘要");
    assert_eq!(compacted.method, "soft", "裁剪没腾出空间时应继续摘要");
    assert!(compacted.full);
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        requests + 1
    );
    // 一次压缩只落一条 checkpoint：阶段链首尾相接，记下 shake 与摘要各自的贡献。
    let stages: Vec<_> = compacted
        .stages
        .iter()
        .map(|stage| {
            (
                stage.method.as_str(),
                stage.tokens_before,
                stage.tokens_after,
            )
        })
        .collect();
    assert_eq!(stages.len(), 2, "先裁剪后摘要应有两段：{stages:?}");
    assert_eq!(stages[0].0, "shake");
    assert_eq!(stages[0].1, compacted.tokens_before);
    assert_eq!(stages[1].0, "soft");
    assert_eq!(stages[1].1, stages[0].2);
    assert_eq!(stages[1].2, compacted.tokens_after);
    let checkpoints = support::transcript_entries(&h, &id)
        .await
        .iter()
        .filter(|entry| matches!(entry, moc_core::session::entries::Entry::Compaction { .. }))
        .count();
    assert_eq!(checkpoints, 1, "混合压缩只提交一条 checkpoint");

    let updates = h.updates.lock().clone();
    let completed: Vec<_> = updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ContextCompacted {
                method,
                full,
                stages,
                ..
            } => Some((method.as_str(), *full, stages.len())),
            _ => None,
        })
        .collect();
    assert_eq!(
        completed,
        vec![("soft", true, 2)],
        "一次压缩只报一个终态：{updates:?}"
    );
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::ContextCompactionStarted))
            .count(),
        1,
        "开始事件只发一次：{updates:?}"
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, SessionUpdate::ContextCompactionFailed { .. })),
        "成功的压缩不应报失败：{updates:?}"
    );
    h.close().await;
}

#[tokio::test]
async fn compaction_failure_keeps_entries_appended_by_the_failed_method() {
    let (h, id, _upstream) = prunable_session(
        "[compaction]\nmethod='moc'\nthreshold={mode='tokens',value=900000}\n\
         protect_recent_tool_tokens=0\n[compaction.shake]\nenabled=false\nsoft_trim_chars=100\n\
         head_chars=10\ntail_chars=10\n",
        "",
    )
    .await;
    // 首次退化输出会记录用量，随后修复请求被上游拒绝，压缩不提交 checkpoint。
    _upstream.reset().await;
    let attempts = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(complete(""))
            } else {
                ResponseTemplate::new(401).set_body_json(json!({
                    "error": {"message": "summary repair denied"}
                }))
            }
        })
        .mount(&_upstream)
        .await;
    // 先在关闭 shake 时触发一次失败摘要，再启用 shake 做整表 rewrite，确认不丢失失败摘要用量。
    let before = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    h.client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect_err("摘要修复被拒绝必须失败");
    let failed = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(_upstream.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        failed.total.calls,
        before.total.calls + 2,
        "摘要和修复请求均须计量"
    );
    assert_eq!(failed.total.failed_calls, before.total.failed_calls + 1);
    let cwd = h.root.path().join("work").to_string_lossy().into_owned();
    let moc_protocol::ConfigReply::Settings(view) = h
        .client
        .call::<moc_protocol::ConfigManage>(moc_protocol::ConfigAction::Read {
            scope: moc_protocol::ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("应返回配置文档");
    };
    let mut edited = view.document;
    edited["compaction"]["shake"]["enabled"] = json!(true);
    h.client
        .call::<moc_protocol::ConfigManage>(moc_protocol::ConfigAction::Save {
            scope: moc_protocol::ConfigScope::Global,
            cwd,
            document: edited,
            revision: view.revision,
        })
        .await
        .unwrap();
    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .expect("失败后由 shake 接管");
    assert_eq!(compacted.method, "shake");
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: id.clone(),
        })
        .await
        .expect("会话用量");
    // 手动压缩在本地裁剪后仍会请求摘要，第二次 401 也要计量。整表重写须保留原有用量。
    assert_eq!(_upstream.received_requests().await.unwrap().len(), 3);
    assert_eq!(usage.total.calls, failed.total.calls + 1);
    assert_eq!(usage.total.failed_calls, failed.total.failed_calls + 1);
    assert_eq!(
        (usage.total.input_tokens, usage.total.output_tokens),
        (failed.total.input_tokens, failed.total.output_tokens),
        "本地裁剪和零 token 的失败请求不能改变已有 token 用量"
    );
    let disk = support::transcript_entries(&h, &id)
        .await
        .iter()
        .filter(|entry| matches!(entry, moc_core::session::entries::Entry::Usage { .. }))
        .count();
    assert_eq!(
        disk, usage.total.calls as usize,
        "磁盘与内存的用量记录必须一致"
    );
    h.close().await;
}

#[tokio::test]
async fn thinking_signature_invalid_auto_strips_old_reasoning_and_retries() {
    let upstream = MockServer::builder().start().await;
    let first_stream = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\n",
        json!({"type":"response.created","response":{"id":"resp_1","model":"gpt-test"}}),
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "id": "rs_0e67891c",
                "type": "reasoning",
                "summary": [],
                "encrypted_content": "gAAAAAB_old_channel_secret"
            }
        }),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"第一轮回答"}),
        json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message"}]}})
    );
    let second_stream = responses_stream("剥离旧思考后重试成功");
    let turn = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let step = turn.fetch_add(1, Ordering::SeqCst);
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let has_reasoning_item = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item.get("type").and_then(Value::as_str) == Some("reasoning"));
            if step == 0 {
                return ResponseTemplate::new(200)
                    .set_body_raw(first_stream.clone(), "text/event-stream");
            }
            if has_reasoning_item {
                return ResponseTemplate::new(400).set_body_json(json!({
                    "error": {
                        "message": "The encrypted content for item rs_0e67891c could not be verified. Reason: Encrypted content could not be decrypted or parsed.",
                        "code": "thinking_signature_invalid"
                    }
                }));
            }
            ResponseTemplate::new(200).set_body_raw(second_stream.clone(), "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let h = Harness::new(
        &upstream.uri(),
        "openai_responses",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;

    let first = h.prompt(&id, "第一轮").await;
    assert_eq!(first.message.text(), "第一轮回答");

    let second = h.prompt(&id, "切换渠道后继续").await;
    assert_eq!(second.finish_reason, FinishReason::Stop);
    assert_eq!(second.message.text(), "剥离旧思考后重试成功");

    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(
        requests.len(),
        3,
        "应发送：第1轮、第2轮400失败、第2轮剥离后重试"
    );
    let retry_body: Value = serde_json::from_slice(&requests[2].body).unwrap();
    let retry_input = retry_body["input"].as_array().unwrap();
    assert!(
        !retry_input
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some("reasoning")),
        "原地重试请求不得再携带旧 reasoning 加密项：{retry_input:?}"
    );
    assert!(
        retry_input
            .iter()
            .any(|item| item.to_string().contains("第一轮回答")),
        "剥离思考后仍应保留旧助手正文"
    );

    assert!(
        h.updates.lock().iter().any(|update| matches!(
            update,
            SessionUpdate::GuardNotice { message, terminal: false, .. }
                if message.contains("历史思考签名")
        )),
        "应向前端发出非终止提示"
    );

    // 原始 transcript 中仍保留第一轮的加密思考块，供 UI 正常显示。
    let loaded = h.load(&id).await;
    assert!(
        loaded.entries.iter().any(|entry| {
            entry.message.role == Role::Assistant
                && entry.message.content.with_parts(|parts| {
                    parts
                        .iter()
                        .any(|part| matches!(part, moc_protocol::ContentPart::Reasoning(_)))
                })
        }),
        "会话历史展示不应被破坏"
    );
    h.close().await;
}

#[tokio::test]
async fn automatic_retry_discards_failed_calls_and_shares_http_budget() {
    for exhausted in [false, true] {
        let upstream = MockServer::builder().start().await;
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        Mock::given(method("POST")).respond_with(move |_: &wiremock::Request| {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            match attempt {
                0 => ResponseTemplate::new(200).set_body_raw(tool_stream(vec![("kept", "read", json!({"path":"kept.txt"}))]), "text/event-stream"),
                1 => ResponseTemplate::new(503).set_body_json(json!({"error":{"message":"unavailable"}})),
                2 => ResponseTemplate::new(200).set_body_raw(format!("data: {}\n\ndata: {}\n\n",
                    json!({"choices":[{"index":0,"delta":{"content":"失败草稿","tool_calls":[{"index":0,"id":"discarded","type":"function","function":{"name":"write","arguments":"{\"path\":\"should-not-exist.txt\",\"content\":\"bad\"}"}}]}}],"usage":{"prompt_tokens":12,"completion_tokens":3}}),
                    json!({"error":{"code":"rate_limit_exceeded","message":"exceeded token rate limit"}})), "text/event-stream"),
                _ if exhausted => ResponseTemplate::new(200).set_body_raw("data: {\"error\":{\"message\":\"unknown upstream failure\"}}\n\n", "text/event-stream"),
                _ => ResponseTemplate::new(200).set_body_raw(text_stream("重试完成"), "text/event-stream"),
            }
        }).mount(&upstream).await;
        let extra = format!(
            "[compaction]\nenabled=false\n[providers.retry]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\nretry={{max_attempts=3,initial_backoff_secs=0.001,max_backoff_secs=0.001,jitter=false}}\n[providers.retry.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096",
            upstream.uri()
        );
        let h = Harness::with_roles(
            &upstream.uri(),
            "openai_chat",
            "retry/gpt-test:off",
            "none",
            &extra,
        )
        .await;
        std::fs::write(h.root.path().join("work/kept.txt"), "已完成的工具结果").unwrap();
        let id = h.session(SessionEngine::Standard).await;
        let result = h
            .client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![InputPart::Text {
                    text: "执行".into(),
                }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await;
        if exhausted {
            assert!(result.unwrap_err().to_string().contains("共尝试 3 次"));
        } else {
            let result = result.unwrap();
            assert_eq!(result.message.text(), "重试完成");
            assert!(result.usage.input_tokens >= 12);
        }
        assert_eq!(
            count.load(Ordering::SeqCst),
            4,
            "前一工具轮次一次，失败生成共用三次预算"
        );
        assert!(!h.root.path().join("work/should-not-exist.txt").exists());
        let loaded = h.load(&id).await;
        assert!(
            loaded
                .entries
                .iter()
                .all(|entry| !entry.message.text().contains("失败草稿"))
        );
        assert_eq!(
            loaded
                .entries
                .iter()
                .flat_map(|entry| entry.message.tool_results())
                .filter(|result| result.tool_call_id == "kept")
                .count(),
            1
        );
        assert!(
            h.updates
                .lock()
                .iter()
                .any(|update| matches!(update, SessionUpdate::GenerationRetry { .. }))
        );
        let requests = upstream.received_requests().await.unwrap();
        for request in &requests[2..] {
            assert!(!String::from_utf8_lossy(&request.body).contains("失败草稿"));
        }
        h.close().await;
    }
}

#[tokio::test]
async fn automatic_retry_wait_is_cancellable() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_raw(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"失败预览\"}}]}\n\ndata: {\"error\":{\"message\":\"unknown gateway error\"}}\n\n", "text/event-stream"))
        .mount(&upstream).await;
    let extra = format!(
        "[compaction]\nenabled=false\n[providers.retry]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\nretry={{max_attempts=3,initial_backoff_secs=30,max_backoff_secs=30,jitter=false}}\n[providers.retry.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "retry/gpt-test:off",
        "none",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let client = h.client.clone();
    let sid = id.clone();
    let prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid,
                input: vec![InputPart::Text {
                    text: "执行".into(),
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
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionUpdate::GenerationRetry { .. }
        ) {}
    })
    .await
    .expect("错误后应进入可取消退避");
    h.client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: id.clone(),
            operation_id: None,
        })
        .await
        .unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), prompt)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.finish_reason, FinishReason::Cancelled);
    assert!(result.message.text().is_empty());
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    assert!(
        h.load(&id)
            .await
            .entries
            .iter()
            .all(|entry| !entry.message.text().contains("失败预览"))
    );
    h.close().await;
}

#[tokio::test]
async fn manual_compact_with_custom_model_and_thinking_level_resumes_seamlessly() {
    let main_upstream = MockServer::builder().start().await;
    let compact_upstream = MockServer::builder().start().await;

    // 主模型为 OpenAI Responses（带不透明加密 reasoning item + 图片输入）。
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let text = body.to_string();
            let reply = if text.contains("CROSS-MODEL-SUMMARY-MARKER") {
                "主模型已无缝承接外部摘要。"
            } else {
                "已查看 src/app.rs 中的配置与截图。"
            };
            let sse = format!(
                concat!(
                    "event: response.output_item.done\n",
                    "data: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"ENC_BLOB\",\"summary\":[{{\"type\":\"summary_text\",\"text\":\"main reasoning\"}}]}}}}\n\n",
                    "event: response.output_text.delta\n",
                    "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{reply}\"}}\n\n",
                    "event: response.completed\n",
                    "data: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":20,\"total_tokens\":520}}}}}}\n\n"
                ),
                reply = reply,
            );
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        })
        .mount(&main_upstream)
        .await;

    // 独立压缩模型为 Anthropic Messages（纯文本不支持图片，若收到 Responses reasoning item 会直接编码失败）。
    let mut summary_body = String::from(
        "\
## Primary Request and Intent\n\
The user inspected src/app.rs and shared a screenshot.\n\
## Key Technical Concepts\n\
CROSS-MODEL-SUMMARY-MARKER\n\
## Decisions and Rejected Options\n\
None\n\
## Files and Code\n\
src/app.rs\n\
## Errors and Fixes\n\
None\n\
## Pending Jobs\n\
None\n\
## Plan Status\n\
None\n\
## Current Work\n\
Reviewed src/app.rs and screenshot details.\n\
## Next Step\n\
Continue edits on src/app.rs.\n\
## Critical Context\n\
CROSS-MODEL-SUMMARY-MARKER\n",
    );
    for index in 0..20 {
        summary_body.push_str(&format!(
            "Detail {index}: keep src/app.rs config aligned with verified constraints.\n"
        ));
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_compact_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-compact",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": summary_body}],
            "usage": {"input_tokens": 300, "output_tokens": 80}
        })))
        .mount(&compact_upstream)
        .await;

    let extra = format!(
        "[compaction]\nmethod='moc'\nauto=false\nkeep_recent_tokens=0\n[compaction.shake]\nenabled=false\n\
         [providers.test.models.main-vision]\ncontext_window=200000\nmax_output_tokens=4096\nreasoning=true\nthinking_levels=['low','high']\ninput=['text','image']\n\
         [providers.compactor]\napi='anthropic_messages'\nbase_url='{}/v1'\napi_key='k'\nretry={{max_attempts=1,max_backoff_secs=0.001}}\n\
         [providers.compactor.models.claude-compact]\ncontext_window=1000000\nmax_output_tokens=4096\nreasoning=true\nthinking_levels=['low','medium','high']\ninput=['text']\n\
         [models.fusion]\nlead='test/main-vision:high'\nsidekick='compactor/claude-compact:low'\n",
        compact_upstream.uri()
    );
    let h = Harness::with_roles(
        &main_upstream.uri(),
        "openai_responses",
        "test/main-vision:high",
        "test/main-vision:high",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;

    // 1. 校验非法参数：多词文本（旧指令）、未知模型、Fusion 组合均在空会话时即被拒绝。
    for bad in [
        "保留当前任务 与路径",
        "missing/model:low",
        "fusion",
        "fusion:test/main-vision:high+compactor/claude-compact:low",
    ] {
        assert!(
            h.client
                .call::<SessionCompact>(SessionCompactParams {
                    session_id: id.clone(),
                    model: Some(bad.into()),
                })
                .await
                .is_err(),
            "非法压缩模型必须被拒绝：{bad}"
        );
    }

    // 2. 主模型完成一轮含图片与加密思考块的对话。
    let tiny_png = moc_llm::ImageSource::Base64 {
        media_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=".into(),
    };
    let reply = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![
                InputPart::Text {
                    text: "请检查 src/app.rs 与这张截图".into(),
                },
                InputPart::Image {
                    number: None,
                    source: tiny_png,
                    detail: None,
                },
            ],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    assert!(reply.message.text().contains("src/app.rs"));

    // 3. 指定跨供应商、纯文本且带 `model://` 前缀与思考等级的压缩模型执行手动压缩。
    let selection_path = h.root.path().join("home/model-selection.toml");
    let selection_before = std::fs::read_to_string(&selection_path).ok();
    let compacted = h
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: Some("model://compactor/claude-compact:medium".into()),
        })
        .await
        .expect("跨协议纯文本模型应成功压缩含加密思考块与图片的会话");
    assert_eq!(compacted.method, "soft");
    assert!(compacted.full);
    assert_eq!(
        compacted.model.as_deref(),
        Some("compactor/claude-compact:medium")
    );

    // 校验压缩请求确实发给 compactor 且带上了 medium 思考等级、无图片块、无 reasoning item。
    let compact_reqs = compact_upstream.received_requests().await.unwrap();
    assert_eq!(compact_reqs.len(), 1);
    let compact_body: Value = serde_json::from_slice(&compact_reqs[0].body).unwrap();
    assert_eq!(compact_body["model"], "claude-compact");
    assert_eq!(compact_body["output_config"]["effort"], "medium");
    let compact_wire = compact_body.to_string();
    assert!(
        !compact_wire.contains("ENC_BLOB") && !compact_wire.contains("\"type\":\"image\""),
        "跨模型压缩输入不得残留源模型密文或纯文本模型不支持的图片块：{compact_wire}"
    );

    // 校验会话主模型未被篡改、未广播 ModelChanged、ContextCompacted 透传压缩模型。
    let updates = h.updates.lock().clone();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::ModelChanged { .. })),
        "指定压缩模型不得修改会话当前模型"
    );
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::ContextCompacted { model: Some(m), .. }
            if m == "compactor/claude-compact:medium"
    )));
    let loaded = h.load(&id).await;
    assert_eq!(loaded.session.model, "test/main-vision:high");

    // 4. 压缩完成后原主模型无缝继续对话，并收到新生成的摘要上下文。
    let continued = h.prompt(&id, "继续处理 src/app.rs").await;
    assert!(continued.message.text().contains("无缝承接外部摘要"));
    let main_reqs = main_upstream.received_requests().await.unwrap();
    assert_eq!(
        main_reqs.len(),
        2,
        "主模型首轮与续跑各 1 次请求，不承担压缩请求"
    );
    let second_body: Value = serde_json::from_slice(&main_reqs[1].body).unwrap();
    assert_eq!(second_body["model"], "main-vision");
    assert_eq!(second_body["reasoning"]["effort"], "high");
    assert!(
        second_body
            .to_string()
            .contains("CROSS-MODEL-SUMMARY-MARKER")
    );

    // 校验用量按各自真实模型记账，且未污染最近模型记忆。
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert!(
        usage
            .models
            .iter()
            .any(|m| m.model == "compactor/claude-compact:medium"),
        "压缩模型用量应独立记账：{:?}",
        usage.models
    );
    let selection_after = std::fs::read_to_string(&selection_path).ok();
    assert_eq!(
        selection_after, selection_before,
        "手动指定压缩模型不得修改模型选择记忆"
    );
    assert!(
        !selection_after
            .as_deref()
            .is_some_and(|raw| raw.contains("compactor/claude-compact")),
        "压缩模型不得出现在 model-selection.toml 中"
    );

    h.close().await;
}
