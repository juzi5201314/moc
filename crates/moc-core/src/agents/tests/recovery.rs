//! 用真实子会话、提示锁和收尾屏障检查竞争分支，不靠网络耗时安排次序。
use super::{running_agent, support};
use crate::agents::supervisor::EnqueueRecovery;
use crate::session::entries::{
    AgentSessionMeta, EntryPayload, SessionOrigin, TurnCommit, UserInput,
};
use moc_llm::{ContentPart, Message, Role, ToolCall, message_content};
use moc_protocol::methods::*;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Barrier, Notify},
    time::timeout,
};
use wiremock::MockServer;

async fn child(h: &support::Harness, parent: &str, schema: Option<Value>) -> SessionInfo {
    let sessions = &h.core.inner.sessions;
    sessions
        .append_message(parent, Message::user_text("父任务"), None, None)
        .await
        .unwrap();
    sessions
        .create(
            h.root.path().join("work"),
            "test/gpt-test:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("执行者"),
            SessionOrigin::spawned(
                parent,
                1,
                Some(AgentSessionMeta {
                    output_schema: schema,
                    ..Default::default()
                }),
            ),
            false,
        )
        .await
        .unwrap()
}

async fn read_only_input(h: &support::Harness, id: &str) {
    h.core
        .inner
        .sessions
        .append_turn(
            id,
            EntryPayload::UserInput {
                message: Message::user_text("只读询问"),
                source: UserInput::Manual,
            },
            TurnCommit::Input {
                ask: true,
                max_turns: Some(3),
            },
        )
        .await
        .unwrap();
}

fn assert_read_only(body: Value) {
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Answer in plain text")
    );
    for tool in body["tools"].as_array().unwrap() {
        assert!(!matches!(
            tool["function"]["name"].as_str(),
            Some("write" | "edit" | "spawn_agent" | "yield" | "send_message")
        ));
    }
}

#[tokio::test]
async fn queued_probe_survives_busy_stop_and_obeys_pause_or_original_ask() {
    for pause in [true, false] {
        let upstream = MockServer::builder().start().await;
        support::mount_tool_rounds(&upstream, [support::text_stream("只读结果")]).await;
        let h = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
        let parent = h.session(SessionEngine::Standard).await;
        let session = child(&h, &parent, None).await;
        let inner = &h.core.inner;
        let id = session.id;
        read_only_input(&h, &id).await;
        let reason = SuspendReasonKind::RateLimited;
        inner
            .sessions
            .append(
                &id,
                EntryPayload::SessionSuspend {
                    reason,
                    detail: None,
                    terminated_jobs: Vec::new(),
                },
            )
            .await
            .unwrap();
        let record = inner.sessions.get(&id).await.unwrap();
        let lock = record.try_prompt_lock().unwrap();
        let mut runtime = running_agent(Arc::new(Notify::new()));
        runtime.operation_id = "原挂起".into();
        runtime.info.id.clone_from(&id);
        runtime.info.parent_id.clone_from(&parent);
        runtime.info.status = AgentStatus::Suspended;
        runtime.info.auto_recovering = true;
        runtime.info.suspend_reason = Some(reason);
        inner.agents.lock().await.items.insert(id.clone(), runtime);
        let mut events = h.events.subscribe();
        inner
            .supervisor
            .maybe_enqueue(
                inner,
                EnqueueRecovery {
                    operation_id: "原挂起".into(),
                    agent_id: id.clone(),
                    parent_id: parent.clone(),
                    rate_key: inner.recovery_key(&session.cwd, &session.model).unwrap(),
                    capabilities: Default::default(),
                    suspend_reason: reason,
                    detail: None,
                    retry_after: None,
                    max_backoff_secs: 0.01,
                    max_concurrency: Some(1),
                    auto_resume_window_secs: 10,
                },
            )
            .unwrap();
        timeout(Duration::from_secs(3), async {
            loop {
                if matches!(
                    events.recv().await.unwrap(),
                    SessionUpdate::AgentStatusChanged {
                        auto_recovering: true,
                        retry_at_ms: Some(_),
                        ..
                    }
                ) {
                    break;
                }
            }
        })
        .await
        .expect("探针遇锁后必须重排");
        assert!(
            crate::agents::stop(inner, parent.clone(), id.clone(), None)
                .await
                .is_err()
        );
        assert!(inner.supervisor.owns(&id, "原挂起"));
        assert!(upstream.received_requests().await.unwrap().is_empty());
        drop(lock);
        if pause {
            crate::service::pause::pause_session_tree(
                inner,
                &id,
                SuspendReasonKind::UserPaused,
                false,
            )
            .await
            .unwrap();
            let agents = inner.agents.lock().await;
            let info = &agents.items[&id].info;
            assert!(!info.auto_recovering && info.retry_at_ms.is_none());
            assert_eq!(info.suspend_reason, Some(SuspendReasonKind::UserPaused));
            drop(agents);
            assert!(upstream.received_requests().await.unwrap().is_empty());
            assert_eq!(
                record
                    .state
                    .lock()
                    .await
                    .last_suspend
                    .as_ref()
                    .unwrap()
                    .reason,
                SuspendReasonKind::UserPaused
            );
        } else {
            timeout(Duration::from_secs(5), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap(),
                        SessionUpdate::AgentStatusChanged {
                            status: AgentStatus::Completed,
                            ..
                        }
                    ) {
                        break;
                    }
                }
            })
            .await
            .unwrap();
            let requests = upstream.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_read_only(requests[0].body_json().unwrap());
            assert_eq!(
                h.load(&parent)
                    .await
                    .entries
                    .iter()
                    .filter(|e| e.agent_result.is_some())
                    .count(),
                1
            );
        }
        assert!(!inner.supervisor.owns(&id, "原挂起"));
        h.close().await;
    }
}

#[tokio::test]
async fn structured_child_rejects_ask_before_registration_or_input() {
    let upstream = MockServer::builder().start().await;
    let h = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
    let parent = h.session(SessionEngine::Standard).await;
    let id = child(&h, &parent, Some(json!({"type":"object"}))).await.id;
    let result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "冲突".into(),
            }],
            mode: Some(moc_protocol::PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await;
    assert!(result.unwrap_err().to_string().contains("yield"));
    assert!(
        h.core
            .inner
            .sessions
            .get(&id)
            .await
            .unwrap()
            .state
            .lock()
            .await
            .transcript
            .is_empty()
    );
    assert!(!h.core.inner.agents.lock().await.items.contains_key(&id));
    assert!(upstream.received_requests().await.unwrap().is_empty());
    h.close().await;
}

#[tokio::test]
async fn reask_waits_for_previous_finish_and_uses_selected_ask_boundary() {
    for auto_retry in [false, true] {
        let upstream = MockServer::builder().start().await;
        support::mount_tool_rounds(
            &upstream,
            [
                support::tool_stream(vec![("report", "yield", json!({"report":"旧交付"}))]),
                support::text_stream("重答后的只读结果"),
            ],
        )
        .await;
        let h = support::Harness::with_ask_support(&upstream.uri(), "openai_chat", "").await;
        let parent = h.session(SessionEngine::Standard).await;
        let id = child(&h, &parent, None).await.id;
        let inner = &h.core.inner;
        read_only_input(&h, &id).await;
        for message in [
            Message {
                role: Role::Assistant,
                content: message_content![ContentPart::ToolCall(ToolCall::new(
                    "q",
                    "ask",
                    r#"{"questions":[{"id":"q","question":"选择","options":[{"label":"A"},{"label":"B"}]}]}"#
                ))],
            },
            Message::tool_result("q", "A", false),
        ] {
            inner
                .sessions
                .append_message(&id, message, None, None)
                .await
                .unwrap();
        }
        support::attach_control(&h.client, &id).await;
        let runtime = inner.runtime(&id).await;
        let record = inner.sessions.get(&id).await.unwrap();
        let barrier = Arc::new(Barrier::new(2));
        *runtime.agent_finish_gate.lock().await = Some(barrier.clone());
        let mut events = h.events.subscribe();
        let client = h.client.clone();
        let session_id = id.clone();
        let prompt = tokio::spawn(async move {
            client
                .call::<SessionPrompt>(PromptParams {
                    session_id,
                    input: vec![InputPart::Text {
                        text: "新任务".into(),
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
        timeout(Duration::from_secs(5), barrier.wait())
            .await
            .unwrap();
        let tail = record.state.lock().await.last_entry_id.clone();
        let client = h.client.clone();
        let session_id = id.clone();
        let reask = tokio::spawn(async move {
            client
                .call::<SessionReask>(SessionReaskParams {
                    session_id,
                    tool_call_id: "q".into(),
                    auto_retry,
                    max_entries: None,
                    omit_auxiliary: false,
                })
                .await
        });
        timeout(Duration::from_secs(3), async {
            while record.try_prompt_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(record.state.lock().await.last_entry_id, tail);
        assert!(
            !h.updates
                .lock()
                .iter()
                .any(|event| matches!(event, SessionUpdate::InteractionRequested { .. }))
        );
        barrier.wait().await;
        prompt.await.unwrap().unwrap();
        let interaction = timeout(Duration::from_secs(4), async {
            loop {
                if let SessionUpdate::InteractionRequested { interaction } =
                    events.recv().await.unwrap()
                {
                    break interaction;
                }
            }
        })
        .await
        .unwrap();
        h.client
            .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                session_id: id.clone(),
                operation_id: Some(interaction.operation_id),
                interaction_id: interaction.interaction_id,
                resolution: InteractionResolution::Answered {
                    answer: InteractionAnswer::Ask {
                        result: AskResult {
                            answers: vec![AskAnswer {
                                id: "q".into(),
                                selected: vec!["B".into()],
                                custom: None,
                                attachments: vec![],
                            }],
                        },
                    },
                },
            })
            .await
            .unwrap();
        reask.await.unwrap().unwrap();
        if !auto_retry {
            h.client
                .call::<SessionRetry>(SessionRetryParams {
                    session_id: id.clone(),
                })
                .await
                .unwrap();
        }
        timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    events.recv().await.unwrap(),
                    SessionUpdate::AgentStatusChanged {
                        status: AgentStatus::Completed,
                        ..
                    }
                ) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_read_only(requests[1].body_json().unwrap());
        let reports: Vec<_> = h
            .load(&parent)
            .await
            .entries
            .into_iter()
            .filter(|e| e.agent_result.is_some())
            .map(|e| e.message.text())
            .collect();
        assert_eq!(reports, ["旧交付", "重答后的只读结果"]);
        h.close().await;
    }
}

#[tokio::test]
async fn late_report_is_not_acknowledged_by_parent_stop_and_replays_once() {
    use wiremock::{Mock, Request, ResponseTemplate, matchers::method};
    for engine in [SessionEngine::Standard, SessionEngine::ClmExperimental] {
        let upstream = MockServer::builder().start().await;
        let held = support::Gate::new();
        let response = held.clone();
        let started = Arc::new(Notify::new());
        let ready = started.clone();
        let count = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(method("POST"))
            .respond_with(move |_: &Request| {
                let stream = match count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => support::tool_stream(vec![(
                        "report",
                        "yield",
                        json!({"report":"LATE_DELIVERY"}),
                    )]),
                    1 => {
                        ready.notify_one();
                        response.wait();
                        support::text_stream("已完成")
                    }
                    _ => support::text_stream("收到"),
                };
                ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
            })
            .mount(&upstream)
            .await;
        let h = support::Harness::new(&upstream.uri(), "openai_chat", "").await;
        let parent = h.session(engine).await;
        let id = child(&h, &parent, None).await.id;
        let finish = Arc::new(Barrier::new(2));
        *h.core
            .inner
            .runtime(&id)
            .await
            .agent_finish_gate
            .lock()
            .await = Some(finish.clone());
        {
            let first = h.prompt(&id, "子任务");
            tokio::pin!(first);
            tokio::select! {
                _ = &mut first => panic!("旧收尾不应提前结束"),
                signal = timeout(Duration::from_secs(5), finish.wait()) => { signal.unwrap(); }
            }
            let running = h.prompt(&parent, "父请求");
            tokio::pin!(running);
            tokio::select! {
                _ = &mut running => panic!("父请求必须先在飞"),
                signal = timeout(Duration::from_secs(5), started.notified()) => signal.unwrap(),
            }
            finish.wait().await;
            first.await;
            held.open();
            running.await;
        }
        let before = support::transcript_entries(&h, &parent).await;
        assert_eq!(
            before
                .iter()
                .filter(|e| matches!(
                    e,
                    crate::session::entries::Entry::Message {
                        agent_result: Some(_),
                        ..
                    }
                ))
                .count(),
            1
        );
        let h = h.restart().await;
        support::attach_control(&h.client, &parent).await;
        assert!(
            h.client
                .call::<SessionRetry>(SessionRetryParams {
                    session_id: parent.clone()
                })
                .await
                .is_err()
        );
        h.prompt(&parent, "再问").await;
        let h = h.restart().await;
        support::attach_control(&h.client, &parent).await;
        h.prompt(&parent, "继续").await;
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 4);
        for (index, request) in requests.iter().enumerate().skip(1) {
            let body: Value = request.body_json().unwrap();
            assert_eq!(
                body["messages"]
                    .to_string()
                    .matches("LATE_DELIVERY")
                    .count(),
                usize::from(index >= 2)
            );
        }
        h.close().await;
    }
}
