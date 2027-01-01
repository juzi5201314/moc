//! 共享执行生命周期集成验收：
//! - 全部前端断线后 Core 操作持续跑完并在 `Core::shutdown` 前写入磁盘；
//! - 断线中途重连经 `session/attach` 恢复 `LiveOperationSnapshot` 与跨连接带 `operation_id` 取消；
//! - 交互跨断线存活、多控制端原子竞态结算与只读观察端被拒；
//! - 慢订阅溢出触发 `session/subscription_lagged` 且不阻塞执行与健康兄弟订阅者；
//! - Core 内置续跑（`plan_approve(auto_execute: true)`）在发起端立即断线后仍继续完成。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::support::{Harness, text_stream, tool_stream, transcript_entries};
use moc_protocol::{
    ClientBuilder, ClientHandle, ClientInfo, RpcErrorCode, ServerConnection, methods::*, transport,
};
use parking_lot::Mutex;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, oneshot};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

struct TestClient {
    handle: ClientHandle,
    conn: ServerConnection,
    updates: Arc<Mutex<Vec<SessionUpdateParams>>>,
    events: tokio::sync::broadcast::Sender<SessionUpdateParams>,
    lagged: Arc<Mutex<Vec<SessionSubscriptionLaggedParams>>>,
    statuses: Arc<Mutex<Vec<SessionStatusSummary>>>,
}

async fn connect_client(
    h: &Harness,
    name: &str,
    ask_requests: bool,
    duplex_buf: usize,
    pause_gate: Option<(Arc<AtomicBool>, Arc<Notify>)>,
) -> TestClient {
    let (server_side, client_side) = transport::duplex(duplex_buf);
    let conn = h.server.spawn(server_side);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let updates_sink = Arc::clone(&updates);
    let (events, _) = tokio::sync::broadcast::channel(2048);
    let events_tx = events.clone();
    let lagged = Arc::new(Mutex::new(Vec::new()));
    let lagged_sink = Arc::clone(&lagged);
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let statuses_sink = Arc::clone(&statuses);

    let (handle, _) = ClientBuilder::new(ClientInfo {
        name: name.into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
        let updates_sink = Arc::clone(&updates_sink);
        let events_tx = events_tx.clone();
        let gate = pause_gate.clone();
        async move {
            if let Some((released, notify)) = gate {
                while !released.load(Ordering::Acquire) {
                    notify.notified().await;
                }
            }
            updates_sink.lock().push(params.clone());
            let _ = events_tx.send(params);
        }
    })
    .on_notification::<SessionSubscriptionLagged, _, _>(move |params, _| {
        lagged_sink.lock().push(params);
        std::future::ready(())
    })
    .on_notification::<SessionStatusUpdated, _, _>(move |params, _| {
        statuses_sink.lock().push(params);
        std::future::ready(())
    })
    .connect(client_side)
    .await
    .expect("连接测试客户端");

    TestClient {
        handle,
        conn,
        updates,
        events,
        lagged,
        statuses,
    }
}

async fn attach_snapshot(
    client: &ClientHandle,
    session_id: &str,
    mode: SessionAttachMode,
) -> (SessionAttachResult, SessionSnapshot) {
    let attached = client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: session_id.to_owned(),
            mode,
            fallback_observe: false,
            include_history: true,
            max_entries: Some(64),
            max_message_bytes: None,
            full_messages: true,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: false,
        })
        .await
        .expect("session/attach");
    let snapshot = match &attached.snapshot {
        SessionAttachSnapshotPayload::Inline { snapshot } => (**snapshot).clone(),
        SessionAttachSnapshotPayload::Chunk { .. } => panic!("小型测试快照应内联返回"),
    };
    (attached, snapshot)
}

async fn write_sse_chunk(socket: &mut tokio::net::TcpStream, payload: &str) {
    let chunk = format!("{:x}\r\n{payload}\r\n", payload.len());
    socket.write_all(chunk.as_bytes()).await.unwrap();
}

async fn spawn_gated_stream(
    first_chunk: &'static str,
    second_chunk: &'static str,
) -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 65536];
        let mut used = 0;
        let header_end = loop {
            let n = socket.read(&mut buf[used..]).await.unwrap();
            if n == 0 {
                return;
            }
            used += n;
            if let Some(pos) = buf[..used].windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        // 读完整个 POST 请求体，避免关闭 socket 时内核因接收缓冲残留数据发送 TCP RST。
        let headers = std::str::from_utf8(&buf[..header_end]).unwrap_or("");
        let content_len: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while used < header_end + content_len {
            if used == buf.len() {
                buf.resize(buf.len() * 2, 0);
            }
            let n = socket.read(&mut buf[used..]).await.unwrap();
            if n == 0 {
                break;
            }
            used += n;
        }
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let frame1 = format!(
            "data: {}\n\n",
            json!({
                "id": "gated-1",
                "model": "gpt-test",
                "choices": [{
                    "index": 0,
                    "delta": {"role": "assistant", "content": first_chunk},
                    "finish_reason": null
                }]
            })
        );
        write_sse_chunk(&mut socket, &frame1).await;
        if release_rx.await.is_err() {
            return;
        }
        let frame2 = format!(
            "data: {}\n\n",
            json!({
                "id": "gated-1",
                "model": "gpt-test",
                "choices": [{
                    "index": 0,
                    "delta": {"content": second_chunk},
                    "finish_reason": "stop"
                }]
            })
        );
        write_sse_chunk(&mut socket, &frame2).await;
        write_sse_chunk(&mut socket, "data: [DONE]\n\n").await;
        let _ = socket.write_all(b"0\r\n\r\n").await;
        let _ = socket.shutdown().await;
    });
    (url, release_tx, handle)
}

#[tokio::test]
async fn disconnect_mid_stream_completes_and_persists_before_shutdown() {
    let (url, release_tx, upstream) = spawn_gated_stream("前半段", "后半段").await;
    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let sid = h.session(SessionEngine::Standard).await;

    // 断开默认 harness 客户端，使用独立客户端 A 触发并在流中完全断线（零在线客户端）。
    let client_a = connect_client(&h, "client-a", true, 64 * 1024, None).await;
    let _ = attach_snapshot(&client_a.handle, &sid, SessionAttachMode::Control).await;
    let mut rx_a = client_a.events.subscribe();

    let prompt_handle = {
        let client = client_a.handle.clone();
        let session_id = sid.clone();
        tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id,
                    input: vec![InputPart::Text {
                        text: "流式续跑".into(),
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
        })
    };

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = rx_a.recv().await.unwrap();
            if matches!(
                msg.update,
                SessionUpdate::AssistantDelta {
                    delta: AssistantDelta::Text { ref delta },
                    ..
                } if delta == "前半段"
            ) {
                break;
            }
        }
    })
    .await
    .expect("客户端 A 收到首段增量");

    // 断开全部客户端（包含默认 harness 客户端与客户端 A）。
    client_a.handle.close().await;
    client_a.conn.wait().await;
    let _ = prompt_handle.await;

    // 零客户端状态下放行上游完成流式输出。
    let _ = release_tx.send(());
    upstream.await.unwrap();

    // 在 Core::shutdown 之前重连客户端 B，等待终态并验证完整正文已写入磁盘。
    let client_b = connect_client(&h, "client-b", true, 64 * 1024, None).await;
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (attached, snap) =
                attach_snapshot(&client_b.handle, &sid, SessionAttachMode::Control).await;
            let _ = client_b
                .handle
                .call::<SessionDetach>(SessionDetachParams {
                    session_id: sid.clone(),
                    subscription_id: attached.subscription_id,
                })
                .await;
            if snap.active_operation.is_none()
                && snap
                    .history
                    .as_ref()
                    .is_some_and(|p| p.entries.iter().any(|e| e.message.text() == "前半段后半段"))
            {
                break snap;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("断线期间 Core 应完整跑完并落盘");

    assert!(snapshot.active_operation.is_none());
    let disk_entries = transcript_entries(&h, &sid).await;
    assert!(
        disk_entries.iter().any(|entry| matches!(
            entry,
            moc_core::session::entries::Entry::Message { message, .. }
                if message.text() == "前半段后半段"
        )),
        "Core::shutdown 前磁盘应已有完整助手回复"
    );

    client_b.handle.close().await;
    client_b.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn reattach_mid_stream_recovers_live_operation_and_cross_connection_cancel_respects_operation_id()
 {
    let (url, _release_tx, _upstream) = spawn_gated_stream("流式草稿", "不会到达").await;
    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let sid = h.session(SessionEngine::Standard).await;

    let client_a = connect_client(&h, "client-a", true, 64 * 1024, None).await;
    let _ = attach_snapshot(&client_a.handle, &sid, SessionAttachMode::Control).await;
    let mut rx_a = client_a.events.subscribe();

    let prompt_handle = {
        let client = client_a.handle.clone();
        let session_id = sid.clone();
        tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id,
                    input: vec![InputPart::Text {
                        text: "恢复投影".into(),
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
        })
    };

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = rx_a.recv().await.unwrap();
            if matches!(
                msg.update,
                SessionUpdate::AssistantDelta {
                    delta: AssistantDelta::Text { ref delta },
                    ..
                } if delta == "流式草稿"
            ) {
                break;
            }
        }
    })
    .await
    .expect("收到首段流式文本");

    // 客户端 B 在流式进行中途 attach，应恢复未落库的 LiveOperationSnapshot。
    let client_b = connect_client(&h, "client-b", true, 64 * 1024, None).await;
    let (_attached, snapshot) =
        attach_snapshot(&client_b.handle, &sid, SessionAttachMode::Control).await;
    let live = snapshot
        .active_operation
        .expect("进行中应包含 LiveOperationSnapshot");
    assert_eq!(live.kind, OperationKind::Prompt);
    assert_eq!(live.pending_text, "流式草稿");

    // 陈旧 operation_id 不得误杀当前操作。
    let stale_cancel = client_b
        .handle
        .call::<SessionCancel>(SessionCancelParams {
            session_id: sid.clone(),
            operation_id: Some("op_stale_other".into()),
        })
        .await
        .expect("stale cancel");
    assert!(!stale_cancel.cancelled, "陈旧 operation_id 必须返回 false");

    // 匹配当前 operation_id 可跨连接精准取消。
    let real_cancel = client_b
        .handle
        .call::<SessionCancel>(SessionCancelParams {
            session_id: sid.clone(),
            operation_id: Some(live.operation_id.clone()),
        })
        .await
        .expect("real cancel");
    assert!(real_cancel.cancelled, "匹配 operation_id 应成功取消");

    let prompt_result = tokio::time::timeout(Duration::from_secs(5), prompt_handle)
        .await
        .expect("取消后 prompt 应迅速返回")
        .unwrap()
        .expect("取消返回终态结果");
    assert_eq!(
        prompt_result.finish_reason,
        moc_protocol::FinishReason::Cancelled
    );

    client_a.handle.close().await;
    client_a.conn.wait().await;
    client_b.handle.close().await;
    client_b.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn interaction_survives_disconnect_atomic_race_and_observe_rejected() {
    let upstream = MockServer::builder().start().await;
    let turns = Arc::new(AtomicUsize::new(0));
    let turns_ref = Arc::clone(&turns);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_req: &wiremock::Request| {
            let turn = turns_ref.fetch_add(1, Ordering::SeqCst);
            if turn == 0 {
                let args = json!({
                    "questions": [{
                        "id": "q1",
                        "header": "确认",
                        "question": "选择方案？",
                        "options": [{"label": "方案A"}, {"label": "方案B"}],
                        "multi": false
                    }]
                });
                ResponseTemplate::new(200).set_body_raw(
                    tool_stream(vec![("call_ask_1", "ask", args)]),
                    "text/event-stream",
                )
            } else {
                ResponseTemplate::new(200)
                    .set_body_raw(text_stream("已采纳方案A"), "text/event-stream")
            }
        })
        .mount(&upstream)
        .await;

    let h = Harness::with_ask_support(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let sid = h.session(SessionEngine::Standard).await;

    // 客户端 A 发起提示并等到 InteractionRequested 到达后断线。
    let client_a = connect_client(&h, "client-a", true, 64 * 1024, None).await;
    let _ = attach_snapshot(&client_a.handle, &sid, SessionAttachMode::Control).await;
    let mut rx_a = client_a.events.subscribe();

    let prompt_handle = {
        let client = client_a.handle.clone();
        let session_id = sid.clone();
        tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id,
                    input: vec![InputPart::Text {
                        text: "先询问用户".into(),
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
        })
    };

    let interaction_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = rx_a.recv().await.unwrap();
            if let SessionUpdate::InteractionRequested { interaction } = msg.update {
                break interaction.interaction_id;
            }
        }
    })
    .await
    .expect("应收到 InteractionRequested");

    // 发起端 A 断线，交互必须在 Core 中保持待决。
    client_a.handle.close().await;
    client_a.conn.wait().await;
    let _ = prompt_handle.await;

    // 连接只读观察端 C 与两个控制端 B/D。
    let client_b = connect_client(&h, "client-b", true, 64 * 1024, None).await;
    let client_c = connect_client(&h, "client-c", true, 64 * 1024, None).await;
    let client_d = connect_client(&h, "client-d", true, 64 * 1024, None).await;

    let (_att_b, snap_b) =
        attach_snapshot(&client_b.handle, &sid, SessionAttachMode::Control).await;
    let _ = attach_snapshot(&client_c.handle, &sid, SessionAttachMode::Observe).await;
    let _ = attach_snapshot(&client_d.handle, &sid, SessionAttachMode::Control).await;
    let mut rx_b = client_b.events.subscribe();

    assert_eq!(snap_b.pending_interactions.len(), 1);
    assert_eq!(
        snap_b.pending_interactions[0].interaction_id,
        interaction_id
    );
    let op_id = snap_b.pending_interactions[0].operation_id.clone();

    let reply_params = SessionInteractionReplyParams {
        session_id: sid.clone(),
        operation_id: Some(op_id),
        interaction_id: interaction_id.clone(),
        resolution: InteractionResolution::Answered {
            answer: InteractionAnswer::Ask {
                result: AskResult {
                    answers: vec![AskAnswer {
                        id: "q1".into(),
                        selected: vec!["方案A".into()],
                        custom: None,
                        attachments: Vec::new(),
                    }],
                },
            },
        },
    };

    // 只读观察端提交交互回复必须被拒（SessionLocked）。
    let observe_err = client_c
        .handle
        .call::<SessionInteractionReply>(reply_params.clone())
        .await
        .expect_err("只读观察端不得结算交互");
    assert_eq!(observe_err.code(), Some(RpcErrorCode::SessionLocked.code()));

    // 两个控制端并发提交：原子 first-writer-wins，恰好一个 settled=true、另一个 already_settled=true。
    let (res_b, res_d) = tokio::join!(
        client_b
            .handle
            .call::<SessionInteractionReply>(reply_params.clone()),
        client_d
            .handle
            .call::<SessionInteractionReply>(reply_params),
    );
    let res_b = res_b.expect("控制端 B 回复成功");
    let res_d = res_d.expect("控制端 D 回复成功");
    assert_ne!(res_b.settled, res_d.settled, "两个并发控制端只能胜出一个");
    assert!(res_b.settled || res_d.settled);
    assert!(res_b.already_settled || res_d.already_settled);

    // 收到 InteractionResolved 与最终助手答复。
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut saw_resolved = false;
        let mut saw_finished = false;
        while !(saw_resolved && saw_finished) {
            let msg = rx_b.recv().await.unwrap();
            match msg.update {
                SessionUpdate::InteractionResolved {
                    interaction_id: id, ..
                } if id == interaction_id => saw_resolved = true,
                SessionUpdate::PromptFinished { message, .. }
                    if message.text() == "已采纳方案A" =>
                {
                    saw_finished = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("应收到 InteractionResolved 与续跑结果");

    client_b.handle.close().await;
    client_b.conn.wait().await;
    client_c.handle.close().await;
    client_c.conn.wait().await;
    client_d.handle.close().await;
    client_d.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn slow_subscriber_lags_without_blocking_execution_or_healthy_sibling() {
    // 分 10 批 × 100 片（共 1000 片）真实流式推送：健康订阅者逐批消化绝不溢出，
    // 被阻滞的慢订阅者必然超过 SUBSCRIBER_MAX_EVENTS(512) + 出站容量(256) 并触发 lagged。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 65536];
        let mut used = 0;
        let header_end = loop {
            let n = socket.read(&mut buf[used..]).await.unwrap();
            if n == 0 {
                return;
            }
            used += n;
            if let Some(pos) = buf[..used].windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = std::str::from_utf8(&buf[..header_end]).unwrap_or("");
        let content_len: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while used < header_end + content_len {
            if used == buf.len() {
                buf.resize(buf.len() * 2, 0);
            }
            let n = socket.read(&mut buf[used..]).await.unwrap();
            if n == 0 {
                break;
            }
            used += n;
        }
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        // 单片达到服务端合批阈值（DELTA_BATCH_MAX_BYTES = 4096）以立即逐条下发，
        // 稳定命中慢订阅者 512 条队列上限且总估算体积仍远低于 8 MiB。
        let pad = "a".repeat(4096);
        for i in 0..600 {
            let piece = format!("{i:03}:{pad}");
            let chunk = format!(
                "data: {}\n\n",
                json!({
                    "id": "many",
                    "model": "gpt-test",
                    "choices": [{
                        "index": 0,
                        "delta": {"role": "assistant", "content": piece},
                        "finish_reason": null
                    }]
                })
            );
            write_sse_chunk(&mut socket, &chunk).await;
            if i % 50 == 49 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let tail = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "id": "many",
                "model": "gpt-test",
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "stop"
                }]
            })
        );
        write_sse_chunk(&mut socket, &tail).await;
        let _ = socket.write_all(b"0\r\n\r\n").await;
        let _ = socket.shutdown().await;
    });

    let h = Harness::new(&url, "openai_chat", "[compaction]\nenabled=false").await;
    let sid = h.session(SessionEngine::Standard).await;

    // 慢订阅者阻塞在首个通知回调里且 duplex 缓冲极小，迫使有界队列超 512 溢出。
    let slow_released = Arc::new(AtomicBool::new(false));
    let slow_notify = Arc::new(Notify::new());
    let slow = connect_client(
        &h,
        "slow",
        true,
        512,
        Some((Arc::clone(&slow_released), Arc::clone(&slow_notify))),
    )
    .await;
    let fast = connect_client(&h, "fast", true, 256 * 1024, None).await;

    let (att_slow, _) = attach_snapshot(&slow.handle, &sid, SessionAttachMode::Observe).await;
    let (att_fast, _) = attach_snapshot(&fast.handle, &sid, SessionAttachMode::Control).await;
    let mut rx_fast = fast.events.subscribe();

    // 执行不受慢订阅者阻塞，健康兄弟客户端完整收到连续递增的 seq。
    let prompt_res = tokio::time::timeout(
        Duration::from_secs(10),
        fast.handle.call::<SessionPrompt>(PromptParams {
            session_id: sid.clone(),
            input: vec![InputPart::Text {
                text: "高频流".into(),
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
    .expect("慢订阅者不得阻塞主执行")
    .expect("prompt 成功");
    assert_eq!(prompt_res.finish_reason, moc_protocol::FinishReason::Stop);

    // 放行慢订阅者的读循环以接收滞后通知。
    slow_released.store(true, Ordering::Release);
    slow_notify.notify_waiters();

    // 健康兄弟客户端应收到完整 PromptFinished 且 seq 严格连续递增、无滞后通知。
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if fast
                .updates
                .lock()
                .iter()
                .any(|u| matches!(u.update, SessionUpdate::PromptFinished { .. }))
            {
                break;
            }
            let _ = rx_fast.recv().await;
        }
    })
    .await
    .expect("健康订阅者应收到 PromptFinished");

    {
        let fast_events = fast.updates.lock();
        let seqs: Vec<u64> = fast_events
            .iter()
            .filter(|u| u.subscription_id == att_fast.subscription_id)
            .map(|u| u.seq)
            .collect();
        assert!(seqs.len() > 600, "健康订阅者应收到全部 600+ 事件");
        for pair in seqs.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "健康订阅者 seq 必须严格连续");
        }
    }
    assert!(fast.lagged.lock().is_empty(), "健康订阅者不应收到 lagged");

    // 慢订阅者应收到 session/subscription_lagged，且重新 attach 可恢复。
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !slow.lagged.lock().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("慢订阅者应收到 session/subscription_lagged");

    let lag = slow.lagged.lock()[0].clone();
    assert_eq!(lag.session_id, sid);
    assert_eq!(lag.subscription_id, att_slow.subscription_id);
    assert!(lag.latest_seq >= lag.expected_seq);

    // 重新 attach 恢复：连接依然可用且可拿到最新快照（大载荷消息下不拉取全文历史以保持内联快照）。
    let reattached = slow
        .handle
        .call::<SessionAttach>(SessionAttachParams {
            session_id: sid.clone(),
            mode: SessionAttachMode::Observe,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            full_messages: false,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: false,
        })
        .await
        .expect("重新 session/attach");
    let SessionAttachSnapshotPayload::Inline {
        snapshot: recovered,
    } = reattached.snapshot
    else {
        panic!("不含历史的恢复快照应内联返回");
    };
    assert!(recovered.active_operation.is_none());

    slow.handle.close().await;
    slow.conn.wait().await;
    fast.handle.close().await;
    fast.conn.wait().await;
    upstream.await.unwrap();
    h.close().await;
}

#[tokio::test]
async fn plan_approve_auto_execute_continues_after_initiator_disconnects() {
    let upstream = MockServer::builder().start().await;
    let turns = Arc::new(AtomicUsize::new(0));
    let turns_ref = Arc::clone(&turns);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_req: &wiremock::Request| {
            let turn = turns_ref.fetch_add(1, Ordering::SeqCst);
            match turn {
                0 => ResponseTemplate::new(200).set_body_raw(
                    tool_stream(vec![(
                        "call_plan_1",
                        "plan",
                        json!({"title": "审阅计划", "markdown": "# 方案\n1. 执行\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
                    )]),
                    "text/event-stream",
                ),
                1 => ResponseTemplate::new(200).set_body_raw(
                    tool_stream(vec![("call_exit_1", "exit_plan", json!({"recommended_execution_strategy":"normal",}))]),
                    "text/event-stream",
                ),
                _ => ResponseTemplate::new(200)
                    .set_body_raw(text_stream("计划执行完毕"), "text/event-stream"),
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
    let sid = h
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: true,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("创建计划会话")
        .id;

    let client_a = connect_client(&h, "client-a", true, 64 * 1024, None).await;
    let _ = attach_snapshot(&client_a.handle, &sid, SessionAttachMode::Control).await;

    client_a
        .handle
        .call::<SessionPrompt>(PromptParams {
            session_id: sid.clone(),
            input: vec![InputPart::Text {
                text: "先出计划".into(),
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
        .expect("提交计划");

    let loaded = client_a
        .handle
        .call::<SessionLoad>(SessionLoadParams {
            session_id: sid.clone(),
            max_entries: None,
            omit_auxiliary: false,
            read_only: false,
        })
        .await
        .expect("读取计划");
    let plan_id = loaded.plans.last().expect("待审计划").plan_id.clone();

    // 发起端提交 auto_execute: true 后立刻断线，Core 必须在离线状态下跑完计划执行。
    let approved = client_a
        .handle
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                client_a
                    .handle
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: sid.clone(),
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
            session_id: sid.clone(),
            plan_id,
            action: PlanAction::Execute,
            execution_engine: None,
            execution_model: None,
            auto_execute: true,
            accept_risk: None,
        })
        .await
        .expect("批准并自动执行");
    assert!(approved.started_operation_id.is_some());

    client_a.handle.close().await;
    client_a.conn.wait().await;

    // 稍后新连接检查执行结果已写入磁盘。
    let client_b = connect_client(&h, "client-b", true, 64 * 1024, None).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let loaded = client_b
                .handle
                .call::<SessionLoad>(SessionLoadParams {
                    session_id: sid.clone(),
                    max_entries: None,
                    omit_auxiliary: false,
                    read_only: false,
                })
                .await
                .expect("检查执行历史");
            if loaded
                .entries
                .last()
                .is_some_and(|e| e.message.text() == "计划执行完毕")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("发起端断线后 Core 内置计划续跑应完成并落盘");

    client_b.handle.close().await;
    client_b.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn status_version_stays_monotonic_across_session_unload_and_reattach() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;

    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let client = connect_client(&h, "client-status", true, 64 * 1024, None).await;
    // 只让被测连接订阅，避免 Harness 的额外控制端阻止闲置卸载。
    let sid = h.session_without_attach(SessionEngine::Standard).await;
    let _ = attach_snapshot(&client.handle, &sid, SessionAttachMode::Control).await;

    let send_prompt = |text: &str| PromptParams {
        session_id: sid.clone(),
        input: vec![InputPart::Text { text: text.into() }],
        mode: None,
        enter_plan: false,
        enter_goal: false,
        grill: None,
        agent_message: None,
        goal_round: None,
        max_turns: None,
    };

    client
        .handle
        .call::<SessionPrompt>(send_prompt("第一轮"))
        .await
        .expect("第一轮提示");
    client
        .handle
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: sid.clone(),
        })
        .await
        .expect("卸载会话");

    // 卸载后再附着并跑第二轮，模拟空闲维护淘汰后重开工作。
    let _ = attach_snapshot(&client.handle, &sid, SessionAttachMode::Control).await;
    client
        .handle
        .call::<SessionPrompt>(send_prompt("第二轮"))
        .await
        .expect("第二轮提示");

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let matched = {
                let guard = client.statuses.lock();
                guard
                    .iter()
                    .filter(|s| s.session_id == sid && s.state == SessionRunState::Running)
                    .count()
                    >= 2
            };
            if matched {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("应收到两轮 Running 状态推送");

    let session_statuses: Vec<SessionStatusSummary> = client
        .statuses
        .lock()
        .iter()
        .filter(|s| s.session_id == sid)
        .cloned()
        .collect();
    for pair in session_statuses.windows(2) {
        assert!(
            pair[1].version > pair[0].version,
            "跨 unload 重建后状态版本号必须严格单调递增: {:?} -> {:?}",
            pair[0],
            pair[1]
        );
    }

    client.handle.close().await;
    client.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn another_web_client_receives_status_and_cold_session_changes_without_attach() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let other = connect_client(&h, "web-other", true, 64 * 1024, None).await;
    let sid = h.session(SessionEngine::Standard).await;
    h.prompt(&sid, "同步").await;
    let unload = || SessionUnloadParams {
        session_id: sid.clone(),
    };
    h.client.call::<SessionUnload>(unload()).await.unwrap();
    h.client
        .call::<SessionRename>(SessionRenameParams {
            session_id: sid.clone(),
            title: "改名后".into(),
        })
        .await
        .unwrap();
    h.client.call::<SessionUnload>(unload()).await.unwrap();
    h.client
        .call::<SessionDelete>(SessionDeleteParams {
            session_id: sid.clone(),
            worktree_action: Default::default(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if other
                .statuses
                .lock()
                .iter()
                .any(|status| status.session_id == sid && status.state == SessionRunState::Deleted)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("未附着的另一端也应收到删除通知");
    {
        let statuses = other.statuses.lock();
        let mut changes = statuses.iter().filter(|s| s.session_id == sid);
        assert!(changes.any(|s| s.state == SessionRunState::Running));
        assert!(changes.any(|s| s.state == SessionRunState::Idle));
        assert!(changes.any(|s| s.title.as_deref() == Some("改名后")));
    }
    other.handle.close().await;
    other.conn.wait().await;
    h.close().await;
}

#[tokio::test]
async fn attach_with_include_side_data_bundles_and_degrades_gracefully() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let client = connect_client(&h, "web-side-data", true, 64 * 1024, None).await;
    let sid = h.session(SessionEngine::Standard).await;

    // 1. include_side_data: false 时必须省略三项辅态，保持旧客户端线格式兼容。
    let (_, without_side_data) =
        attach_snapshot(&client.handle, &sid, SessionAttachMode::Control).await;
    assert!(without_side_data.context_usage.is_none());
    assert!(without_side_data.plugins.is_none());
    assert!(without_side_data.mcp_status.is_none());
    let serialized = serde_json::to_value(&without_side_data).unwrap();
    assert!(serialized.get("context_usage").is_none());
    assert!(serialized.get("plugins").is_none());
    assert!(serialized.get("mcp_status").is_none());

    // 发送一轮对话使会话持久化，便于后续重启测试辅态失败降级。
    client
        .handle
        .call::<SessionPrompt>(PromptParams {
            session_id: sid.clone(),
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
        .expect("首轮提示应落盘");

    // 2. include_side_data: true 时单次 attach 返回 context_usage / plugins / mcp_status。
    let attached = client
        .handle
        .call::<SessionAttach>(SessionAttachParams {
            session_id: sid.clone(),
            mode: SessionAttachMode::Control,
            fallback_observe: false,
            include_history: true,
            max_entries: Some(64),
            max_message_bytes: None,
            full_messages: true,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: true,
        })
        .await
        .expect("带辅态的 session/attach 应成功");
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("小型测试快照应内联返回");
    };
    let usage = snapshot.context_usage.expect("应返回 context_usage");
    assert!(usage.context_window > 0);
    assert!(snapshot.plugins.is_some(), "应返回 plugins 清单");
    let mcp = snapshot.mcp_status.expect("应返回 mcp_status");
    assert!(!mcp.cwd.is_empty());

    // 3. 某一项辅态提供方失败时（模拟配置移除原供应商后重开旧会话，令 context::usage 返回错误），
    //    attach 必须仍成功，且该项优雅降级为 None，其余辅态照常返回。
    client.handle.close().await;
    client.conn.wait().await;
    let config_path = h.root.path().join("home").join("config.toml");
    let config_text = std::fs::read_to_string(&config_path).expect("读取 config.toml");
    let patched = config_text
        .replace("[providers.test", "[providers.other")
        .replace("'test/gpt-test:", "'other/gpt-test:");
    assert_ne!(patched, config_text, "config.toml 应包含原供应商配置");
    std::fs::write(&config_path, patched).expect("写回更新后的 config.toml");

    let h = h.restart().await;
    let client = connect_client(&h, "web-side-data-degraded", true, 64 * 1024, None).await;
    let degraded = client
        .handle
        .call::<SessionAttach>(SessionAttachParams {
            session_id: sid.clone(),
            mode: SessionAttachMode::Control,
            fallback_observe: false,
            include_history: true,
            max_entries: Some(64),
            max_message_bytes: None,
            full_messages: true,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: true,
        })
        .await
        .expect("单项辅态失败不得导致 session/attach 失败");
    let SessionAttachSnapshotPayload::Inline { snapshot } = degraded.snapshot else {
        panic!("小型测试快照应内联返回");
    };
    assert!(
        snapshot.context_usage.is_none(),
        "context::usage 失败时应降级为 None"
    );
    assert!(snapshot.plugins.is_some(), "其余辅态 plugins 仍应正常返回");
    assert!(
        snapshot.mcp_status.is_some(),
        "其余辅态 mcp_status 仍应正常返回"
    );

    client.handle.close().await;
    client.conn.wait().await;
    h.close().await;
}
