use super::*;
use moc_core::session::{
    entries::{Entry, TurnCommit},
    store::SessionStore,
};
use moc_protocol::{SessionEngine, SessionRetry, SessionRetryParams};

/// 在已关闭的原实例日志上截取真实提交前缀，不修改用来验证的请求。
pub(super) async fn cut_before(h: &Harness, id: &str, cut: impl Fn(&Entry) -> bool) {
    let store = SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(id).await.unwrap().unwrap();
    let entries = store.read_entries(&paths).await.unwrap();
    let end = entries.iter().position(cut).expect("预期提交点存在");
    store
        .open(&paths)
        .await
        .unwrap()
        .rewrite(&entries[..end])
        .await
        .unwrap();
}

#[tokio::test]
async fn child_outbox_repairs_only_missing_commits_and_does_not_restart_parent() {
    for plain in [false, true] {
        for (seal, receipt) in [(false, false), (true, false), (true, true)] {
            let upstream = MockServer::builder().start().await;
            mount_router(&upstream, move |body| {
                if is_subagent_request(body) {
                    if plain && body.to_string().contains("ASK_WORK") {
                        text_response("FINAL_ONLY")
                    } else {
                        yield_call("yield", if plain { "PREVIOUS" } else { "FINAL_ONLY" })
                    }
                } else {
                    text_response("PARENT_STOP")
                }
            })
            .await;
            let h = harness(&upstream).await;
            let parent = h.session(SessionEngine::Standard).await;
            h.prompt(&parent, "START").await;
            let child = spawn_child(&h, &parent, "WORK").await;
            wait_children(&h, &parent, None, Some(5)).await;
            if plain {
                h.client
                    .call::<SessionPrompt>(PromptParams {
                        session_id: child.clone(),
                        input: vec![InputPart::Text {
                            text: "ASK_WORK".into(),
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
            }
            let count = 2 + usize::from(plain);
            let history = transcript_entries(&h, &child).await;
            let final_key = history
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    Entry::AgentDelivery {
                        acknowledged: true,
                        candidate,
                        ..
                    } => Some(candidate),
                    _ => None,
                })
                .unwrap();
            let h = h.restart().await;
            cut_before(&h, &child, |entry| match entry {
                Entry::AgentDelivery {
                    acknowledged,
                    candidate,
                    ..
                } => *acknowledged == seal && candidate == final_key,
                Entry::AgentYield { .. } => !plain && !seal,
                _ => false,
            })
            .await;
            if !receipt {
                cut_before(&h, &parent, |entry| matches!(entry, Entry::Message { agent_result: Some(_), message, .. } if message.text() == "FINAL_ONLY")).await;
            }
            support::attach_control(&h.client, &parent).await;
            let reports: Vec<_> = h
                .load(&parent)
                .await
                .entries
                .into_iter()
                .filter(|e| e.agent_result.is_some())
                .map(|e| e.message.text())
                .collect();
            assert_eq!(reports.len(), count - 1);
            assert_eq!(reports.last().unwrap(), "FINAL_ONLY");
            assert!(
                h.client
                    .call::<SessionRetry>(SessionRetryParams {
                        session_id: parent.clone()
                    })
                    .await
                    .is_err()
            );
            assert_eq!(upstream.received_requests().await.unwrap().len(), count);
            let entries = transcript_entries(&h, &child).await;
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| matches!(e, Entry::AgentYield { .. }))
                    .count(),
                1
            );
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| matches!(
                        e,
                        Entry::AgentDelivery {
                            acknowledged: true,
                            ..
                        }
                    ))
                    .count(),
                count - 1
            );
            h.prompt(&parent, "NEXT").await;
            let h = h.restart().await;
            support::attach_control(&h.client, &parent).await;
            h.prompt(&parent, "NEXT_AGAIN").await;
            let entries = transcript_entries(&h, &parent).await;
            assert_eq!(entries.iter().filter(|e| matches!(e, Entry::Message { turn: Some(turn), .. } if matches!(turn.as_ref(), TurnCommit::Notifications { .. }))).count(), 1);
            for request in &upstream.received_requests().await.unwrap()[count..] {
                let body: Value = request.body_json().unwrap();
                assert_eq!(
                    body["messages"].to_string().matches("FINAL_ONLY").count(),
                    1
                );
            }
            h.close().await;
        }
    }
}

/// 可写角色的只读追问失败后重启。另一实例持有父租约时，子回合仍能独立完成。
#[tokio::test]
async fn cold_ask_retry_retains_constraints_and_delivers_after_lease_release() {
    let upstream = MockServer::builder().start().await;
    let calls = AtomicUsize::new(0);
    mount_router(&upstream, move |_| {
        match calls.fetch_add(1, Ordering::SeqCst) {
            0 => yield_call("initial", "INITIAL"),
            1 => ResponseTemplate::new(402).set_body_string("余额不足"),
            _ => text_response("ASK_REPORT"),
        }
    })
    .await;
    let h = harness(&upstream).await;
    crate::plugin_flow::install_plugin(
        &h,
        "writer",
        r#"
        import { agents } from 'moc';
        agents.registerPreset({ name: 'writer', description: '可写角色',
          systemPrompt: 'Complete the assigned task.', tools: { allow: ['read', 'write', 'edit', 'yield'] } });
        export default {};
    "#,
    );
    let parent = h.session(SessionEngine::Standard).await;
    let child = h
        .client
        .call::<AgentSpawn>(AgentSpawnParams {
            session_id: parent.clone(),
            task: "FIRST".into(),
            title: None,
            role: "writer".into(),
        })
        .await
        .unwrap()
        .agent
        .id;
    assert!(wait_children(&h, &parent, None, Some(5)).await.settled);
    let _ = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: child.clone(),
            mode: Some(moc_protocol::PromptMode::Ask),
            input: vec![InputPart::Text {
                text: "PRIVATE_ASK".into(),
            }],
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: Some(2),
        })
        .await;
    assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    let h = h.restart().await;
    let other = moc_core::session::SessionTable::new(h.root.path().join("sessions"), true);
    let record = other.get(&parent).await.unwrap();
    other
        .ensure_write_lease(&parent, &record, "test")
        .await
        .unwrap();
    let is_report = |e: &Entry| matches!(e, Entry::Message { agent_result: Some(_), message, .. } if message.text() == "ASK_REPORT");
    // 父会话由另一个 Core 独占时，冷启动不能绕过父会话读取权限。
    let error = h
        .client
        .call::<SessionLoad>(SessionLoadParams {
            session_id: child.clone(),
            read_only: false,
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        Some(moc_protocol::RpcErrorCode::SessionLocked.code())
    );
    assert!(other.holds_write_lease(&parent));
    assert!(!transcript_entries(&h, &parent).await.iter().any(is_report));
    other.unload(&parent).await.unwrap();
    assert!(!other.holds_write_lease(&parent));
    support::attach_control(&h.client, &child).await;
    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: child.clone(),
        })
        .await
        .unwrap();
    assert_eq!(result.message.text(), "ASK_REPORT");
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert!(tool_names(&requests[0].body_json().unwrap()).contains(&"write"));
    for request in &requests[1..] {
        let body: Value = request.body_json().unwrap();
        assert_eq!(
            body["messages"].to_string().matches("PRIVATE_ASK").count(),
            1
        );
        assert!(
            tool_names(&body)
                .iter()
                .all(|tool| !matches!(*tool, "write" | "edit" | "yield"))
        );
    }
    support::attach_control(&h.client, &parent).await;
    assert_eq!(
        transcript_entries(&h, &parent)
            .await
            .iter()
            .filter(|e| is_report(e))
            .count(),
        1
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 3);
    h.close().await;
}
