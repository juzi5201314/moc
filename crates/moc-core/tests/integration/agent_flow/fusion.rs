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
