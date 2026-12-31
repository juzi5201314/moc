//! 经真实 RPC 和会话转写验证队列，不靠重复投递结束事件模拟派发。
use crate::support::{Gate, Harness, attach_control, text_stream, transcript_entries};
use moc_core::session::entries::Entry;
use moc_protocol::*;
use std::time::Duration;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn input(text: &str) -> Vec<InputPart> {
    vec![InputPart::Text {
        text: text.to_owned(),
    }]
}

async fn command(h: &Harness, sid: &str, command: QueueCommand) -> SessionQueueResult {
    h.client
        .call::<SessionQueue>(SessionQueueParams {
            session_id: sid.to_owned(),
            command,
        })
        .await
        .unwrap()
}

fn enqueue(operation: &str, text: &str, version: u64) -> QueueCommand {
    QueueCommand::Write {
        request_id: format!("request-{version}"),
        expected_version: version,
        action: QueueAction::Enqueue {
            target_operation_id: operation.to_owned(),
            prompt: QueuePrompt {
                input: input(text),
                mode: Some(PromptMode::Ask),
            },
        },
    }
}

struct Held(Gate);
impl Drop for Held {
    fn drop(&mut self) {
        self.0.open();
    }
}

#[tokio::test]
async fn no_client_is_needed_to_drain_and_observers_cannot_read_payloads() {
    let (_server, h, sid, op, held) =
        with_responses("webui", vec![text_stream("完成")], false).await;
    let item_id = command(&h, &sid, enqueue(&op, "B", 0))
        .await
        .receipt
        .unwrap()
        .item_id;
    command(&h, &sid, enqueue(&op, "C", 1)).await;
    h.client.close().await;
    h.connection.wait().await;
    drop(held);
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(&sid).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let entries = store.read_entries(&paths).await.unwrap();
            if entries
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        Entry::Message {
                            user_input: Some(_),
                            ..
                        }
                    )
                })
                .count()
                == 3
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("关闭最后一个控制端后队列没有推进");
    let next = Harness::build_for(h.root, h.core, "webui").await;
    let snapshot = next
        .client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: sid.clone(),
            mode: SessionAttachMode::Observe,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();
    assert!(snapshot.read_only);
    for query in [
        QueueCommand::List,
        QueueCommand::Receipt {
            request_id: "request-0".into(),
        },
        QueueCommand::Get { item_id },
    ] {
        assert!(
            next.client
                .call::<SessionQueue>(SessionQueueParams {
                    session_id: sid.clone(),
                    command: query
                })
                .await
                .is_err()
        );
    }
    attach_control(&next.client, &sid).await;
    let receipt = command(
        &next,
        &sid,
        QueueCommand::Receipt {
            request_id: "request-0".into(),
        },
    )
    .await;
    assert!(receipt.queue.items.is_empty());
    assert!(receipt.receipt.unwrap().entry_id.is_some());
    assert_eq!(users(&next, &sid).await, ["A", "B", "C"]);
    next.close().await;
}

#[tokio::test]
async fn restart_does_not_skip_a_lost_shell_command() {
    let (_server, h, sid, op, held) = with_responses("tui", vec![text_stream("ok")], false).await;
    let action = QueueAction::Shell {
        target_operation_id: op.clone(),
        command: BashCommand {
            command: "echo temporary-only".into(),
            exclude_from_context: true,
        },
    };
    write_action(&h, &sid, 0, action).await;
    command(&h, &sid, enqueue(&op, "C", 1)).await;
    h.client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: sid.clone(),
            operation_id: Some(op),
        })
        .await
        .unwrap();
    drop(held);
    wait_for(&h, &sid, |q| q.paused.is_some()).await;
    let h = h.restart_for("tui").await;
    attach_control(&h.client, &sid).await;
    let state = command(&h, &sid, QueueCommand::List).await;
    assert_eq!(state.queue.paused, Some(QueuePause::MissingShell));
    assert_eq!(state.previews, ["", "C"]);
    let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(&sid).await.unwrap().unwrap();
    let manifest = tokio::fs::read_to_string(paths.sidecar.join("queue/manifest.json"))
        .await
        .unwrap();
    assert!(!manifest.contains("temporary-only"));
    assert_eq!(users(&h, &sid).await, ["A"]);
    h.close().await;
}

async fn setup() -> (MockServer, Harness, String, String, Held) {
    with_responses("test", vec![text_stream("ok")], false).await
}

async fn with_responses(
    frontend: &str,
    responses: Vec<String>,
    plan: bool,
) -> (MockServer, Harness, String, String, Held) {
    with_review_pause(frontend, responses, plan, None).await
}

async fn with_review_pause(
    frontend: &str,
    responses: Vec<String>,
    plan: bool,
    reviewing: Option<std::sync::Arc<tokio::sync::Notify>>,
) -> (MockServer, Harness, String, String, Held) {
    let server = MockServer::start().await;
    let gate = Gate::new();
    let wait = gate.clone();
    let index = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &wiremock::Request| {
            wait.wait();
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] != true {
                let summary = crate::support::soft_checkpoint("保留计划和接口决策");
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id":"summary","choices":[{"index":0,"message":{"role":"assistant","content":summary},"finish_reason":"stop"}]
                }));
            }
            let i = index.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut response = ResponseTemplate::new(200);
            if i == 1 && let Some(signal) = &reviewing {
                signal.notify_one();
                response = response.set_delay(Duration::from_secs(3));
            }
            let mut stream = responses.get(i).cloned().unwrap_or_else(|| text_stream("ok"));
            if stream.contains("$EVIDENCE") {
                let proof = body["messages"].as_array().unwrap().iter().rev().find_map(|message| {
                    let output: serde_json::Value = serde_json::from_str(message["content"].as_str()?).ok()?;
                    output["evidence"][0][0].as_str().map(str::to_owned)
                }).expect("执行轮必须先取得真实验收证据");
                stream = stream.replace("$EVIDENCE", &proof);
            }
            response.set_body_string(stream)
        })
        .mount(&server)
        .await;
    let h = Harness::for_frontend(
        frontend,
        &server.uri(),
        "[compaction]\nmethod='moc'\nauto=false\n[limits]\nmax_length_continues=0\n[plan.review]\nmode='auto'",
    )
    .await;
    let sid = if plan {
        h.session_plan(SessionEngine::Standard).await
    } else {
        h.session(SessionEngine::Standard).await
    };
    if plan {
        h.client
            .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                session_id: sid.clone(),
                autonomy: SessionAutonomy::Unattended,
            })
            .await
            .unwrap();
    }
    let client = h.client.clone();
    let session_id = sid.clone();
    tokio::spawn(async move {
        let _ = client
            .call::<SessionPrompt>(PromptParams {
                session_id,
                input: input("A"),
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await;
    });
    let held = Held(gate);
    let op = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(op) = {
                let updates = h.updates.lock();
                updates
                    .iter()
                    .any(|u| matches!(u, SessionUpdate::UserMessageCommitted { .. }))
                    .then(|| {
                        updates.iter().find_map(|u| match u {
                            SessionUpdate::OperationStarted { operation_id, .. } => {
                                Some(operation_id.clone())
                            }
                            _ => None,
                        })
                    })
                    .flatten()
            } {
                break op;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("首条用户输入已提交");
    (server, h, sid, op, held)
}

async fn wait_for(h: &Harness, sid: &str, check: impl Fn(&QueueSnapshot) -> bool) -> QueueSnapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let queue = command(h, sid, QueueCommand::List).await.queue;
            if check(&queue) {
                break queue;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("未得到预期的队列状态")
}

async fn users(h: &Harness, sid: &str) -> Vec<String> {
    transcript_entries(h, sid)
        .await
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Message {
                message,
                user_input: Some(_),
                ..
            } => Some(message.text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn committed_queue_drains_in_order_and_retains_receipts() {
    let (_server, h, sid, op, held) = setup().await;
    let write = enqueue(&op, "B", 0);
    let first = command(&h, &sid, write.clone()).await;
    assert_eq!(
        command(&h, &sid, write.clone()).await.receipt,
        first.receipt
    );
    command(&h, &sid, enqueue(&op, "C", 1)).await;
    assert_eq!(users(&h, &sid).await, ["A"]);
    assert!(
        h.client
            .call::<SessionUnlock>(SessionUnlockParams {
                session_id: sid.clone(),
                force: false
            })
            .await
            .is_err()
    );
    drop(held);
    wait_for(&h, &sid, |q| q.items.is_empty()).await;
    let receipt = command(
        &h,
        &sid,
        QueueCommand::Receipt {
            request_id: "request-0".into(),
        },
    )
    .await
    .receipt
    .unwrap();
    assert!(receipt.entry_id.is_some());
    assert_eq!(command(&h, &sid, write).await.receipt.unwrap(), receipt);
    assert_eq!(users(&h, &sid).await, ["A", "B", "C"]);
    h.close().await;
}

#[tokio::test]
async fn cancelled_queue_survives_restart_and_waits_for_original_retry() {
    let (_server, h, sid, op, held) = setup().await;
    command(&h, &sid, enqueue(&op, "B", 0)).await;
    let cancelled = h
        .client
        .call::<SessionCancel>(SessionCancelParams {
            session_id: sid.clone(),
            operation_id: Some(op),
        })
        .await
        .unwrap();
    assert!(cancelled.cancelled);
    drop(held);
    wait_for(&h, &sid, |q| q.paused.is_some()).await;
    let h = h.restart().await;
    attach_control(&h.client, &sid).await;
    let paused = command(&h, &sid, QueueCommand::List).await;
    assert!(paused.queue.paused.is_some());
    assert_eq!(paused.previews, ["B"]);
    assert_eq!(users(&h, &sid).await, ["A"]);
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: sid.clone(),
        })
        .await
        .unwrap();
    wait_for(&h, &sid, |q| q.items.is_empty()).await;
    assert_eq!(users(&h, &sid).await, ["A", "B"]);
    h.close().await;
}

#[tokio::test]
async fn replacement_is_the_only_authorized_successor_of_a_cancelled_operation() {
    let (_server, h, sid, op, held) = setup().await;
    command(&h, &sid, enqueue(&op, "B", 0)).await;
    let item = command(&h, &sid, enqueue(&op, "C", 1))
        .await
        .receipt
        .unwrap()
        .item_id;
    command(
        &h,
        &sid,
        QueueCommand::Write {
            request_id: "now".into(),
            expected_version: 2,
            action: QueueAction::SendNow {
                item_id: item,
                target_operation_id: Some(op.clone()),
            },
        },
    )
    .await;
    drop(held);
    wait_for(&h, &sid, |q| q.items.is_empty()).await;
    let late = h
        .client
        .call::<SessionSteer>(SteerParams {
            session_id: sid.clone(),
            input: input("stale"),
            target_operation_id: op,
        })
        .await
        .unwrap();
    assert!(!late.accepted);
    assert_eq!(users(&h, &sid).await, ["A", "C", "B"]);
    h.close().await;
}

#[tokio::test]
async fn impossible_review_without_a_plan_is_not_execution() {
    use crate::support::tool_stream;
    use serde_json::json;
    let proof = |text| json!({"goal":"让零等于一","proof":text,"alternatives":"换一个目标"});
    let claim = tool_stream(vec![(
        "claim",
        "exit_plan",
        json!({"impossible":proof("零和一不同")}),
    )]);
    let report = tool_stream(vec![(
        "proof",
        "yield",
        json!({"report":"目标不可达","result":{"summary":"无法实现","findings":[],"checks":[],"impossible":proof("一是零的后继，后继不等于零")}}),
    )]);
    for resume in [false, true] {
        let signal = std::sync::Arc::new(tokio::sync::Notify::new());
        let (_server, h, sid, op, held) = with_review_pause(
            "web",
            vec![claim.clone(), report.clone(), report.clone()],
            true,
            resume.then(|| signal.clone()),
        )
        .await;
        command(&h, &sid, enqueue(&op, "B", 0)).await;
        drop(held);
        let h = if resume {
            tokio::time::timeout(Duration::from_secs(5), signal.notified())
                .await
                .unwrap();
            h.client
                .call::<SessionPause>(SessionPauseParams {
                    session_id: sid.clone(),
                })
                .await
                .unwrap();
            let h = h.restart_for("web").await;
            attach_control(&h.client, &sid).await;
            let paused = command(&h, &sid, QueueCommand::List).await.queue;
            assert!(paused.paused.is_some());
            assert_eq!(paused.items.len(), 1);
            h.client
                .call::<SessionRetry>(SessionRetryParams {
                    session_id: sid.clone(),
                })
                .await
                .unwrap();
            h
        } else {
            h
        };
        let queue = wait_for(&h, &sid, |q| q.paused.is_some() || q.items.is_empty()).await;
        assert_eq!(
            queue.paused,
            Some(QueuePause::Impossible),
            "恢复审查：{resume}"
        );
        assert_eq!(users(&h, &sid).await, ["A"]);
        assert!(h.load(&sid).await.plans.is_empty());
        h.close().await;
    }
}

#[tokio::test]
async fn unattended_approval_needs_successful_execution_before_dispatch() {
    use crate::support::tool_stream;
    use serde_json::json;
    for success in [true, false] {
        let plan = tool_stream(vec![
            (
                "save",
                "plan",
                json!({"title":"检查","markdown":"核对结果\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
            ),
            (
                "submit",
                "exit_plan",
                json!({"recommended_execution_strategy":"normal",}),
            ),
        ]);
        let report = tool_stream(vec![(
            "proof",
            "yield",
            json!({"report":"已核实","result":{"summary":"通过","findings":[],"checks":[]}}),
        )]);
        let execution = if success {
            text_stream("已执行")
        } else {
            text_stream("截断").replace("\"stop\"", "\"length\"")
        };
        // 执行轮既要提交可核验的证据，也要正常结束，才能放行后继。
        let inspect = tool_stream(vec![("inspect", "find", json!({"glob":["*.toml"]}))]);
        let list = tool_stream(vec![("list", "plan_check", json!({}))]);
        let check = tool_stream(vec![(
            "check",
            "plan_check",
            json!({
                "item":1, "status":"passed", "observation":"已核对工作区的配置文件列表", "evidence":["$EVIDENCE"]
            }),
        )]);
        let (_server, h, sid, op, held) = with_responses(
            "web",
            vec![plan, report, inspect, list, check, execution],
            true,
        )
        .await;
        command(&h, &sid, enqueue(&op, "B", 0)).await;
        drop(held);
        let queue = wait_for(&h, &sid, |q| q.paused.is_some() || q.items.is_empty()).await;
        let inputs = users(&h, &sid).await;
        assert!(
            inputs
                .get(1)
                .is_some_and(|s| s.starts_with("Read the approved plan at ")),
            "未进入执行轮：{inputs:?}，{queue:?}"
        );
        assert_eq!(
            inputs.iter().filter(|s| s.as_str() == "B").count(),
            usize::from(success),
            "{inputs:?}，{queue:?}"
        );
        assert_eq!(queue.items.is_empty(), success);
        h.close().await;
    }
}

async fn write_action(
    h: &Harness,
    sid: &str,
    version: u64,
    action: QueueAction,
) -> SessionQueueResult {
    command(
        h,
        sid,
        QueueCommand::Write {
            request_id: format!("control-{version}"),
            expected_version: version,
            action,
        },
    )
    .await
}

async fn wait_idle(h: &Harness) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if h.updates
                .lock()
                .iter()
                .rev()
                .find_map(|event| match event {
                    SessionUpdate::MainSlotChanged { operation_id } => Some(operation_id.is_none()),
                    _ => None,
                })
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("主槽未释放");
}

#[tokio::test]
async fn compaction_defers_steering_and_interrupts_without_reordering() {
    use CompactCase::*;
    #[derive(Clone, Copy)]
    enum CompactCase {
        Manual,
        Overflow,
        Switch,
        Cancel,
    }
    for case in [Manual, Overflow, Switch, Cancel] {
        let server = MockServer::start().await;
        let held = Held(Gate::new());
        let wait = held.0.clone();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                if body["stream"] != true {
                    wait.wait();
                    let summary = crate::support::soft_checkpoint("保留历史任务要求");
                    return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "id":"summary","choices":[{"index":0,"message":{"role":"assistant","content":summary},"finish_reason":"stop"}]
                    }));
                }
                let overflow = matches!(case, Overflow) && calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1;
                let response = if overflow {
                    "data: {\"error\":{\"message\":\"maximum context length exceeded\",\"code\":\"context_length_exceeded\",\"type\":\"invalid_request_error\"}}\n\n".into()
                } else {
                    text_stream("ok")
                };
                ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
            })
            .mount(&server)
            .await;
        let h = Harness::new(&server.uri(), "openai_chat",
            "[providers.test.models.small]\ncontext_window=32000\nmax_output_tokens=4096\n\
             [compaction]\nmethod='moc'\nkeep_recent_tokens=100\nthreshold={mode='tokens',value=900000}").await;
        let sid = h.session(SessionEngine::Standard).await;
        let repeats = if matches!(case, Switch) { 8000 } else { 300 };
        h.prompt(&sid, &"上下文填充".repeat(repeats)).await;
        let client = h.client.clone();
        let session_id = sid.clone();
        let running = tokio::spawn(async move {
            match case {
                Manual | Cancel => {
                    let res = client
                        .call::<SessionCompact>(SessionCompactParams {
                            session_id,
                            model: None,
                        })
                        .await;
                    assert_eq!(res.is_err(), matches!(case, Cancel), "{res:?}");
                }
                Switch => {
                    let res = client
                        .call::<SessionSetModel>(SessionSetModelParams {
                            session_id,
                            selector: "test/small:off".into(),
                            overflow: SessionModelOverflowAction::Compact,
                        })
                        .await
                        .unwrap();
                    assert!(res.compaction_error.is_none(), "{res:?}");
                }
                Overflow => {
                    client
                        .call::<SessionPrompt>(PromptParams {
                            session_id,
                            input: input("继续"),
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
                }
            }
        });
        let target = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(op) = {
                    let updates = h.updates.lock();
                    updates
                        .iter()
                        .any(|e| matches!(e, SessionUpdate::ContextCompactionStarted))
                        .then(|| {
                            updates
                                .iter()
                                .rev()
                                .find_map(|e| match e {
                                    SessionUpdate::OperationStarted { operation_id, .. } => {
                                        Some(operation_id.clone())
                                    }
                                    _ => None,
                                })
                                .unwrap()
                        })
                } {
                    break op;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("未收到压缩开始事件");
        command(&h, &sid, enqueue(&target, "B", 0)).await;
        let result = h
            .client
            .call::<SessionSteer>(SteerParams {
                session_id: sid.clone(),
                target_operation_id: target.clone(),
                input: input("C"),
            })
            .await
            .unwrap();
        assert!(!result.accepted, "拒绝补充，客户端改用排队");
        command(&h, &sid, enqueue(&target, "C", 1)).await;
        let queued = write_action(
            &h,
            &sid,
            2,
            QueueAction::Interrupt {
                target_operation_id: target.clone(),
                prompt: QueuePrompt {
                    input: input("D"),
                    mode: None,
                },
            },
        )
        .await;
        assert_eq!(queued.receipt.unwrap().change, QueueChange::Enqueue);
        assert_eq!(
            command(&h, &sid, QueueCommand::List).await.previews,
            ["B", "C", "D"]
        );
        assert!(!running.is_finished());
        if matches!(case, Cancel) {
            let stopped = h
                .client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: sid.clone(),
                    operation_id: Some(target),
                })
                .await
                .unwrap();
            assert!(stopped.cancelled);
        }
        drop(held);
        running.await.unwrap();
        wait_idle(&h).await;
        if matches!(case, Cancel) {
            let queue = command(&h, &sid, QueueCommand::List).await.queue;
            assert_eq!(queue.paused, Some(QueuePause::Interrupted));
            assert_eq!(queue.items.len(), 3);
        } else {
            assert!(
                users(&h, &sid)
                    .await
                    .ends_with(&["B".into(), "C".into(), "D".into()])
            );
        }
        h.close().await;
    }
}
#[tokio::test]
async fn interrupt_rebinds_remaining_items_and_rejects_stale_mutations() {
    let (_server, h, sid, op, held) = setup().await;
    let first = command(&h, &sid, enqueue(&op, "B", 0))
        .await
        .receipt
        .unwrap();
    command(&h, &sid, enqueue(&op, "C", 1)).await;
    let rejected = [
        enqueue(&op, "改写旧请求", 0),
        enqueue("另一个操作", "错误目标", 2),
        QueueCommand::Write {
            request_id: "stale".into(),
            expected_version: 1,
            action: QueueAction::Move {
                item_id: first.item_id,
                before: None,
            },
        },
    ];
    for command in rejected {
        assert!(
            h.client
                .call::<SessionQueue>(SessionQueueParams {
                    session_id: sid.clone(),
                    command
                })
                .await
                .is_err()
        );
    }
    write_action(
        &h,
        &sid,
        2,
        QueueAction::Interrupt {
            target_operation_id: op,
            prompt: QueuePrompt {
                input: input("D"),
                mode: None,
            },
        },
    )
    .await;
    drop(held);
    wait_for(&h, &sid, |q| q.items.is_empty()).await;
    wait_idle(&h).await;
    assert_eq!(users(&h, &sid).await, ["A", "D", "B", "C"]);
    h.close().await;
}

#[tokio::test]
async fn length_and_unrelated_success_never_release_the_queue() {
    let (_server, h, sid, op, held) = with_responses(
        "web",
        vec![text_stream("partial").replace("\"stop\"", "\"length\"")],
        false,
    )
    .await;
    let id = command(&h, &sid, enqueue(&op, "B", 0))
        .await
        .receipt
        .unwrap()
        .item_id;
    drop(held);
    wait_idle(&h).await;
    assert_eq!(
        command(&h, &sid, QueueCommand::List).await.queue.paused,
        Some(QueuePause::Failed)
    );
    h.prompt(&sid, "无关问题").await;
    wait_idle(&h).await;
    let paused = command(&h, &sid, QueueCommand::List).await.queue;
    assert_eq!(paused.paused, Some(QueuePause::Unverified));
    assert_eq!(users(&h, &sid).await, ["A", "无关问题"]);
    write_action(
        &h,
        &sid,
        paused.version,
        QueueAction::SendNow {
            item_id: id,
            target_operation_id: None,
        },
    )
    .await;
    wait_for(&h, &sid, |q| q.items.is_empty()).await;
    assert_eq!(users(&h, &sid).await, ["A", "无关问题", "B"]);
    h.close().await;
}

#[tokio::test]
async fn late_enqueue_requires_the_same_uninterrupted_lease_and_no_successor() {
    let (_server, h, sid, op, held) = setup().await;
    drop(held);
    wait_idle(&h).await;
    command(&h, &sid, enqueue(&op, "B", 0)).await;
    let queue = wait_for(&h, &sid, |q| q.items.is_empty()).await;
    wait_idle(&h).await;
    assert_eq!(users(&h, &sid).await, ["A", "B"]);
    let last = h
        .updates
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionUpdate::OperationStarted { operation_id, .. } => Some(operation_id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        h.client
            .call::<SessionQueue>(SessionQueueParams {
                session_id: sid.clone(),
                command: enqueue(&op, "旧轮", queue.version)
            })
            .await
            .is_err()
    );
    h.client
        .call::<SessionUnlock>(SessionUnlockParams {
            session_id: sid.clone(),
            force: false,
        })
        .await
        .unwrap();
    attach_control(&h.client, &sid).await;
    assert!(
        h.client
            .call::<SessionQueue>(SessionQueueParams {
                session_id: sid.clone(),
                command: enqueue(&last, "旧租约", queue.version)
            })
            .await
            .is_err()
    );
    assert_eq!(users(&h, &sid).await, ["A", "B"]);
    h.close().await;
}

#[tokio::test]
async fn missing_file_pauses_before_user_commit_and_preserves_following_items() {
    let (_server, h, sid, op, held) = setup().await;
    let prompt = QueuePrompt {
        input: vec![
            InputPart::Text {
                text: "不能只发正文".into(),
            },
            InputPart::File {
                name: "不存在.txt".into(),
                path: "/missing/不存在.txt".into(),
            },
        ],
        mode: Some(PromptMode::Ask),
    };
    let item_id = write_action(
        &h,
        &sid,
        0,
        QueueAction::Enqueue {
            target_operation_id: op.clone(),
            prompt: prompt.clone(),
        },
    )
    .await
    .receipt
    .unwrap()
    .item_id;
    command(&h, &sid, enqueue(&op, "C", 1)).await;
    drop(held);
    let queue = wait_for(&h, &sid, |q| q.paused.is_some()).await;
    assert_eq!(queue.paused, Some(QueuePause::InvalidInput));
    assert_eq!(queue.items.len(), 2);
    assert_eq!(
        command(&h, &sid, QueueCommand::Get { item_id })
            .await
            .prompt,
        Some(prompt)
    );
    assert_eq!(users(&h, &sid).await, ["A"]);
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn temporary_shell_requires_a_successful_exit_before_continuing() {
    for success in [true, false] {
        let (_server, h, sid, op, held) =
            with_responses("tui", vec![text_stream("ok")], false).await;
        let shell = BashCommand {
            command: if success { "exit 0" } else { "exit 1" }.into(),
            exclude_from_context: true,
        };
        write_action(
            &h,
            &sid,
            0,
            QueueAction::Shell {
                target_operation_id: op.clone(),
                command: shell,
            },
        )
        .await;
        command(&h, &sid, enqueue(&op, "C", 1)).await;
        drop(held);
        let queue = wait_for(&h, &sid, |q| q.paused.is_some() || q.items.is_empty()).await;
        assert_eq!(queue.items.is_empty(), success);
        assert_eq!(users(&h, &sid).await.contains(&"C".to_owned()), success);
        h.close().await;
    }
}
