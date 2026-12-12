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
