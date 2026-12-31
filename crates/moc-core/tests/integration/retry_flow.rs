//! `/retry`：剪掉没跑完的尾巴，然后不追加任何用户消息地重发一次提示。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::{Harness, text_stream};
use moc_protocol::methods::*;
use moc_protocol::{FinishReason, Role, RpcErrorCode};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

mod media;
#[cfg(unix)]
mod recovery;
async fn terminal_record(h: &Harness, id: &str) -> Value {
    crate::support::transcript_entries(h, id)
        .await
        .into_iter()
        .rev()
        .find_map(|entry| {
            let moc_core::session::entries::Entry::Message {
                finish_reason: Some(_),
                ..
            } = &entry
            else {
                return None;
            };
            Some(serde_json::to_value(entry).unwrap())
        })
        .expect("应有提示终态")
}

/// 上游 HTTP 200 但空内容拒绝：显式重试应剪掉拒绝消息并真正请求上游。
#[tokio::test]
async fn retry_recovers_from_empty_anthropic_refusal() {
    let upstream = MockServer::builder().start().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |_: &Request| {
            let body = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"refused\",\"model\":\"gpt-test\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"},\"usage\":{\"output_tokens\":1}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                ).to_owned()
            } else {
                crate::support::anthropic_text_stream("重试完成")
            };
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "anthropic_messages",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let refused = h.prompt(&id, "开始").await;
    assert_eq!(refused.finish_reason, FinishReason::Refusal);
    assert!(refused.message.content.is_empty());
    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect("空拒绝后的重试必须发出请求");
    assert_eq!(result.message.text(), "重试完成");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let entries = h.load(&id).await.entries;
    let assistants: Vec<_> = entries
        .iter()
        .filter(|entry| entry.message.role == Role::Assistant)
        .collect();
    assert_eq!(assistants.len(), 1);
    assert_eq!(assistants[0].message.text(), "重试完成");
    assert!(h.updates.lock().iter().any(|update| matches!(
        update,
        SessionUpdate::PromptRewound {
            replayed_tools: false
        }
    )));
    h.close().await;
}
/// 一个「先吐一半、再挂住」的上游：客户端取消后接受下一条连接并正常应答。
///
/// 挂住是为了让取消发生在半截响应上——只有这样 core 才会把这一轮落库成待剪的
/// 失败回合。返回的计数是收到的请求数。
async fn partial_then_complete(
    partial: String,
    answer: &'static str,
) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    tokio::spawn(async move {
        // 第一连接：写半截后挂住，等客户端取消断开。
        let (mut first, _) = listener.accept().await.unwrap();
        counter.fetch_add(1, Ordering::SeqCst);
        read_headers(&mut first).await;
        first
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        first
            .write_all(format!("{:x}\r\n{partial}\r\n", partial.len()).as_bytes())
            .await
            .unwrap();

        // 第二连接：正常答完。第一条连接保持打开——客户端取消时才不会先撞上读错误。
        let (mut second, _) = listener.accept().await.unwrap();
        counter.fetch_add(1, Ordering::SeqCst);
        read_headers(&mut second).await;
        second
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        let body = text_stream(answer);
        second
            .write_all(format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).as_bytes())
            .await
            .unwrap();
        // 留住两条连接，避免客户端在提示结束前看到 EOF：任务挂起不唤醒，
        // 连接随测试 runtime 结束一并回收。
        std::future::pending::<()>().await;
        drop(first);
    });
    (url, requests)
}

async fn read_headers(socket: &mut tokio::net::TcpStream) {
    let mut buffer = vec![0; 65536];
    let mut used = 0;
    while !buffer[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let read = socket.read(&mut buffer[used..]).await.unwrap();
        assert!(read > 0, "对端在报文头完成前关闭了连接");
        used += read;
    }
}

/// 取消发生在半截响应上：这一轮落库成待剪的失败回合，重试要把它整条撤掉。
#[tokio::test]
async fn retry_drops_the_interrupted_turn_before_asking_again() {
    let partial = format!(
        "data: {}\n\n",
        serde_json::json!({
            "id": "partial",
            "model": "gpt-test",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "半截正文"}, "finish_reason": null}]
        })
    );
    let (url, requests) = partial_then_complete(partial, "续跑完成").await;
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
            if matches!(
                events.recv().await.unwrap(),
                SessionUpdate::AssistantDelta { .. }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "半截正文到达前端才发送取消（请求数 {}）",
            requests.load(Ordering::SeqCst)
        )
    });
    h.client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: id.clone(),
            operation_id: None,
        })
        .await
        .unwrap();
    let cancelled = prompt.await.unwrap().expect("取消收尾为正常返回");
    assert_eq!(cancelled.finish_reason, FinishReason::Cancelled);
    let cancelled = terminal_record(&h, &id).await;
    assert_eq!(cancelled["finish_reason"], "Cancelled");
    assert!(cancelled.get("failure").is_none());

    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect("重试成功");
    assert_eq!(result.message.text(), "续跑完成");

    // 半截那一轮已经被剪掉：transcript 只剩原始用户消息、运行时提醒与重试的回复。
    let entries = h.load(&id).await.entries;
    let texts: Vec<String> = entries
        .iter()
        .filter(|entry| entry.reminder.is_none())
        .map(|entry| entry.message.text())
        .collect();
    assert_eq!(texts, vec!["开始".to_owned(), "续跑完成".to_owned()]);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    // 前端据此撤掉那段已经不在会话里的预览。
    assert!(
        h.updates.lock().iter().any(|update| matches!(
            update,
            SessionUpdate::PromptRewound {
                replayed_tools: false
            }
        )),
        "剪掉失败回合后必须通知前端回退"
    );

    h.close().await;
}

/// 整批工具都没跑：删掉占位结果、保留 assistant 的工具调用，直接重放这批调用。
#[tokio::test]
async fn retry_replays_tools_that_never_ran_without_asking_the_model() {
    let partial = format!(
        "data: {}\n\n",
        serde_json::json!({
            "id": "partial",
            "model": "gpt-test",
            "choices": [{
                "index": 0,
                "delta": {
                    "role": "assistant",
                    "content": "先看看文件",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_replay",
                        "type": "function",
                        "function": {"name": "read", "arguments": "{\"path\":\"pending.txt\"}"}
                    }]
                },
                "finish_reason": null
            }]
        })
    );
    let (url, requests) = partial_then_complete(partial, "工具跑完继续").await;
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
            if matches!(
                events.recv().await.unwrap(),
                SessionUpdate::AssistantDelta { .. }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "工具调用到达前端才发送取消（请求数 {}）",
            requests.load(Ordering::SeqCst)
        )
    });
    h.client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: id.clone(),
            operation_id: None,
        })
        .await
        .unwrap();
    prompt.await.unwrap().unwrap();

    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect("重试成功");
    assert_eq!(result.message.text(), "工具跑完继续");

    // 只有两次模型请求：取消前那次，以及工具重放之后的收尾。重放本身不花模型调用。
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    // assistant 消息仍在会话里，前端只能撤工具占位、不能撤它的正文。
    assert!(
        h.updates.lock().iter().any(|update| matches!(
            update,
            SessionUpdate::PromptRewound {
                replayed_tools: true
            }
        )),
        "重放工具时要说明回复仍然有效"
    );

    h.close().await;
}

#[tokio::test]
async fn retry_resends_context_without_appending_user_message() {
    let upstream = MockServer::builder().start().await;
    // 第一次请求直接 500：什么都没落库，尾部只有那条用户消息，retry 必须能接着跑。
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_req: &Request| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(500).set_body_string("upstream boom")
            } else {
                ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream")
            }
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
    h.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "第一问".into(),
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
        .expect_err("上游 500 的提示应失败");

    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect("重试成功");
    assert_eq!(result.session_id, id);
    assert_eq!(result.message.text(), "收到");

    // 重试不发新请求以外的任何写入：transcript 只有「一问一答」。
    // 运行时提醒也是 user 角色，但它属于模型内部状态，不算用户消息。
    let entries = h.load(&id).await.entries;
    let user_texts: Vec<String> = entries
        .iter()
        .filter(|entry| entry.message.role == Role::User && entry.reminder.is_none())
        .map(|entry| entry.message.text())
        .collect();
    assert_eq!(
        user_texts,
        vec!["第一问".to_owned()],
        "重试不得追加用户消息"
    );

    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2, "重试就是一次新的模型请求");
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let conversation: Vec<&Value> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| {
            // 沙盒契约等运行时提醒是每轮固定追加的尾巴，不属于对话内容。
            message["role"] != "system"
                && !message["content"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("<system-reminder>"))
        })
        .collect();
    // 失败的第一次什么都没落库：重发时的对话段只有那条用户消息。
    assert_eq!(conversation.len(), 1, "上下文原样重发：只有用户消息");
    assert_eq!(conversation[0]["role"], "user");
    assert_eq!(conversation[0]["content"], "第一问");
    h.close().await;
}

#[tokio::test]
async fn retry_keeps_completed_history_but_not_superseded_unanswered_prompts() {
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            move |_req: &Request| match calls.fetch_add(1, Ordering::SeqCst) {
                1 | 2 => ResponseTemplate::new(401),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(text_stream("收到"), "text/event-stream"),
            },
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "已答复的请求").await;
    for text in ["被替代的请求", "重试的目标"] {
        h.client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![InputPart::Text { text: text.into() }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .expect_err("请求因未授权失败");
    }
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    for request in &requests[2..] {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let text = body["messages"].to_string();
        assert!(text.contains("已答复的请求"));
        assert!(!text.contains("被替代的请求"));
        assert_eq!(text.matches("重试的目标").count(), 1);
    }
    assert!(
        h.load(&id)
            .await
            .entries
            .iter()
            .any(|e| e.message.text() == "被替代的请求")
    );
    h.close().await;
}

/// 消息1在尚未产出任何模型内容时被取消（无论是等待响应头阶段还是已建立空 SSE 流），
/// 紧接着发送消息2时，模型请求必须按顺序同时看见消息1与消息2，且不得夹入空 assistant 消息。
#[tokio::test]
async fn cancelled_prompt_without_output_stays_in_context_for_followup_prompt() {
    for open_empty_stream in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (first_received_tx, first_received) = tokio::sync::oneshot::channel();
        let (second_body_tx, second_body) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let _ = crate::support::steering::request(&mut first).await;
            if open_empty_stream {
                first
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                    )
                    .await
                    .unwrap();
                let chunk = "data: {\"id\":\"partial_call\",\"model\":\"gpt-test\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"git\"}}]},\"finish_reason\":null}]}\n\n";
                first
                    .write_all(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes())
                    .await
                    .unwrap();
                first.flush().await.unwrap();
            }
            let _ = first_received_tx.send(());

            let (mut second, _) = listener.accept().await.unwrap();
            let body = crate::support::steering::request(&mut second).await;
            let _ = second_body_tx.send(body);
            let stream = text_stream("收到两条消息");
            second
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stream}",
                        stream.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let _ = first;
        });

        let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
        let id = h.session(SessionEngine::Standard).await;
        let mut events = h.events.subscribe();
        let client = h.client.clone();
        let sid = id.clone();
        let first_prompt = tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id: sid,
                    input: vec![InputPart::Text {
                        text: "提交，构建出tar.gz的docker镜像".into(),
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

        first_received.await.unwrap();
        if open_empty_stream {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap(),
                        SessionUpdate::GenerationStarted { .. }
                    ) {
                        break;
                    }
                }
            })
            .await
            .expect("空流分支应先进入 GenerationStarted");
        }
        h.client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None,
            })
            .await
            .unwrap();
        let cancelled = first_prompt.await.unwrap().expect("取消应正常收尾");
        assert_eq!(cancelled.finish_reason, FinishReason::Cancelled);

        let followup = h.prompt(&id, "还有push").await;
        assert_eq!(followup.message.text(), "收到两条消息");

        let body = second_body.await.unwrap();
        let conversation: Vec<(String, Value)> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| {
                message["role"] != "system"
                    && message["role"] != "developer"
                    && !message["content"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("<system-reminder>"))
            })
            .map(|message| {
                (
                    message["role"].as_str().unwrap().to_owned(),
                    message["content"].clone(),
                )
            })
            .collect();
        assert_eq!(
            conversation,
            vec![
                (
                    "user".to_owned(),
                    Value::String("提交，构建出tar.gz的docker镜像".into())
                ),
                ("user".to_owned(), Value::String("还有push".into())),
            ],
            "open_empty_stream={open_empty_stream} 时两条用户消息都必须送达模型且不夹空 assistant"
        );
        server.await.unwrap();
        h.close().await;
    }
}

/// 正常结束的回合没有可重试的内容：`session/retry` 必须在任何模型请求
/// 之前就拒绝（InvalidParams）。
#[tokio::test]
async fn retry_after_a_completed_turn_is_rejected_before_any_request() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream"),
        )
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
    h.prompt(&id, "第一问").await;

    let error = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect_err("正常结束后不可重试");
    assert_eq!(error.code(), Some(RpcErrorCode::InvalidParams.code()));
    h.close().await;
}

#[tokio::test]
async fn retry_without_context_is_rejected_before_any_request() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("收到"), "text/event-stream"),
        )
        .expect(0)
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
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect_err("空会话不可重试");
    assert_eq!(error.code(), Some(RpcErrorCode::InvalidParams.code()));
    h.close().await;
}

/// 上游 HTTP 200 但 0 输出且 finish_reason=stop：按重试预算自动重试，耗尽后明确报错且不写空历史，后续 `/retry` 可恢复。
#[tokio::test]
async fn empty_stop_response_retries_and_errors_without_persisting_empty_assistant() {
    let upstream = MockServer::builder().start().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let body = if n < 2 {
                concat!(
                    "data: {\"id\":\"empty\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":0,\"total_tokens\":100}}\n\n",
                    "data: [DONE]\n\n",
                )
                .to_owned()
            } else {
                text_stream("恢复正常")
            };
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let extra = format!(
        "[providers.empty_retried]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\nretry={{max_attempts=2,initial_backoff_secs=0.001,jitter=false}}\n[providers.empty_retried.models.model]\ncontext_window=100000\n[compaction]\nenabled=false\n",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "empty_retried/model:off",
        "empty_retried/model:off",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "请回复".into(),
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
        .expect_err("持续空响应在重试耗尽后必须明确报错");
    assert!(
        error.to_string().contains("空响应") || error.to_string().contains("empty response"),
        "{error}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let updates = h.updates.lock().clone();
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::GenerationRetry { .. })),
        "空响应应先触发自动重试通知：{updates:?}"
    );
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::Error { .. })),
        "重试耗尽后必须发出 Error 更新：{updates:?}"
    );
    let h = h.restart().await;
    let terminal = terminal_record(&h, &id).await;
    assert_eq!(
        terminal["failure"],
        serde_json::json!({
            "category":"stream", "phase":"stream", "retryable":true, "attempts":2
        })
    );
    assert_eq!(terminal["message"]["content"], serde_json::json!([]));
    let entries = h.load(&id).await.entries;
    let terminal = entries
        .iter()
        .find(|e| e.finish_reason == Some(FinishReason::Other("error".into())))
        .unwrap();
    assert!(terminal.context_message().is_none());
    assert!(
        !entries.iter().any(|e| e.message.role == Role::Assistant),
        "空响应不得写入空 assistant 历史：{entries:?}"
    );

    // 上游恢复后手动 `/retry` 直接成功。
    let recovered = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .expect("手动重试应成功");
    assert_eq!(recovered.message.text(), "恢复正常");
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    h.close().await;
}

/// 损坏的图片在落库前即被拒绝，不会发出上游请求也不会污染会话历史。
#[tokio::test]
async fn invalid_image_is_rejected_before_persisting_user_message() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("不应到达"), "text/event-stream"),
        )
        .expect(0)
        .mount(&upstream)
        .await;
    let extra = format!(
        "[providers.vision]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n[providers.vision.models.model]\ncontext_window=100000\ninput=['text','image']\n[compaction]\nenabled=false\n",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "vision/model:off",
        "vision/model:off",
        &extra,
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Image {
                number: None,
                source: moc_llm::ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "bm90LWEtcG5n".into(),
                },
                detail: None,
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
        .expect_err("损坏图片必须在落库前报错");
    assert!(
        error.to_string().contains("图片") || error.to_string().contains("Image"),
        "{error}"
    );
    assert!(
        h.load(&id).await.entries.is_empty(),
        "被拒绝的图片消息不得落盘污染会话历史"
    );
    h.close().await;
}

/// 纯文本模型拒绝整条含图片的输入，错误可见且不会落库或请求上游。
#[tokio::test]
async fn unsupported_image_is_rejected_before_persisting_user_message() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("文本可继续"), "text/event-stream"),
        )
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
    std::fs::write(h.root.path().join("work/shot.png"), b"png-bytes").unwrap();
    for part in [
        InputPart::Image {
            number: None,
            source: moc_llm::ImageSource::Url("https://example.invalid/image.png".into()),
            detail: None,
        },
        InputPart::Image {
            number: None,
            source: moc_llm::ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "cG5nLWJ5dGVz".into(),
            },
            detail: None,
        },
        InputPart::Text {
            text: "@shot.png".into(),
        },
        InputPart::File {
            path: "shot.png".into(),
            name: "截图.png".into(),
        },
    ] {
        let error = h
            .client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![
                    InputPart::Text {
                        text: "查看这张图片".into(),
                    },
                    part,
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
            .expect_err("不支持图片时必须拒绝整条输入");
        let moc_protocol::RpcCallError::Rpc(error) = error else {
            panic!("应收到明确的 RPC 错误");
        };
        assert_eq!(error.code, RpcErrorCode::InvalidParams.code());
        assert!(
            error.message.contains("当前模型不支持图片输入"),
            "{error:?}"
        );
        assert!(h.load(&id).await.entries.is_empty(), "被拒绝的消息不得落库");
        assert!(
            upstream.received_requests().await.unwrap().is_empty(),
            "不得请求上游"
        );
    }
    assert_eq!(
        h.prompt(&id, "仅发送文字").await.message.text(),
        "文本可继续"
    );
    h.close().await;
}

/// 线上事故回归：上游返回带超长 Retry-After（如 4.4 天）的 429 时，不得无限挂起当前请求，
/// 更不得把同供应商的新会话或显式 `/retry` 锁死在进程级冷却门禁里。
#[tokio::test]
async fn long_retry_after_429_fails_fast_and_never_poisons_provider() {
    use serde_json::json;
    use std::time::Duration;

    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            move |_: &Request| match counter.fetch_add(1, Ordering::SeqCst) {
                0 => ResponseTemplate::new(429)
                    .insert_header("retry-after", "383794")
                    .set_body_json(json!({
                        "error": {
                            "type": "usage_limit_reached",
                            "message": "The usage limit has been reached"
                        }
                    })),
                1 => ResponseTemplate::new(200)
                    .set_body_raw(text_stream("新会话立即成功"), "text/event-stream"),
                2 => ResponseTemplate::new(429)
                    .insert_header("retry-after", "383794")
                    .set_body_json(json!({
                        "error": {
                            "type": "rate_limit_exceeded",
                            "message": "Rate limit exceeded"
                        }
                    })),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(text_stream("手动重试立即恢复"), "text/event-stream"),
            },
        )
        .mount(&upstream)
        .await;

    let extra = format!(
        "[providers.rl]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
         retry={{max_attempts=5,initial_backoff_secs=0.05,max_backoff_secs=300,jitter=false}}\n\
         [providers.rl.models.model]\ncontext_window=100000\n[compaction]\nenabled=false\n",
        upstream.uri()
    );
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "rl/model:off",
        "rl/model:off",
        &extra,
    )
    .await;

    // 1. 配额耗尽（usage_limit_reached + 4.4 天 Retry-After）：必须立即报错，且不影响新会话立刻发往上游。
    let s1 = h.session(SessionEngine::Standard).await;
    let err1 = tokio::time::timeout(
        Duration::from_secs(5),
        h.client.call::<SessionPrompt>(PromptParams {
            session_id: s1.clone(),
            input: vec![InputPart::Text {
                text: "第一次触发周配额".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        }),
    )
    .await
    .expect("usage_limit_reached 必须快速失败，不得等待 4.4 天")
    .expect_err("应返回错误");
    assert!(err1.to_string().contains("usage limit"), "{err1}");
    let terminal = terminal_record(&h, &s1).await;
    assert_eq!(
        terminal["failure"],
        json!({
            "category":"api", "phase":"request", "retryable":false, "attempts":1, "http_status":429
        })
    );
    assert!(!terminal.to_string().contains("usage limit"));
    // 同进程 session/load 应投影出运行期错误文本与结构化诊断，且不影响磁盘脱敏。
    let loaded_s1 = h.load(&s1).await;
    let terminal_s1 = loaded_s1
        .entries
        .iter()
        .rev()
        .find(|entry| {
            entry.message.role == Role::Custom
                && entry.finish_reason == Some(FinishReason::Other("error".into()))
        })
        .expect("session/load 应返回错误终态条目");
    assert_eq!(
        terminal_s1.failure,
        Some(PromptFailure {
            category: FailureCategory::Api,
            phase: FailurePhase::Request,
            retryable: Some(false),
            attempts: Some(1),
            http_status: Some(429),
        })
    );
    assert!(
        terminal_s1
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("usage limit")),
        "运行期 session/load 应带回完整错误详情：{:?}",
        terminal_s1.error
    );

    let s2 = h.session(SessionEngine::Standard).await;
    let ok2 = tokio::time::timeout(Duration::from_secs(5), h.prompt(&s2, "新会话验证"))
        .await
        .expect("配额错误不得给供应商门禁上锁，新会话必须立即发出");
    assert_eq!(ok2.message.text(), "新会话立即成功");

    // 2. 普通 429 + 4.4 天 Retry-After：必须快速失败，且显式 /retry 立即清除冷却并成功送达上游。
    let s3 = h.session(SessionEngine::Standard).await;
    let _err3 = tokio::time::timeout(
        Duration::from_secs(5),
        h.client.call::<SessionPrompt>(PromptParams {
            session_id: s3.clone(),
            input: vec![InputPart::Text {
                text: "触发超长普通429".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        }),
    )
    .await
    .expect("超出退避上限的 429 必须快速失败")
    .expect_err("应返回错误");

    let retried = tokio::time::timeout(
        Duration::from_secs(5),
        h.client.call::<SessionRetry>(SessionRetryParams {
            session_id: s3.clone(),
        }),
    )
    .await
    .expect("显式 /retry 必须清除共享冷却并立刻发出请求")
    .unwrap();
    assert_eq!(retried.message.text(), "手动重试立即恢复");
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    // 冷重启后重读 s1：脱敏结构化 failure 保留，原始报错不写入磁盘故 error 为 None。
    let h = h.restart().await;
    let reloaded_s1 = h.load(&s1).await;
    let cold_terminal = reloaded_s1
        .entries
        .iter()
        .rev()
        .find(|entry| {
            entry.message.role == Role::Custom
                && entry.finish_reason == Some(FinishReason::Other("error".into()))
        })
        .expect("冷重启后仍应保留错误终态条目");
    assert_eq!(cold_terminal.failure, terminal_s1.failure);
    assert_eq!(cold_terminal.error, None);
    h.close().await;
}
