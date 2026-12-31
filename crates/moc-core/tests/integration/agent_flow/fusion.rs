//! Fusion 交接边界：只向 Lead 交付本轮证据，异步任务不能越过最终答复。

use super::*;
use moc_protocol::methods::{AssistantDelta, SessionUpdate};

fn tool(id: &str, name: &str, arguments: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        support::tool_stream(vec![(id, name, arguments)]),
        "text/event-stream",
    )
}

#[tokio::test]
async fn fusion_switch_to_single_preserves_progress_without_restarting_partner() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    let side = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return match side.fetch_add(1, Ordering::SeqCst) {
                0 => tool(
                    "write",
                    "write",
                    json!({"path":"progress.txt","content":"done"}),
                ),
                _ => ResponseTemplate::new(401).set_body_string("auth_error"),
            };
        }
        if lead.fetch_add(1, Ordering::SeqCst) == 0 {
            return tool("handoff", "sidekick", json!({"message":"CREATE_AND_CHECK"}));
        }
        let messages = body["messages"].to_string();
        assert!(
            messages.contains("CREATE_AND_CHECK") && messages.contains("progress.txt"),
            "{messages}"
        );
        assert!(!messages.contains("auth_error") && !messages.contains("retry will resume"));
        text_response("CONTINUED")
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: parent.clone(),
        })
        .await
        .unwrap();
    assert!(
        usage
            .models
            .iter()
            .any(|row| row.source == UsageSource::Sidekick && row.calls == 0)
    );
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: parent.clone(),
            input: vec![InputPart::Text {
                text: "实施".into(),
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
        .unwrap_err();
    assert!(error.to_string().contains("401"), "{error}");
    h.client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "test/gpt-test".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    assert_eq!(upstream.received_requests().await.unwrap().len(), 3);
    let h = h.restart().await;
    let attached = support::attach_control(&h.client, &parent).await;
    let snap = match attached.snapshot {
        moc_protocol::methods::SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("预期内联快照"),
    };
    assert!(
        snap.fusion_pending,
        "切回单模型未接管前 fusion_pending 必须为 true"
    );
    assert_eq!(
        suspension::retry_parent(&h, &parent).await.message.text(),
        "CONTINUED"
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 4);
    let loaded = h.load(&parent).await;
    for entry in &loaded.entries {
        if let Some(tool) = &entry.tool {
            assert_ne!(
                tool.status,
                moc_protocol::methods::ToolStatus::Error,
                "{entry:?}"
            );
            assert!(!entry.message.text().contains("E_AGENT"), "{entry:?}");
        }
    }
    let agents = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: parent.clone(),
        })
        .await
        .unwrap()
        .agents;
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].status, AgentStatus::Stopped);
    let after = support::attach_control(&h.client, &parent).await;
    let after_snap = match after.snapshot {
        moc_protocol::methods::SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("预期内联快照"),
    };
    assert!(
        !after_snap.fusion_pending,
        "接管后 fusion_pending 必须为 false"
    );
    h.close().await;
}

#[tokio::test]
async fn fusion_single_flip_restores_the_same_pending_sidekick() {
    let upstream = MockServer::builder().start().await;
    let lead_calls = AtomicUsize::new(0);
    let side_calls = Arc::new(AtomicUsize::new(0));
    let side_calls_for_router = side_calls.clone();
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return if side_calls_for_router.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(503).set_body_string("temporary sidekick outage")
            } else {
                sidekick_yield_call("RESUMED_SIDEKICK")
            };
        }
        if lead_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return tool("handoff", "sidekick", json!({"message":"PERSIST_TASK"}));
        }
        let messages = body["messages"].to_string();
        assert_eq!(
            messages.matches("RESUMED_SIDEKICK").count(),
            1,
            "{messages}"
        );
        text_response("LEAD_AFTER_FLIP")
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    suspension::fusion_failure(&h, &parent, 503).await;

    h.client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "test/gpt-test".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    h.client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "fusion".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        suspension::retry_parent(&h, &parent).await.message.text(),
        "LEAD_AFTER_FLIP"
    );
    assert_eq!(side_calls.load(Ordering::SeqCst), 2);
    h.close().await;
}

#[tokio::test]
async fn single_model_history_becomes_lead_context_when_fusion_is_enabled() {
    let upstream = MockServer::builder().start().await;
    let lead_calls = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return sidekick_yield_call("SIDEKICK_REPORT");
        }
        match lead_calls.fetch_add(1, Ordering::SeqCst) {
            0 => text_response("SINGLE_CONTEXT"),
            1 => tool("handoff", "sidekick", json!({"message":"CHECK_SINGLE"})),
            _ => {
                let messages = body["messages"].to_string();
                assert!(messages.contains("SINGLE_CONTEXT"), "{messages}");
                assert!(messages.contains("SIDEKICK_REPORT"), "{messages}");
                text_response("FUSION_REVIEW")
            }
        }
    })
    .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test",
        "test/gpt-test",
        concat!(
            "[providers.test.models.gpt-cheap]\n",
            "context_window=1000000\nmax_output_tokens=4096\n",
            "[models.fusion]\nlead='test/gpt-test'\nsidekick='test/gpt-cheap'\n",
        ),
    )
    .await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(
        h.prompt(&parent, "先完成单模型工作").await.message.text(),
        "SINGLE_CONTEXT"
    );
    h.client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "fusion".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    assert_eq!(
        h.prompt(&parent, "再委派验证").await.message.text(),
        "FUSION_REVIEW"
    );
    h.close().await;
}

#[tokio::test]
async fn fusion_parallel_failure_stops_the_other_request_and_resumes_once() {
    for lead_fails in [false, true] {
        let upstream = MockServer::builder().start().await;
        let lead = AtomicUsize::new(0);
        let recovered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ready = recovered.clone();
        mount_router(&upstream, move |body| {
            let partner = body["model"] == "gpt-cheap";
            if !partner && lead.fetch_add(1, Ordering::SeqCst) == 0 {
                return tool("a", "sidekick", json!({"message":"PARALLEL_TASK","block":false}));
            }
            if ready.load(Ordering::SeqCst) {
                if partner { return sidekick_yield_call("PARALLEL_REPORT"); }
                let messages = body["messages"].to_string();
                assert!(!messages.contains("PRIVATE_FAILURE") && !messages.contains("STALE"));
                assert_eq!(messages.matches("PARALLEL_REPORT").count(), 1);
                return text_response("REVIEWED");
            }
            if partner == lead_fails {
                return text_response("STALE").set_delay(Duration::from_secs(8));
            }
            ResponseTemplate::new(200).set_body_raw(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"STALE\"}}]}\n\ndata: {\"error\":{\"message\":\"PRIVATE_FAILURE\"}}\n\n",
                "text/event-stream",
            ).set_delay(Duration::from_millis(150))
        }).await;
        let h = fusion_harness(&upstream).await;
        let id = h.session(moc_protocol::SessionEngine::Standard).await;
        let failure = tokio::time::timeout(
            Duration::from_secs(4),
            h.client.call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![InputPart::Text {
                    text: "并行验证".into(),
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
        .expect("必须及时打断另一个请求")
        .unwrap_err();
        assert!(failure.to_string().contains("PRIVATE_FAILURE"), "{failure}");
        let selector = if lead_fails {
            "test/gpt-test:low"
        } else {
            "test/gpt-cheap:low"
        };
        assert!(failure.to_string().contains(selector), "{failure}");
        let entries = h.load(&id).await.entries;
        assert_eq!(
            entries.last().unwrap().failure.unwrap().phase,
            moc_protocol::methods::FailurePhase::Stream
        );
        assert_eq!(
            h.updates
                .lock()
                .iter()
                .filter(|u| matches!(u, SessionUpdate::Error { .. }))
                .count(),
            1
        );
        let usage = h
            .client
            .call::<SessionUsage>(SessionUsageParams {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(usage.total.calls, 3);
        assert_eq!(usage.total.failed_calls, 1);
        for row in &usage.models {
            assert_eq!(
                row.failed_calls,
                u64::from(row.model == selector),
                "{row:?}"
            );
            assert_eq!(row.unknown_calls, 0);
        }
        recovered.store(true, Ordering::SeqCst);
        assert_eq!(
            suspension::retry_parent(&h, &id).await.message.text(),
            "REVIEWED"
        );
        h.close().await;
    }
}

#[tokio::test]
async fn fusion_ask_leaves_handoff_paused_and_task_failure_reaches_review() {
    let upstream = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        let messages = body["messages"].to_string();
        assert!(!messages.contains("PRIVATE_API_ERROR") && !messages.contains("retry will resume"));
        match calls.fetch_add(1, Ordering::SeqCst) {
            0 => tool("handoff", "sidekick", json!({"message":"CHECK_TESTS"})),
            1 => ResponseTemplate::new(401).set_body_string("PRIVATE_API_ERROR"),
            2 => {
                assert_eq!(body["model"], "gpt-test");
                text_response("READ_ONLY")
            }
            3 => {
                assert_eq!(body["model"], "gpt-cheap");
                assert_eq!(messages.matches("CHECK_TESTS").count(), 1);
                tool(
                    "report",
                    "yield",
                    json!({
                        "report": "TESTS_FAILED",
                        "result": {
                            "status": "blocked", "changes": [],
                            "verification": [{"command": "cargo test", "outcome": "failed"}],
                            "open_issues": ["assertion failed"]
                        }
                    }),
                )
            }
            4 => {
                assert_eq!(body["model"], "gpt-test");
                assert!(messages.contains("TESTS_FAILED") && messages.contains("assertion failed"));
                text_response("REVIEWED")
            }
            _ => panic!("意外的重复调用"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    suspension::fusion_failure(&h, &id, 401).await;
    let reply = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "只读确认".into(),
            }],
            mode: Some(moc_protocol::PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    assert_eq!(reply.message.text(), "READ_ONLY");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 3);
    assert_eq!(
        suspension::retry_parent(&h, &id).await.message.text(),
        "REVIEWED"
    );
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams { session_id: id })
        .await
        .unwrap();
    assert_eq!((usage.total.calls, usage.total.failed_calls), (5, 1));
    h.close().await;
}

#[tokio::test]
async fn fusion_plan_denies_handoff_and_goal_stops_on_partner_failure() {
    use moc_protocol::methods::{
        GoalAction, SessionGoal, SessionGoalParams, SessionPlanMode, SessionPlanModeParams,
    };
    let upstream = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            assert!(body["messages"].to_string().contains("GOAL_TASK"));
            return ResponseTemplate::new(401);
        }
        match calls.fetch_add(1, Ordering::SeqCst) {
            0 => tool("plan", "sidekick", json!({"message":"PLAN_TASK"})),
            1 => text_response("PLAN_ONLY"),
            2 => tool("goal", "sidekick", json!({"message":"GOAL_TASK"})),
            _ => panic!("目标不应在上游失败后自动续跑"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let id = h.session_plan(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "只规划").await.message.text(), "PLAN_ONLY");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    h.client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: id.clone(),
            active: false,
        })
        .await
        .unwrap();
    h.client
        .call::<SessionGoal>(SessionGoalParams {
            session_id: id.clone(),
            action: GoalAction::Create {
                objective: "实施并验收".into(),
            },
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = h.load(&id).await;
            let goal = snapshot.goal.unwrap();
            if goal.rounds_started > 0 && !goal.armed {
                assert_eq!(goal.rounds_started, 1);
                assert_eq!(
                    snapshot
                        .entries
                        .last()
                        .unwrap()
                        .failure
                        .unwrap()
                        .http_status,
                    Some(401)
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("搭档故障后目标必须停止续跑");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 4);
    h.close().await;
}

#[tokio::test]
async fn fusion_rewind_and_redo_follow_the_retained_handoffs() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            let text = body["messages"].to_string();
            if text.contains("BRANCH_C") {
                assert!(
                    text.contains("FIRST_A") && !text.contains("REMOVED_B"),
                    "{text}"
                );
            }
            return sidekick_yield_call("OK");
        }
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool("a", "sidekick", json!({"message":"FIRST_A"})),
            2 => tool("b", "sidekick", json!({"message":"REMOVED_B"})),
            4 => tool("c", "sidekick", json!({"message":"BRANCH_C"})),
            _ => text_response("REVIEWED"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let session_id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.prompt(&session_id, "第一轮").await;
    h.prompt(&session_id, "第二轮").await;
    let history = h.load(&session_id).await;
    let entry_id = history
        .entries
        .iter()
        .find(|row| row.message.text() == "第二轮")
        .unwrap()
        .id
        .clone();
    let tip = history.entries.last().unwrap().id.clone();
    let calls = || async {
        let usage = h
            .client
            .call::<SessionUsage>(SessionUsageParams {
                session_id: session_id.clone(),
            })
            .await
            .unwrap();
        usage
            .models
            .iter()
            .find(|m| m.source == UsageSource::Sidekick)
            .unwrap()
            .calls
    };
    let rewind = || {
        h.client.call::<SessionRewind>(SessionRewindParams {
            session_id: session_id.clone(),
            entry_id: entry_id.clone(),
            max_entries: None,
            omit_auxiliary: false,
        })
    };
    rewind().await.unwrap();
    assert_eq!(calls().await, 1);
    h.client
        .call::<SessionRedo>(SessionRedoParams {
            session_id: session_id.clone(),
            entry_id: tip,
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap();
    assert_eq!(calls().await, 2);
    rewind().await.unwrap();
    h.prompt(&session_id, "改走另一条分支").await;
    assert_eq!(calls().await, 2);
    h.close().await;
}

#[tokio::test]
async fn fusion_handoff_changes_survive_reload_but_do_not_leak_into_the_next_report() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    let side = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return match side.fetch_add(1, Ordering::SeqCst) {
                0 => tool(
                    "edit1",
                    "write",
                    json!({"path":"first.txt","content":"first\n"}),
                ),
                1 => sidekick_yield_call("FIRST_REPORT"),
                _ => sidekick_yield_call("SECOND_REPORT"),
            };
        }
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool("first", "sidekick", json!({"message":"Create first.txt"})),
            2 => tool(
                "next",
                "sidekick",
                json!({"message":"Only inspect the change"}),
            ),
            _ => text_response("OK"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    h.prompt(&parent, "实现").await;
    let handoff = |entries: &[moc_protocol::TranscriptEntry], id: &str| {
        let result = entries
            .iter()
            .flat_map(|e| e.message.tool_results())
            .find(|r| r.tool_call_id == id)
            .unwrap();
        serde_json::from_str::<Value>(&result.content).unwrap()
    };
    let first = handoff(&h.load(&parent).await.entries, "first");
    let child = first["agent_id"].as_str().unwrap().to_owned();
    assert!(
        first["report"]
            .as_str()
            .unwrap()
            .contains("first.txt +1,-0")
    );
    let h = h.restart().await;
    support::attach_control(&h.client, &parent).await;
    let restored = wait_children(&h, &parent, Some(vec![child]), Some(1)).await;
    let restored_report = restored.agents[0].message.as_ref().unwrap().text();
    h.prompt(&parent, "只检查").await;
    let next = handoff(&h.load(&parent).await.entries, "next");
    assert_eq!(first["agent_id"], next["agent_id"]);
    let requests = upstream.received_requests().await.unwrap();
    let contracts: Vec<Value> = requests
        .iter()
        .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap())
        .filter(|body| body["model"] == "gpt-cheap")
        .map(|body| {
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["function"]["name"] == "yield")
                .unwrap()["function"]["parameters"]
                .clone()
        })
        .collect();
    assert!(contracts.len() >= 3);
    assert!(contracts.iter().all(|contract| contract == &contracts[0]));
    assert_eq!(contracts[0]["required"], json!(["report", "result"]));
    assert_eq!(
        contracts[0]["properties"]["result"]["properties"]["status"]["type"],
        "string"
    );
    assert_eq!(
        next["report"], "SECOND_REPORT",
        "只读交接不能把上一轮的写入报为新改动"
    );
    assert_eq!(
        first["report"], restored_report,
        "冷恢复不能丢失已记录的文件变更"
    );
    h.close().await;
}

#[tokio::test]
async fn fusion_background_requires_review_without_streaming_an_unverified_answer() {
    let upstream = MockServer::builder().start().await;
    let lead = Arc::new(AtomicUsize::new(0));
    let calls = lead.clone();
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return tool(
                "report",
                "yield",
                json!({
                    "report":"CHECK_RESULT",
                    "result":{"status":"partial","changes":[],"verification":[
                        {"command":"cargo test","outcome":"failed"}],"open_issues":["CHECK_FAILED"]}
                }),
            )
            .set_delay(Duration::from_millis(250));
        }
        let messages = body["messages"].to_string();
        match calls.fetch_add(1, Ordering::SeqCst) {
            0 => tool(
                "delegate",
                "sidekick",
                json!({"message":"Run checks","block":false}),
            ),
            1 if !messages.contains("CHECK_RESULT") => text_response("PREMATURE_SUCCESS"),
            _ => {
                assert_eq!(messages.matches("CHECK_RESULT").count(), 1);
                assert!(messages.contains("CHECK_FAILED") && messages.contains("partial"));
                assert!(!messages.contains("PREMATURE_SUCCESS"));
                text_response("REVIEWED_FAILURE")
            }
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let answer = h.prompt(&parent, "验证后再答复").await;
    assert_eq!(answer.message.text(), "REVIEWED_FAILURE");
    let entries = h.load(&parent).await.entries;
    assert!(
        entries.iter().any(|entry| {
            entry.agent_result.as_ref().is_some_and(|meta| {
                meta.status == AgentStatus::Completed
                    && meta.sidekick_status.as_deref() == Some("partial")
            })
        }),
        "后台运行正常结束时也要向用户保留任务未通过的结论"
    );
    let requests = lead.load(Ordering::SeqCst);
    assert!((2..=3).contains(&requests), "收齐后只复核一次");
    assert!(!h.updates.lock().iter().any(|event| matches!(event,
        SessionUpdate::AssistantDelta { delta: AssistantDelta::Text { delta }, .. }
        if delta.contains("PREMATURE_SUCCESS"))));
    assert!(
        !entries
            .iter()
            .any(|e| e.message.text().contains("PREMATURE_SUCCESS"))
    );
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams { session_id: parent })
        .await
        .unwrap();
    assert_eq!(
        usage.total.calls,
        requests as u64 + 1,
        "候选答复仍要如实计费"
    );
    h.close().await;
}

#[tokio::test]
async fn fusion_explicit_wait_collects_the_report_once_without_extra_review() {
    let upstream = MockServer::builder().start().await;
    let leads = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&leads);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return sidekick_yield_call("EXPLICIT_REPORT");
        }
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return ResponseTemplate::new(200).set_body_raw(
                support::tool_stream(vec![
                    (
                        "delegate",
                        "sidekick",
                        json!({"message":"Inspect the change", "block":false}),
                    ),
                    ("collect", "wait_agent", json!({})),
                ]),
                "text/event-stream",
            );
        }
        let messages = body["messages"].to_string();
        assert_eq!(messages.matches("EXPLICIT_REPORT").count(), 1);
        assert!(!messages.contains("Sidekick report collected"));
        text_response("REVIEWED")
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let result = h.prompt(&parent, "检查并收回").await;
    assert_eq!(result.message.text(), "REVIEWED");
    assert_eq!(leads.load(Ordering::SeqCst), 2);
    h.close().await;
}

/// 原始协议仍能审计交接；日常界面只收到一个连续工具流。两侧故意使用相同调用 ID。
#[tokio::test]
async fn unified_display_preserves_operations_without_exposing_the_handoff() {
    use moc_protocol::{ClientBuilder, ClientInfo, methods::*, transport};
    assert!(support::require_moc_bin("Fusion 混合工具投影"));

    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    let side = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return match side.fetch_add(1, Ordering::SeqCst) {
                0 => tool("same", "write", json!({"path":"new.txt","content":"made\n"})),
                1 => tool("check", "bash", json!({"command":"echo MOC_ACTION_OK","description":"核对命令输出"})),
                _ => sidekick_yield_call("PRIVATE_REPORT"),
            };
        }
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool("dispatch", "sidekick", json!({"message":"PRIVATE_TASK","block":false})),
            1 => tool("same", "read", json!({"path":"absent.txt"})),
            2 => tool("collect", "wait_agent", json!({})),
            3 => tool("mixed", "execute", json!({
                "description":"PRIVATE_WRAPPER",
                "code":"const roster = await tools.list_agents({}); await tools.read({path:'new.txt'}); return roster.content;"
            })),
            _ => text_response("已核对"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(SessionEngine::Standard).await;
    let connect = |h: &Harness, frontend: &str| {
        let (server_side, client_side) = transport::duplex(65536);
        let connection = h.server.spawn(server_side);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let builder = ClientBuilder::new(ClientInfo {
            name: "展示验收".into(),
            version: "1".into(),
            frontend: frontend.into(),
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
            let _ = tx.send(params);
            std::future::ready(())
        });
        async move {
            (
                builder.connect(client_side).await.unwrap().0,
                connection,
                rx,
            )
        }
    };
    let (ui, connection, mut updates) = connect(&h, "webui").await;
    let mut seq = support::attach_control(&ui, &parent).await.seq;
    h.prompt(&parent, "修改并验证").await;
    let mut calls = std::collections::BTreeMap::new();
    let mut command = None;
    loop {
        let event = tokio::time::timeout(Duration::from_secs(3), updates.recv())
            .await
            .unwrap()
            .unwrap();
        seq += 1;
        assert_eq!(event.seq, seq, "过滤内部事件不能导致订阅跳号");
        let update = &event.update;
        let raw = serde_json::to_string(update).unwrap();
        assert!(
            !raw.contains("PRIVATE_") && !raw.contains("sidekick") && !raw.contains("wait_agent"),
            "{raw}"
        );
        match update {
            SessionUpdate::AgentStarted { .. }
            | SessionUpdate::AgentStatusChanged { .. }
            | SessionUpdate::AgentResult { .. }
            | SessionUpdate::FusionWait { .. } => panic!("{raw}"),
            SessionUpdate::ToolStarted {
                tool_call_id, name, ..
            } => {
                assert!(
                    calls
                        .insert(tool_call_id.clone(), (name.clone(), None))
                        .is_none()
                );
            }
            SessionUpdate::ToolFinished {
                tool_call_id,
                status,
                result,
                diff,
                ..
            } => {
                assert_eq!(tool_call_id, &result.tool_call_id);
                let (name, end) = calls.get_mut(tool_call_id).unwrap();
                assert!(end.replace(*status).is_none());
                assert_eq!(diff.is_some(), name == "write");
            }
            SessionUpdate::JobFinished { job } => command = Some(job.clone()),
            SessionUpdate::PromptFinished { .. } => break,
            _ => {}
        }
    }
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(
        calls
            .values()
            .any(|(name, status)| name == "read" && *status == Some(ToolStatus::Error))
    );
    assert!(
        calls
            .values()
            .any(|(name, status)| name == "write" && *status == Some(ToolStatus::Completed))
    );
    assert!(
        calls
            .iter()
            .any(|(id, (name, status))| id.starts_with("mixed:")
                && name == "read"
                && *status == Some(ToolStatus::Completed)),
        "{calls:?}"
    );
    let job = command.expect("搭档命令应像普通命令一样出现在主会话");
    assert_eq!(
        calls[&job.tool_call_id],
        ("bash".to_owned(), Some(ToolStatus::Completed))
    );
    let jobs = ui
        .call::<JobList>(JobListParams {
            session_id: parent.clone(),
            tail_lines: None,
        })
        .await
        .unwrap();
    assert_eq!(jobs.jobs, std::slice::from_ref(&job));
    let log_params = ResourceReadParams {
        session_id: parent.clone(),
        uri: job.log_uri,
        max_bytes: None,
    };
    let log = ui.call::<ResourceRead>(log_params.clone()).await.unwrap();
    assert!(log.content.as_deref().unwrap().contains("MOC_ACTION_OK"));
    let preview = ui
        .call::<SessionLoadPage>(SessionLoadPageParams {
            session_id: parent.clone(),
            before_entry_id: None,
            max_entries: 32,
            max_message_bytes: None,
            full_messages: false,
            chat_preview: true,
            redo_page: None,
            plan_page: None,
        })
        .await
        .unwrap();
    let chat = preview.chat.unwrap();
    let changes = &chat.folded_work.values().next().unwrap().changes;
    assert_eq!(changes.len(), 1);
    let target = changes[0].target.clone();
    let export = ui
        .call::<SessionExport>(SessionExportParams {
            session_id: parent.clone(),
            path: None,
        })
        .await
        .unwrap()
        .content
        .unwrap();
    assert!(
        export.contains("new.txt") && export.contains("MOC_ACTION_OK"),
        "{export}"
    );
    assert!(
        !export.contains("PRIVATE_")
            && !export.contains("wait_agent")
            && !export.contains("sidekick"),
        "{export}"
    );
    ui.close().await;
    let _ = connection.wait().await;
    let h = h.restart().await;
    let (ui, connection, _) = connect(&h, "tui").await;
    let snap = ui
        .call::<SessionAttach>(SessionAttachParams {
            session_id: parent.clone(),
            mode: SessionAttachMode::Observe,
            include_history: true,
            fallback_observe: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: true,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap();
    let SessionAttachSnapshotPayload::Inline { snapshot } = snap.snapshot else {
        panic!()
    };
    assert!(snapshot.agents.is_empty());
    assert!(
        ui.call::<AgentList>(AgentListParams {
            session_id: parent.clone()
        })
        .await
        .unwrap()
        .agents
        .is_empty()
    );
    assert_eq!(
        ui.call::<ResourceRead>(log_params).await.unwrap().content,
        log.content
    );
    let page = snapshot.history.unwrap();
    assert!(
        page.child_calls.is_empty(),
        "去掉交接包装后不能同时保留同一个子调用"
    );
    for entry in &page.entries {
        if let Some(tool) = &entry.tool {
            assert_eq!(
                entry.message.tool_results().next().unwrap().tool_call_id,
                tool.tool_call_id
            );
        }
    }
    let raw = serde_json::to_string(&page.entries).unwrap();
    assert!(
        !raw.contains("PRIVATE_") && !raw.contains("wait_agent") && !raw.contains("\"sidekick\""),
        "{raw}"
    );
    let restored: std::collections::BTreeMap<_, _> = page
        .entries
        .iter()
        .filter_map(|e| e.tool.as_ref())
        .map(|tool| (tool.tool_call_id.clone(), Some(tool.status)))
        .collect();
    assert_eq!(
        restored,
        calls.into_iter().map(|(id, (_, end))| (id, end)).collect()
    );
    assert_eq!(
        page.entries
            .iter()
            .filter(|e| e.tool.as_ref().is_some_and(|tool| tool.diff.is_some()))
            .count(),
        1
    );
    let SessionHistoryResult::View { payload } = ui
        .call::<SessionHistory>(SessionHistoryParams::View {
            session_id: parent.clone(),
            target,
        })
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(
        matches!(*payload, HistoryView::Diff { diff: Some(_) }),
        "重启后原有补丁定位符仍能打开"
    );
    assert_eq!(
        h.load(&parent)
            .await
            .entries
            .iter()
            .flat_map(|e| e.message.tool_calls())
            .filter(|c| c.name == "sidekick")
            .count(),
        1,
        "内部历史不受投影影响"
    );
    ui.close().await;
    let _ = connection.wait().await;
    h.close().await;
}

#[tokio::test]
async fn fusion_second_async_handoff_registers_fresh_id_and_waits() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    let side = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return match side.fetch_add(1, Ordering::SeqCst) {
                0 => sidekick_yield_call("FIRST_DONE"),
                _ => sidekick_yield_call("SECOND_DONE").set_delay(Duration::from_millis(80)),
            };
        }
        let messages = body["messages"].to_string();
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool("h1", "sidekick", json!({"message":"FIRST", "block": true})),
            1 => {
                assert!(messages.contains("FIRST_DONE"), "{messages}");
                text_response("TURN1")
            }
            2 => tool(
                "h2",
                "sidekick",
                json!({"message":"SECOND", "block": false}),
            ),
            3 => {
                if messages.contains("SECOND_DONE") {
                    text_response("SECOND_REVIEWED")
                } else {
                    text_response("PARALLEL_DRAFT")
                }
            }
            4 => {
                assert!(
                    messages.contains("SECOND_DONE"),
                    "第二次异步交接必须经 before_request 等到报告后才交付: {messages}"
                );
                text_response("SECOND_REVIEWED")
            }
            n => panic!("意外的 Lead 请求 #{n}"),
        }
    })
    .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "fusion",
        "fusion",
        "[providers.test.models.gpt-cheap]\ncontext_window=1000000\nmax_output_tokens=4096\n\
         [models.fusion]\nlead='test/gpt-test'\nsidekick='test/gpt-cheap'\n\
         [session]\ncompress=false\n",
    )
    .await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(h.prompt(&parent, "第一轮").await.message.text(), "TURN1");
    assert_eq!(
        h.prompt(&parent, "第二轮").await.message.text(),
        "SECOND_REVIEWED"
    );
    let attached = support::attach_control(&h.client, &parent).await;
    let snap = match attached.snapshot {
        moc_protocol::methods::SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("预期内联快照"),
    };
    assert!(!snap.fusion_pending);
    // 直接核对持久化日志：两次交接必须生成不同的 handoff_id，且终态均为 collected。
    let mut handoff_ids = Vec::new();
    let mut stack = vec![h.root.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(&parent) && n.ends_with(".jsonl"))
            {
                let text = std::fs::read_to_string(&path).unwrap();
                for line in text.lines() {
                    if let Ok(value) = serde_json::from_str::<Value>(line)
                        && value["type"] == "fusion_handoff"
                        && value["state"] == "running"
                        && let Some(id) = value["handoff_id"].as_str()
                    {
                        handoff_ids.push(id.to_owned());
                    }
                }
            }
        }
    }
    assert_eq!(handoff_ids.len(), 2, "{handoff_ids:?}");
    assert_ne!(handoff_ids[0], handoff_ids[1]);
    h.close().await;
}

#[tokio::test]
async fn fusion_wait_agent_switch_to_single_retry_takes_over_cleanly() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return ResponseTemplate::new(401).set_body_string("auth_error");
        }
        let messages = body["messages"].to_string();
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool(
                "h1",
                "sidekick",
                json!({"message":"ASYNC_TASK", "block": false}),
            ),
            1 => tool("w1", "wait_agent", json!({})),
            2 => text_response("ASK_OK"),
            3 => {
                assert!(
                    messages.contains("<fusion-handoff")
                        && messages.contains("state=\\\"taken_over\\\"")
                        && messages.contains("ASYNC_TASK"),
                    "{messages}"
                );
                assert!(!messages.contains("retry will resume"));
                text_response("TAKEOVER_OK")
            }
            n => panic!("意外的 Lead 请求 #{n}"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: parent.clone(),
            input: vec![InputPart::Text {
                text: "异步委派并等待".into(),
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
        .unwrap_err();
    assert!(error.to_string().contains("401"), "{error}");
    h.client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "test/gpt-test".into(),
            overflow: SessionModelOverflowAction::Switch,
        })
        .await
        .unwrap();
    // 切换后执行只读 /ask 不得触发接管。
    let ask = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: parent.clone(),
            input: vec![InputPart::Text {
                text: "只读问题".into(),
            }],
            mode: Some(moc_protocol::PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    assert_eq!(ask.message.text(), "ASK_OK");
    let mid = support::attach_control(&h.client, &parent).await;
    let mid_snap = match mid.snapshot {
        moc_protocol::methods::SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("预期内联快照"),
    };
    assert!(
        mid_snap.fusion_pending,
        "/ask 不得接管并清掉 fusion_pending"
    );
    // /retry 在单模型下不得死锁重放 wait_agent，应直接接管并停掉搭档。
    assert_eq!(
        suspension::retry_parent(&h, &parent).await.message.text(),
        "TAKEOVER_OK"
    );
    let loaded = h.load(&parent).await;
    for entry in &loaded.entries {
        if let Some(tool) = &entry.tool {
            assert_ne!(
                tool.status,
                moc_protocol::methods::ToolStatus::Error,
                "{entry:?}"
            );
        }
    }
    let agents = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: parent.clone(),
        })
        .await
        .unwrap()
        .agents;
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].status, AgentStatus::Stopped);
    let after = support::attach_control(&h.client, &parent).await;
    let after_snap = match after.snapshot {
        moc_protocol::methods::SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("预期内联快照"),
    };
    assert!(!after_snap.fusion_pending);
    h.close().await;
}

#[tokio::test]
async fn fusion_rewind_past_turn_one_and_redo_preserves_sidekick_history() {
    let upstream = MockServer::builder().start().await;
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return sidekick_yield_call("REPORT_ONE");
        }
        match lead.fetch_add(1, Ordering::SeqCst) {
            0 => tool(
                "h1",
                "sidekick",
                json!({"message":"HANDOFF_ONE", "block": true}),
            ),
            _ => text_response("TURN_ONE_DONE"),
        }
    })
    .await;
    let h = fusion_harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(
        h.prompt(&parent, "第一轮").await.message.text(),
        "TURN_ONE_DONE"
    );
    let sk_id = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: parent.clone(),
        })
        .await
        .unwrap()
        .agents[0]
        .id
        .clone();
    let sk_len_before = h.load(&sk_id).await.entries.len();
    let loaded = h.load(&parent).await;
    let user_1_id = loaded
        .entries
        .iter()
        .find(|e| e.message.role == Role::User && e.message.text() == "第一轮")
        .unwrap()
        .id
        .clone();
    let last_id = loaded.entries.last().unwrap().id.clone();

    // 回退到第一轮用户消息（孤立搭档）不得把搭档截成空头。
    h.client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: parent.clone(),
            entry_id: user_1_id,
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap();
    assert_eq!(h.load(&sk_id).await.entries.len(), sk_len_before);

    // 前滚恢复第一轮后，搭档仍保留完整历史。
    h.client
        .call::<SessionRedo>(SessionRedoParams {
            session_id: parent.clone(),
            entry_id: last_id,
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap();
    let sk_after = h.load(&sk_id).await;
    assert_eq!(sk_after.entries.len(), sk_len_before);
    let raw = serde_json::to_string(&sk_after.entries).unwrap();
    assert!(
        raw.contains("HANDOFF_ONE") && raw.contains("REPORT_ONE"),
        "{raw}"
    );
    h.close().await;
}

#[tokio::test]
async fn fusion_switch_to_single_overflow_counts_handoff_context() {
    let upstream = MockServer::builder().start().await;
    let big_task: String = (0..260).map(|i| format!("evidence_{i:03} ")).collect();
    let task_for_router = big_task.clone();
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return ResponseTemplate::new(401).set_body_string("auth_error");
        }
        tool("h1", "sidekick", json!({"message": task_for_router}))
    })
    .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "fusion",
        "fusion",
        "[providers.test.models.gpt-cheap]\ncontext_window=1000000\nmax_output_tokens=4096\n\
         [providers.test.models.gpt-small]\ncontext_window=2048\nmax_output_tokens=256\n\
         [models.fusion]\nlead='test/gpt-test'\nsidekick='test/gpt-cheap'\n",
    )
    .await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let _ = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: parent.clone(),
            input: vec![InputPart::Text {
                text: "委派大任务".into(),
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
        .unwrap_err();
    let baseline = h
        .client
        .call::<moc_protocol::methods::SessionContext>(
            moc_protocol::methods::SessionContextParams {
                session_id: parent.clone(),
            },
        )
        .await
        .unwrap()
        .total_tokens;
    let switched = h
        .client
        .call::<SessionSetModel>(SessionSetModelParams {
            session_id: parent.clone(),
            selector: "test/gpt-small".into(),
            overflow: SessionModelOverflowAction::Ask,
        })
        .await
        .unwrap();
    let overflow = switched.overflow.expect("目标小窗口应报告溢出");
    // 3380 字节唯一词 assignment 注入 <fusion-handoff> 后，即使扣除切到单模型减少的
    // <fusion> 系统提示与 sidekick 工具 schema 开销（约 600 token），仍应明显高于基线。
    assert!(
        overflow.tokens >= baseline + 300,
        "overflow={} baseline={baseline}",
        overflow.tokens
    );
    h.close().await;
}
