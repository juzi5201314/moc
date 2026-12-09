//! 上游挂起与恢复：验证真实提示、落盘、重放和父子通知链路。

use super::*;
use moc_protocol::FinishReason;
use moc_protocol::methods::{AgentRetry, AgentRetryParams, SessionRetry, SessionRetryParams};
use std::sync::atomic::AtomicBool;

fn suspended() -> FinishReason {
    FinishReason::Other("suspended".into())
}

async fn retry_parent(h: &Harness, id: &str) -> moc_protocol::methods::PromptResult {
    tokio::time::timeout(
        Duration::from_secs(10),
        h.client.call::<SessionRetry>(SessionRetryParams {
            session_id: id.into(),
        }),
    )
    .await
    .expect("恢复不能卡在挂起状态")
    .expect("主会话重试成功")
}

async fn agents(h: &Harness, id: &str) -> Vec<moc_protocol::methods::AgentInfo> {
    h.client
        .call::<AgentList>(AgentListParams {
            session_id: id.into(),
        })
        .await
        .unwrap()
        .agents
}

#[tokio::test]
async fn suspended_children_resume_in_place_with_wait_replay_after_restart() {
    for restart in [false, true] {
        let upstream = MockServer::builder().start().await;
        let recovered = Arc::new(AtomicBool::new(false));
        let ready = recovered.clone();
        let parent_calls = Arc::new(AtomicUsize::new(0));
        let calls = parent_calls.clone();
        mount_router(&upstream, move |body| {
            if is_subagent_request(body) {
                return if ready.load(Ordering::SeqCst) {
                    yield_call("yield", "CHILD_RESUMED")
                } else {
                    ResponseTemplate::new(503).set_body_string("服务暂不可用")
                };
            }
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![
                        (
                            "spawn",
                            "spawn_agent",
                            json!({"tasks":[
                                {"role":"explorer","task":"CHILD_ONE"},
                                {"role":"explorer","task":"CHILD_TWO"}
                            ]}),
                        ),
                        ("wait", "wait_agent", json!({})),
                        ("after_wait", "list_agents", json!({})),
                    ]),
                    "text/event-stream",
                );
            }
            let messages = body["messages"].to_string();
            assert!(
                !messages.contains("Suspended while waiting"),
                "挂起占位不能交给模型"
            );
            assert!(
                messages.contains("CHILD_RESUMED"),
                "恢复后原等待调用必须取得结果"
            );
            text_response("PARENT_RESUMED")
        })
        .await;
        let mut h = harness(&upstream).await;
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let first = h.prompt(&parent, "派发并等待").await;
        assert_eq!(first.finish_reason, suspended());
        assert_eq!(
            parent_calls.load(Ordering::SeqCst),
            1,
            "挂起后不再请求父模型"
        );
        let before = agents(&h, &parent).await;
        assert_eq!(before.len(), 2);
        assert!(before.iter().all(|a| a.status == AgentStatus::Suspended));
        assert!(
            h.load(&parent)
                .await
                .entries
                .iter()
                .all(|e| e.agent_result.is_none()),
            "挂起不产生失败交付"
        );
        if restart {
            h = h.restart().await;
            support::attach_control(&h.client, &parent).await;
            assert!(
                agents(&h, &parent)
                    .await
                    .iter()
                    .all(|a| a.status == AgentStatus::Suspended)
            );
        }
        recovered.store(true, Ordering::SeqCst);
        if !restart {
            // 父会话挂起后先单独恢复一个子代理：其异步结果不能挡住原 wait 的重放。
            h.client
                .call::<AgentRetry>(AgentRetryParams {
                    session_id: parent.clone(),
                    agent_id: before[0].id.clone(),
                })
                .await
                .unwrap();
            wait_children(&h, &parent, Some(vec![before[0].id.clone()]), Some(5)).await;
        }
        assert_eq!(
            retry_parent(&h, &parent).await.message.text(),
            "PARENT_RESUMED"
        );
        for child in &before {
            let result = wait_children(&h, &parent, Some(vec![child.id.clone()]), Some(5)).await;
            assert_eq!(result.agents[0].status, AgentStatus::Completed);
            let entries = h.load(&child.id).await.entries;
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| e.message.role == Role::User
                        && e.agent.is_none()
                        && e.reminder.is_none())
                    .count(),
                1,
                "重试不能追加委托消息"
            );
        }
        let after = agents(&h, &parent).await;
        assert_eq!(
            before
                .iter()
                .map(|a| &a.id)
                .collect::<std::collections::BTreeSet<_>>(),
            after
                .iter()
                .map(|a| &a.id)
                .collect::<std::collections::BTreeSet<_>>()
        );
        let entries = h.load(&parent).await.entries;
        for id in ["spawn", "wait", "after_wait"] {
            assert_eq!(
                entries
                    .iter()
                    .flat_map(|e| e.message.tool_results())
                    .filter(|r| r.tool_call_id == id)
                    .count(),
                1,
                "已执行调用不得重复，挂起占位必须替换：{id}"
            );
        }
        h.close().await;
    }
}

#[tokio::test]
async fn suspended_sidekick_resumes_wait_without_duplicate_handoff() {
    let upstream = MockServer::builder().start().await;
    let recovered = Arc::new(AtomicBool::new(false));
    let ready = recovered.clone();
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let calls = parent_calls.clone();
    mount_router(&upstream, move |body| {
        if body["model"] == "gpt-cheap" {
            return if ready.load(Ordering::SeqCst) {
                sidekick_yield_call("SIDEKICK_RESUMED")
            } else {
                ResponseTemplate::new(503)
            };
        }
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return ResponseTemplate::new(200).set_body_raw(
                support::tool_stream(vec![(
                    "handoff",
                    "sidekick",
                    json!({"message":"HANDOFF_ONCE"}),
                )]),
                "text/event-stream",
            );
        }
        assert!(body["messages"].to_string().contains("SIDEKICK_RESUMED"));
        text_response("LEAD_RESUMED")
    })
    .await;
    let h = Harness::with_roles(&upstream.uri(), "openai_chat", "fusion", "fusion",
        "[providers.test.models.gpt-cheap]\ncontext_window=1000000\nmax_output_tokens=4096\n[models.fusion]\nlead='test/gpt-test'\nsidekick='test/gpt-cheap'\n").await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(h.prompt(&parent, "委托").await.finish_reason, suspended());
    let child = agents(&h, &parent).await.remove(0);
    recovered.store(true, Ordering::SeqCst);
    assert_eq!(
        retry_parent(&h, &parent).await.message.text(),
        "LEAD_RESUMED"
    );
    assert_eq!(parent_calls.load(Ordering::SeqCst), 2);
    assert_eq!(agents(&h, &parent).await.len(), 1);
    assert_eq!(
        h.load(&child.id)
            .await
            .entries
            .iter()
            .filter(|e| e.message.role == Role::User && e.message.text().contains("HANDOFF_ONCE"))
            .count(),
        1
    );
    h.close().await;
}

#[tokio::test]
async fn failed_child_can_be_retried_by_parent_tool_and_rpc() {
    for through_tool in [false, true] {
        let upstream = MockServer::builder().start().await;
        let recovered = Arc::new(AtomicBool::new(false));
        let ready = recovered.clone();
        let child_id = Arc::new(Mutex::new(String::new()));
        let target = child_id.clone();
        let parent_calls = Arc::new(AtomicUsize::new(0));
        let calls = parent_calls.clone();
        mount_router(&upstream, move |body| {
            if is_subagent_request(body) {
                return if ready.load(Ordering::SeqCst) {
                    yield_call("yield", "PAID_RESUMED")
                } else {
                    ResponseTemplate::new(402).set_body_string("余额不足")
                };
            }
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![
                        (
                            "retry",
                            "retry_agent",
                            json!({"agent_id":target.lock().clone()}),
                        ),
                        (
                            "wait",
                            "wait_agent",
                            json!({"agent_ids":[target.lock().clone()]}),
                        ),
                    ]),
                    "text/event-stream",
                );
            }
            text_response("恢复完成")
        })
        .await;
        let h = harness(&upstream).await;
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let child = spawn_child(&h, &parent, "欠费任务").await;
        *child_id.lock() = child.clone();
        let failed = wait_children(&h, &parent, Some(vec![child.clone()]), Some(5)).await;
        assert_eq!(failed.agents[0].status, AgentStatus::Failed);
        assert!(h.load(&parent).await.entries.iter().any(|e| {
            e.agent_result
                .as_ref()
                .is_some_and(|r| r.status == AgentStatus::Failed)
        }));
        recovered.store(true, Ordering::SeqCst);
        if through_tool {
            h.prompt(&parent, "已充值，继续原子代理").await;
        } else {
            h.client
                .call::<AgentRetry>(AgentRetryParams {
                    session_id: parent.clone(),
                    agent_id: child.clone(),
                })
                .await
                .unwrap();
        }
        let result = wait_children(&h, &parent, Some(vec![child.clone()]), Some(5)).await;
        assert_eq!(result.agents[0].status, AgentStatus::Completed);
        assert_eq!(
            result.agents[0].message.as_ref().unwrap().text(),
            "PAID_RESUMED"
        );
        assert!(
            h.client
                .call::<AgentRetry>(AgentRetryParams {
                    session_id: parent,
                    agent_id: child
                })
                .await
                .is_err(),
            "已完成回合不得再次执行"
        );
        h.close().await;
    }
}

#[tokio::test]
async fn suspended_nested_execute_replays_host_results_after_restart() {
    assert!(support::require_moc_bin("嵌套挂起重放"));
    let upstream = MockServer::builder().start().await;
    let recovered = Arc::new(AtomicBool::new(false));
    let ready = recovered.clone();
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let calls = parent_calls.clone();
    mount_router(&upstream, move |body| {
        if is_subagent_request(body) {
            return if ready.load(Ordering::SeqCst) { yield_call("yield", "NESTED_RESUMED") }
                else { ResponseTemplate::new(503) };
        }
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return ResponseTemplate::new(200).set_body_raw(support::tool_stream(vec![
                ("execute_wait", "execute", json!({"description":"派发并等待子代理", "code":
                    "await state.store('count', 1); const spawned = await tools.spawn_agent({role:'explorer',task:'NESTED_CHILD'}); const child = JSON.parse(spawned.content).agents[0]; const result = await tools.wait_agent({agent_ids:[child.agent_id]}); await state.store('count', (await state.load('count')) + 1); return result;"
                })),
            ]), "text/event-stream");
        }
        assert!(body["messages"].to_string().contains("NESTED_RESUMED"), "嵌套执行未恢复：{:?}", body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").collect::<Vec<_>>());
        text_response("NESTED_PARENT_RESUMED")
    }).await;
    let h = harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(h.prompt(&parent, "开始").await.finish_reason, suspended());
    let before = agents(&h, &parent).await;
    assert_eq!(before.len(), 1);
    let h = h.restart().await;
    support::attach_control(&h.client, &parent).await;
    recovered.store(true, Ordering::SeqCst);
    assert_eq!(
        retry_parent(&h, &parent).await.message.text(),
        "NESTED_PARENT_RESUMED"
    );
    assert_eq!(agents(&h, &parent).await[0].id, before[0].id);
    let entries = transcript_entries(&h, &parent).await;
    assert_eq!(entries.iter().filter(|e| matches!(e, moc_core::session::entries::Entry::ChildTool { call, .. } if call.name == "spawn_agent")).count(), 1, "脚本重放不得重复派发");
    assert_eq!(
        entries
            .iter()
            .filter(|e| matches!(e, moc_core::session::entries::Entry::PtcState { .. }))
            .count(),
        2,
        "已提交状态变更不重放，脚本后半段继续执行"
    );
    h.close().await;
}

#[tokio::test]
async fn suspended_nested_delegation_resumes_entire_tree() {
    let upstream = MockServer::builder().start().await;
    let recovered = Arc::new(AtomicBool::new(false));
    let ready = recovered.clone();
    mount_router(&upstream, move |body| {
        let task = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .unwrap_or("");
        let tool_result = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        if task == "GRAND_TASK" {
            return if ready.load(Ordering::SeqCst) {
                yield_call("yield", "GRAND_DONE")
            } else {
                ResponseTemplate::new(503)
            };
        }
        if tool_result {
            return if is_subagent_request(body) {
                yield_call("yield", "CHILD_DONE")
            } else {
                text_response("TREE_DONE")
            };
        }
        let (task, role) = if is_subagent_request(body) {
            ("GRAND_TASK", "explorer")
        } else {
            ("CHILD_TASK", "delegator")
        };
        ResponseTemplate::new(200).set_body_raw(
            support::tool_stream(vec![
                ("spawn", "spawn_agent", json!({"task":task,"role":role})),
                ("wait", "wait_agent", json!({})),
            ]),
            "text/event-stream",
        )
    })
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "[agents]\nmax_depth=2\n").await;
    crate::plugin_flow::install_plugin(
        &h,
        "delegator",
        r#"
        import { agents } from 'moc';
        agents.registerPreset({name:'delegator', description:'委托角色', systemPrompt:'Complete the task.',
            tools:{allow:['spawn_agent','wait_agent','yield']}});
        export default {};
    "#,
    );
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(
        h.prompt(&parent, "ROOT_TASK").await.finish_reason,
        suspended()
    );
    let child = agents(&h, &parent).await.remove(0);
    let grand = agents(&h, &child.id).await.remove(0);
    assert_eq!(child.status, AgentStatus::Suspended);
    assert_eq!(grand.status, AgentStatus::Suspended);
    let h = h.restart().await;
    support::attach_control(&h.client, &parent).await;
    recovered.store(true, Ordering::SeqCst);
    assert_eq!(retry_parent(&h, &parent).await.message.text(), "TREE_DONE");
    assert_eq!(agents(&h, &parent).await[0].id, child.id);
    let grandchildren = agents(&h, &child.id).await;
    assert_eq!(grandchildren[0].id, grand.id);
    assert_eq!(grandchildren[0].status, AgentStatus::Completed);
    h.close().await;
}

#[tokio::test]
async fn parent_api_retry_resumes_only_suspended_children_after_restart() {
    use moc_protocol::methods::{AgentStop, AgentStopParams};
    let upstream = MockServer::builder().start().await;
    let recovered = Arc::new(AtomicBool::new(false));
    let ready = recovered.clone();
    mount_router(&upstream, move |body| {
        if !ready.load(Ordering::SeqCst) {
            return ResponseTemplate::new(if body.to_string().contains("PAYMENT_TASK") {
                402
            } else {
                503
            });
        }
        if is_subagent_request(body) {
            return yield_call("yield", "RESUMED");
        }
        assert!(
            body["messages"]
                .to_string()
                .contains("Resumed suspended subagents"),
            "主模型须知道原子代理已恢复"
        );
        text_response("ROOT_RESUMED")
    })
    .await;
    let h = harness(&upstream).await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    let active = spawn_child(&h, &parent, "RECOVER_TASK").await;
    let stopped = spawn_child(&h, &parent, "STOP_TASK").await;
    let failed = spawn_child(&h, &parent, "PAYMENT_TASK").await;
    for child in [&active, &stopped, &failed] {
        wait_children(&h, &parent, Some(vec![child.clone()]), Some(5)).await;
    }
    let result = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: parent.clone(),
            input: vec![InputPart::Text {
                text: "继续".into(),
            }],
            mode: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await;
    assert!(result.is_err(), "主模型也因上游故障停止");
    let h = h.restart().await;
    support::attach_control(&h.client, &parent).await;
    let stop = h
        .client
        .call::<AgentStop>(AgentStopParams {
            session_id: parent.clone(),
            agent_id: stopped.clone(),
            reason: None,
        })
        .await
        .unwrap();
    assert_eq!(stop.status, AgentStatus::Stopped);
    let h = h.restart().await;
    support::attach_control(&h.client, &parent).await;
    recovered.store(true, Ordering::SeqCst);
    assert_eq!(
        retry_parent(&h, &parent).await.message.text(),
        "ROOT_RESUMED"
    );
    assert_eq!(
        wait_children(&h, &parent, Some(vec![active]), Some(5))
            .await
            .agents[0]
            .status,
        AgentStatus::Completed
    );
    let listed = agents(&h, &parent).await;
    assert_eq!(
        listed.iter().find(|a| a.id == stopped).unwrap().status,
        AgentStatus::Stopped
    );
    assert_eq!(
        listed.iter().find(|a| a.id == failed).unwrap().status,
        AgentStatus::Failed
    );
    h.close().await;
}
