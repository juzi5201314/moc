//! 本地 HTTP 升级与真实 WebSocket 帧，不访问订阅服务。
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use moc_llm::{
    Auth, ChatRequest, Client, FinishReason, LlmConfig, Message, Protocol, ResponsesSession,
    ResponsesTurn,
};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::{
    Message as Frame,
    handshake::server::{Request, Response},
};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async, accept_hdr_async_with_config};
use tungstenite::extensions::compression::deflate::DeflateConfig;
use tungstenite::protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode};

type Socket = WebSocketStream<TcpStream>;

async fn setup() -> (TcpListener, LlmConfig, ChatRequest) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = LlmConfig {
        protocol: Protocol::OpenAiResponses,
        websocket: true,
        base_url: format!(
            "http://{}/backend-api/codex#",
            listener.local_addr().unwrap()
        ),
        auth: Auth::Bearer("test-key".into()),
        headers: [("ChatGPT-Account-Id".into(), "test-account".into())].into(),
        model: "gpt-test".into(),
        ..Default::default()
    };
    let mut req = ChatRequest {
        messages: vec![Message::system("系统指令"), Message::user_text("报时")],
        max_output_tokens: Some(4096),
        ..Default::default()
    };
    req.options.connect_deadline_secs = 3;
    (listener, cfg, req)
}

async fn accept(listener: &TcpListener) -> Socket {
    let (socket, _) = listener.accept().await.unwrap();
    accept_hdr_async(socket, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/backend-api/codex/responses");
        let headers = request.headers();
        assert_eq!(headers["openai-beta"], "responses_websockets=2026-02-06");
        assert_eq!(headers["authorization"], "Bearer test-key");
        assert_eq!(headers["chatgpt-account-id"], "test-account");
        assert_eq!(headers["session-id"], "session");
        Ok(response)
    })
    .await
    .unwrap()
}

async fn receive(socket: &mut Socket) -> Value {
    let frame = socket.next().await.unwrap().unwrap();
    let body: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(body["type"], "response.create");
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert_eq!(body["instructions"], "系统指令");
    assert!(body.get("max_output_tokens").is_none());
    body
}

async fn send(socket: &mut Socket, event: Value) {
    socket
        .send(Frame::Text(event.to_string().into()))
        .await
        .unwrap();
}

async fn stream(
    client: &Client,
    cfg: &LlmConfig,
    req: &ChatRequest,
    turn: &ResponsesTurn,
) -> Result<moc_llm::ChatStream, moc_llm::LlmError> {
    let prepared = client.prepare_stream(cfg, req).await.unwrap();
    client.stream_once_in_turn(cfg, req, &prepared, turn).await
}

#[tokio::test]
async fn websocket_continues_tools_then_rechecks_context_and_resets_turn_metadata() {
    let (listener, mut cfg, mut req) = setup().await;
    let (pong, parked) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        let first = receive(&mut socket).await;
        assert_eq!(first["input"].as_array().unwrap().len(), 1);
        assert_eq!(first["client_metadata"]["turn_id"], "one");
        assert!(first.get("previous_response_id").is_none());
        send(
            &mut socket,
            json!({"type":"response.metadata","headers":{"X-Codex-Turn-State":"sticky"}}),
        )
        .await;
        send(&mut socket, json!({"type":"response.completed","response":{
            "id":"resp_1", "status":"completed", "output":[
                {"type":"reasoning","id":"rs_1","encrypted_content":"opaque","summary":[]},
                {"type":"function_call","id":"fc_1","call_id":"call_1","name":"time","arguments":"{}","status":"completed"}
            ]
        }})).await;
        socket.send(Frame::Ping(vec![1].into())).await.unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Frame::Pong(vec![1].into())
        );
        pong.send(()).unwrap();
        let second = receive(&mut socket).await;
        assert_eq!(second["previous_response_id"], "resp_1");
        assert_eq!(second["client_metadata"]["x-codex-turn-state"], "sticky");
        assert_eq!(second["input"].as_array().unwrap().len(), 1);
        assert_eq!(second["input"][0]["call_id"], "call_1");
        send(
            &mut socket,
            json!({"type":"response.output_text.delta","output_index":0,"delta":"中午"}),
        )
        .await;
        send(&mut socket, json!({"type":"response.completed","response":{
            "id":"resp_2","status":"completed","usage":{"input_tokens":56,"output_tokens":3},
            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"中午"}]}]
        }})).await;
        let third = receive(&mut socket).await;
        assert_eq!(third["client_metadata"]["turn_id"], "two");
        assert!(third["client_metadata"].get("x-codex-turn-state").is_none());
        assert!(third.get("previous_response_id").is_none());
        assert_eq!(third["input"].as_array().unwrap().len(), 6);
        send(&mut socket, json!({"type":"error","status_code":429,"headers":{"retry-after":2,"x-request-id":"req_3"},"error":{"message":"busy"}})).await;
    });
    let client = Client::new();
    let session = ResponsesSession::default();
    let turn = session.turn("session", "one");
    let first = stream(&client, &cfg, &req, &turn)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), parked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.finish_reason, FinishReason::ToolCalls);
    req.messages.extend([
        first.message,
        Message::tool_result("call_1", "12:00", false),
    ]);
    let second = stream(&client, &cfg, &req, &turn)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(second.message.text(), "中午");
    assert_eq!(second.usage.input_tokens, 56);
    req.messages
        .extend([second.message, Message::user_text("继续")]);
    cfg.extra_body.insert("service_tier".into(), json!("fast"));
    let error = stream(&client, &cfg, &req, &session.turn("session", "two"))
        .await
        .unwrap_err();
    server.await.unwrap();
    assert!(error.is_rate_limit());
    assert_eq!(error.retry_after(), Some(Duration::from_secs(2)));
    assert_eq!(
        error.api_error().unwrap().request_id.as_deref(),
        Some("req_3")
    );
}

#[tokio::test]
async fn websocket_lost_previous_response_and_interruption_never_reuse_stale_state() {
    let (listener, cfg, mut req) = setup().await;
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        receive(&mut socket).await;
        // 不可解析的帧和未识别的无状态码通知都不是本次响应的终态。
        socket.send(Frame::text("{")).await.unwrap();
        send(
            &mut socket,
            json!({"type":"error","error":{"code":"unrecognized_notice"}}),
        )
        .await;
        send(
            &mut socket,
            json!({"type":"response.output_text.delta","delta":"一"}),
        )
        .await;
        send(
            &mut socket,
            json!({"type":"response.completed","response":{"id":"r1","status":"completed"}}),
        )
        .await;
        let delta = receive(&mut socket).await;
        assert_eq!(delta["previous_response_id"], "r1");
        send(
            &mut socket,
            json!({"type":"error","status":400,"headers":{"Retry-After":"30"},
                "error":{"code":"previous_response_not_found","headers":{"retry-after":"2"}}}),
        )
        .await;
        for _ in 0..2 {
            let mut fresh = accept(&listener).await;
            let full = receive(&mut fresh).await;
            assert!(full.get("previous_response_id").is_none());
            assert_eq!(full["input"].as_array().unwrap().len(), 3);
            send(
                &mut fresh,
                json!({"type":"response.output_text.delta","delta":"片段"}),
            )
            .await;
        }
    });
    let client = Client::new();
    let turn = ResponsesSession::default().turn("session", "one");
    let first = stream(&client, &cfg, &req, &turn)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    req.messages
        .extend([first.message, Message::user_text("继续")]);
    let lost = stream(&client, &cfg, &req, &turn).await.unwrap_err();
    assert!(lost.is_retryable());
    assert_eq!(lost.retry_after(), Some(Duration::from_secs(2)));
    let mut budget = moc_llm::retry::RetryBudget::default();
    budget.configure_stream(&cfg, &turn);
    budget.begin_attempt();
    let wait = budget.next_retry(&cfg.retry, lost).unwrap();
    let expected = if cfg!(debug_assertions) {
        moc_llm::retry::RetryNotice::Reconnect { retry: 1, max: 5 }
    } else {
        moc_llm::retry::RetryNotice::Silent
    };
    assert_eq!(wait.notice, expected);
    assert!(wait.delay > Duration::ZERO && wait.delay <= Duration::from_secs(2));
    let interrupted = stream(&client, &cfg, &req, &turn)
        .await
        .unwrap()
        .interrupt();
    assert_eq!(interrupted.message.text(), "片段");
    let broken = stream(&client, &cfg, &req, &turn).await.unwrap();
    assert!(broken.finish().await.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn websocket_missing_previous_retries_full_tool_history_then_resumes_deltas() {
    let (listener, mut cfg, mut req) = setup().await;
    cfg.stream_max_retries = Some(1);
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        let first = receive(&mut socket).await;
        send(
            &mut socket,
            json!({"type":"response.completed","response":{
                "id":"r1","status":"completed","output":[
                    {"type":"function_call","name":"time","call_id":"c1","arguments":"{}"}
                ]
            }}),
        )
        .await;
        let delta = receive(&mut socket).await;
        assert_eq!(delta["previous_response_id"], "r1");
        assert_eq!(delta["input"].as_array().unwrap().len(), 1);
        let missing = json!({"type":"error","status":409,"error":{
            "message":"Previous response is not available on this web socket; resend the full conversation input without previous_response_id",
            "type":"invalid_request_error","code":"previous_response_not_found","param":"previous_response_id"
        }});
        send(&mut socket, missing).await;

        let mut fresh = accept(&listener).await;
        let full = receive(&mut fresh).await;
        assert!(full.get("previous_response_id").is_none());
        assert_eq!(full["input"].as_array().unwrap().len(), 3);
        assert_eq!(full["input"][0], first["input"][0]);
        assert_eq!(full["input"][1]["call_id"], "c1");
        assert_eq!(full["input"][2], delta["input"][0]);
        send(
            &mut fresh,
            json!({"type":"response.completed","response":{
                "id":"r2","status":"completed","output":[
                    {"type":"message","role":"assistant","content":[{"type":"output_text","text":"中午"}]}
                ]
            }}),
        )
        .await;
        let next = receive(&mut fresh).await;
        assert_eq!(next["previous_response_id"], "r2");
        assert_eq!(next["input"].as_array().unwrap().len(), 1);
        send(
            &mut fresh,
            json!({"type":"response.completed","response":{"id":"r3","status":"completed"}}),
        )
        .await;
    });
    let client = Client::new();
    let session = ResponsesSession::default();
    let turn = session.turn("session", "one");
    let first = stream(&client, &cfg, &req, &turn)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    req.messages
        .extend([first.message, Message::tool_result("c1", "12:00", false)]);
    let mut budget = moc_llm::retry::RetryBudget::default();
    budget.configure_stream(&cfg, &turn);
    let recovered = client
        .stream_with_budget(&cfg, &req, &mut budget)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(budget.attempts(), 2);
    assert_eq!(recovered.message.text(), "中午");
    req.messages
        .extend([recovered.message, Message::user_text("继续")]);
    stream(&client, &cfg, &req, &session.turn("session", "two"))
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn websocket_prewarm_negotiates_deflate_and_only_sends_history_once() {
    for history in [0, 2] {
        let (listener, cfg, mut req) = setup().await;
        if history != 0 {
            req.messages.splice(
                1..1,
                [
                    Message::user_text("之前"),
                    Message::assistant_text("已完成"),
                ],
            );
        }
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut config = WebSocketConfig::default();
            config.extensions.permessage_deflate = Some(DeflateConfig::default());
            let mut socket = accept_hdr_async_with_config(
                tcp,
                |req: &Request, res: Response| {
                    for headers in [req.headers(), res.headers()] {
                        assert!(
                            headers["sec-websocket-extensions"]
                                .to_str()
                                .unwrap()
                                .starts_with("permessage-deflate")
                        );
                    }
                    Ok(res)
                },
                Some(config),
            )
            .await
            .unwrap();
            if history != 0 {
                let prewarm = receive(&mut socket).await;
                assert_eq!(prewarm["generate"], false);
                assert_eq!(prewarm["input"].as_array().unwrap().len(), history);
                send(&mut socket, json!({"type":"response.completed","response":{"id":"warm","output":[],"status":"completed"}})).await;
            }
            let real = receive(&mut socket).await;
            assert!(real.get("generate").is_none());
            if history == 0 {
                assert!(real.get("previous_response_id").is_none());
            } else {
                assert_eq!(real["previous_response_id"], "warm");
            }
            assert_eq!(real["input"].as_array().unwrap().len(), 1);
            assert_eq!(real["input"][0]["content"][0]["text"], "报时");
            send(
                &mut socket,
                json!({"type":"response.completed","response":{"id":"real","status":"completed"}}),
            )
            .await;
        });
        let client = Client::new();
        let turn = ResponsesSession::default().turn("session", "one");
        let prepared = client.prepare_stream(&cfg, &req).await.unwrap();
        client.prewarm_websocket(&cfg, &req, &prepared, &turn).await;
        client.prewarm_websocket(&cfg, &req, &prepared, &turn).await;
        client
            .stream_once_in_turn(&cfg, &req, &prepared, &turn)
            .await
            .unwrap()
            .finish()
            .await
            .unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn websocket_size_rejection_requires_an_advertised_limit_or_early_close() {
    let (listener, cfg, req) = setup().await;
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut limited = accept_hdr_async(tcp, |_: &Request, mut res: Response| {
            res.headers_mut()
                .insert("x-codex-websocket-max-message-bytes", "1".parse().unwrap());
            Ok(res)
        })
        .await
        .unwrap();
        assert!(!matches!(limited.next().await, Some(Ok(Frame::Text(_)))));
        for late in [false, true] {
            let mut socket = accept(&listener).await;
            receive(&mut socket).await;
            if late {
                send(&mut socket, json!({"type":"response.metadata"})).await;
            }
            socket
                .close(Some(CloseFrame {
                    code: CloseCode::Size,
                    reason: "too large".into(),
                }))
                .await
                .unwrap();
        }
    });
    let client = Client::new();
    for immediate in [true, true, false] {
        let turn = ResponsesSession::default().turn("session", "one");
        let mut budget = moc_llm::retry::RetryBudget::default();
        budget.configure_stream(&cfg, &turn);
        budget.begin_attempt();
        let error = stream(&client, &cfg, &req, &turn).await.unwrap_err();
        assert_eq!(
            matches!(error, moc_llm::LlmError::WebsocketMessageTooLarge),
            immediate
        );
        let wait = budget.next_retry(&cfg.retry, error).unwrap();
        assert_eq!(
            wait.notice == moc_llm::retry::RetryNotice::Fallback,
            immediate
        );
    }
    server.await.unwrap();
}
