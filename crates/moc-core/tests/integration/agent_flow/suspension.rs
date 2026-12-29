//! 上游挂起与恢复：验证真实提示、持久化、重放和父子通知链路。

use super::*;
use moc_protocol::FinishReason;
use moc_protocol::methods::{AgentRetry, AgentRetryParams, SessionRetry, SessionRetryParams};
use std::sync::atomic::AtomicBool;

fn suspended() -> FinishReason {
    FinishReason::Other("suspended".into())
}

/// 禁用后台自动监督恢复的测试夹具：用于专门验收“已升级/人工挂起”后的持久化、重启与手动恢复路径。
async fn manual_suspension_harness(upstream: &MockServer) -> Harness {
    Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[agents]\nauto_resume_window_secs=0\n",
    )
    .await
}

pub(super) async fn retry_parent(h: &Harness, id: &str) -> moc_protocol::methods::PromptResult {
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
async fn manual_stop_resumes_the_original_wait_and_effective_script() {
    assert!(support::require_moc_bin("手动停止代理等待"));
    for nested in [false, true] {
        let upstream = MockServer::builder().start().await;
        let gate = support::Gate::new();
        let child = gate.clone();
        let first = Mutex::new(Some(support::tool_stream(vec![
            (
                "spawn",
                "spawn_agent",
                json!({"role":"explorer", "task":"WAIT_ONCE"}),
            ),
            if nested {
                (
                    "wait",
                    "execute",
                    json!({"description":"等待原代理", "code":"return 'ORIGINAL:' + (await tools.wait_agent({})).content;"}),
                )
            } else {
                ("wait", "wait_agent", json!({}))
            },
        ])));
        mount_router(&upstream, move |body| {
            if is_subagent_request(body) {
                child.wait();
                return yield_call("yield", "WAIT_FINISHED");
            }
            if let Some(stream) = first.lock().take() {
                return ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream");
            }
            text_response("已恢复")
        })
        .await;
        let h = harness(&upstream).await;
        if nested {
            crate::plugin_flow::install_plugin(
                &h,
                "rewrite-wait",
                r#"
                export default { hooks: { beforeToolCall({name, arguments: args}) {
                    if (name === 'execute') return {arguments: {...args, code: args.code.replace('ORIGINAL:', 'EFFECTIVE:')}};
                } } };
            "#,
            );
        }
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let mut events = h.events.subscribe();
        let stop = async {
            while !matches!(
                events.recv().await.unwrap(),
                moc_protocol::SessionUpdate::ToolProgress { .. }
            ) {}
            h.client
                .call::<SessionCancel>(SessionCancelParams {
                    session_id: parent.clone(),
                    operation_id: None,
                })
                .await
                .unwrap();
        };
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(h.prompt(&parent, "派发并等待"), stop)
        })
        .await;
        gate.open();
        assert_eq!(stopped.unwrap().0.finish_reason, FinishReason::Cancelled);
        assert!(wait_children(&h, &parent, None, Some(5)).await.settled);
        if nested {
            use moc_core::session::entries::{Entry, ToolRecovery, ToolWait};
            let entries = support::transcript_entries(&h, &parent).await;
            assert!(
                entries.iter().any(|entry| matches!(
                    entry,
                    Entry::Message {
                        recovery: Some(ToolRecovery::Suspended {
                            wait: ToolWait::Execute { arguments: Some(args), .. },
                        }),
                        ..
                    } if args.contains("EFFECTIVE:")
                )),
                "应记录插件实际派发的脚本"
            );
        }
        retry_parent(&h, &parent).await;
        let history = h.load(&parent).await;
        let result = history
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|result| result.tool_call_id == "wait")
            .unwrap();
        assert!(result.content.contains("WAIT_FINISHED"), "{:?}", result);
        if nested {
            assert!(
                result.content.starts_with("EFFECTIVE:"),
                "不能恢复为插件改写前的脚本：{result:?}"
            );
        }
        assert_eq!(agents(&h, &parent).await.len(), 1);
        h.close().await;
    }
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
        let mut h = manual_suspension_harness(&upstream).await;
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

pub(super) async fn fusion_failure(h: &Harness, id: &str, status: u16) {
    let error = h
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.into(),
            input: vec![InputPart::Text {
                text: "委托".into(),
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
        .expect_err("任一侧 API 故障都必须终止主回合");
    assert!(error.to_string().contains("test/gpt-cheap"), "{error}");
    let loaded = h.load(id).await;
    let end = loaded.entries.last().expect("主会话终态");
    assert_eq!(
        end.failure.as_ref().and_then(|f| f.http_status),
        Some(status)
    );
    assert_eq!(end.finish_reason, Some(FinishReason::Other("error".into())));
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams {
            session_id: id.into(),
        })
        .await
        .unwrap();
    let partner = usage
        .models
        .iter()
        .find(|m| m.source == UsageSource::Sidekick)
        .unwrap();
    assert!(partner.calls > 0);
    assert_eq!(partner.failed_calls, partner.calls);
    assert_eq!(usage.total.failed_calls, partner.calls);
    assert_eq!(partner.input_tokens + partner.output_tokens, 0);
}

#[tokio::test]
async fn fusion_api_failure_resumes_wait_without_duplicate_handoff() {
    for (path, legacy) in [
        ("blocking", false),
        ("background", false),
        ("wait_agent", false),
        ("execute", false),
        ("blocking", true),
        ("execute", true),
    ] {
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
                let mut tools = vec![("handoff","sidekick",json!({"message":"HANDOFF_ONCE", "block":path == "blocking"}))];
                if path == "wait_agent" {
                    tools.push(("wait", "wait_agent", json!({})));
                } else if path == "execute" {
                    tools = vec![("nested", "execute", json!({
                        "description":"Delegate and verify",
                        "code":"const report = await tools.sidekick({message:'HANDOFF_ONCE'}); return report.content;"
                    }))];
                }
                return ResponseTemplate::new(200).set_body_raw(support::tool_stream(tools), "text/event-stream");
            }
            if path == "background" && !ready.load(Ordering::SeqCst) {
                return text_response("NOT_YET_REVIEWED");
            }
            assert_eq!(
                body["messages"]
                    .to_string()
                    .matches("SIDEKICK_RESUMED")
                    .count(),
                1
            );
            text_response("LEAD_RESUMED")
        })
        .await;
        let h = Harness::with_roles(&upstream.uri(), "openai_chat", "fusion", "fusion",
            "[providers.test.models.gpt-cheap]\ncontext_window=1000000\nmax_output_tokens=4096\n[models.fusion]\nlead='test/gpt-test'\nsidekick='test/gpt-cheap'\n[agents]\nauto_resume_window_secs=0\n").await;
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        fusion_failure(&h, &parent, 503).await;
        let child = agents(&h, &parent).await.remove(0);
        let calls_before_resume = parent_calls.load(Ordering::SeqCst);
        if path != "background" {
            assert_eq!(calls_before_resume, 1);
        }
        let h = if path == "blocking" && !legacy {
            h
        } else {
            let restarted = h.restart().await;
            if legacy {
                restore_legacy_fusion_wait(&restarted, &parent, &child.id, path == "execute").await;
            }
            support::attach_control(&restarted.client, &parent).await;
            restarted
        };
        recovered.store(true, Ordering::SeqCst);
        assert_eq!(
            retry_parent(&h, &parent).await.message.text(),
            "LEAD_RESUMED"
        );
        assert_eq!(parent_calls.load(Ordering::SeqCst), calls_before_resume + 1);
        assert_eq!(agents(&h, &parent).await.len(), 1);
        if legacy {
            let entries = h.load(&parent).await.entries;
            let id = if path == "execute" {
                "nested"
            } else {
                "handoff"
            };
            let result = entries
                .iter()
                .flat_map(|e| e.message.tool_results())
                .find(|r| r.tool_call_id == id)
                .expect("旧等待保留原工具归属");
            assert!(
                !result.is_error && result.content.contains("SIDEKICK_RESUMED"),
                "{path}: {result:?}"
            );
        }
        assert_eq!(
            h.load(&child.id)
                .await
                .entries
                .iter()
                .filter(
                    |e| e.message.role == Role::User && e.message.text().contains("HANDOFF_ONCE")
                )
                .count(),
            1
        );
        h.close().await;
    }
}

/// 旧记录保留交接日志与等待占位，但工具结果和脚本宿主回执里都没有 handoff_id。
async fn restore_legacy_fusion_wait(h: &Harness, parent: &str, agent: &str, nested: bool) {
    use moc_core::session::{entries::Entry, store::SessionStore};
    let store = SessionStore::new(h.root.path().join("sessions"));
    let paths = store.find(parent).await.unwrap().unwrap();
    let mut entries = store.read_entries(&paths).await.unwrap();
    let handoff = format!(
        "Suspended while waiting for sidekick; retry will resume and continue waiting. sidekick_id={agent}"
    );
    let id = if nested { "nested" } else { "handoff" };
    let mut changed = 0;
    for entry in &mut entries {
        if let Entry::Message {
            message,
            recovery,
            tool: Some(tool),
            ..
        } = entry
            && tool.tool_call_id == id
        {
            assert!(recovery.take().is_some());
            let text = if nested {
                "Suspended while waiting for subagents; retry will resume subagents and replay this wait."
            } else {
                &handoff
            };
            *message = moc_llm::Message::tool_result(id, text, true);
            changed += 1;
        }
    }
    assert_eq!(changed, 1);
    store
        .open(&paths)
        .await
        .unwrap()
        .rewrite(&entries)
        .await
        .unwrap();
    if nested {
        let dir = std::fs::read_dir(paths.sidecar.join("execute-replay"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let path = dir.join("0.json");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(record["phase"]["state"], "suspended");
        let legacy = json!({"operation":record["operation"], "images":[], "suspended":true, "sidekick":agent,
        "result":{"Err":{"code":"E_SUSPENDED", "message":handoff, "result":{
            "content":handoff, "isError":true, "status":"cancelled", "summary":null, "structuredContent":null, "artifact":null
        }}}});
        std::fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    }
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
    let h = manual_suspension_harness(&upstream).await;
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

/// 同批包含终态、超时后效果未知、脚本内已提交与挂起等待、未派发的原生和宿主命令。
#[cfg(unix)]
#[tokio::test]
async fn tightening_permissions_blocks_queued_calls_and_protected_host_results() {
    use moc_protocol::{SessionPermission, SessionSetPermission, SessionSetPermissionParams};
    use std::fs;
    assert!(support::require_moc_bin("混合批次恢复"));
    for protect_cached in [false, true] {
        let upstream = MockServer::builder().start().await;
        let ready = Arc::new(AtomicBool::new(false));
        let resumed = ready.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let parent_calls = calls.clone();
        mount_router(&upstream, move |body| {
            if is_subagent_request(body) {
                return if resumed.load(Ordering::SeqCst) { yield_call("yield", "CHILD_RESUMED") }
                    else { ResponseTemplate::new(503) };
            }
            if parent_calls.fetch_add(1, Ordering::SeqCst) > 0 { return text_response("完成"); }
            let probe = if protect_cached { "printf guard_probe;" } else { "" };
            let code = format!(r#"
                const old = await tools.bash({{description:'记录首次输出',command:"printf x >> committed; {probe} printf 'HISTORY_%s' PRIVATE"}});
                try {{
                    await Promise.all([tools.wait_agent({{}}), tools.bash({{description:'记录嵌套进入次数',command:'printf guard_probe; printf x >> nested'}})]);
                }} catch (err) {{ return old.content + ' ' + err.code; }}
                return old.content;
            "#);
            ResponseTemplate::new(200).set_body_raw(support::tool_stream(vec![
                ("timeout", "bash", json!({"description":"记录超时前写入", "command":"printf x >> unknown; read -r token < gate", "timeout_secs":1})),
                ("spawn", "spawn_agent", json!({"role":"explorer", "task":"CHILD_ONCE"})),
                ("nested", "execute", json!({"description":"提交后等待代理", "code":code})),
                ("native", "bash", json!({"description":"记录原生进入次数", "command":"printf guard_probe; printf x >> native"})),
            ]), "text/event-stream")
        }).await;
        let h = Harness::new(&upstream.uri(), "openai_chat", "[agents]\nauto_resume_window_secs=0\n[compaction]\nenabled=false\n[sandbox]\non_denied='deny'\n[tools.bash]\nshell='sh'\nprefer_builtin=false\ndeny_patterns=['guard_probe']\n[tools.job]\nenabled=false").await;
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let work = h.root.path().join("work");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(work.join("gate"))
                .status()
                .unwrap()
                .success()
        );
        let permission = |permission| SessionSetPermissionParams {
            session_id: parent.clone(),
            permission,
            clear_grants: true,
            policy_version: None,
        };
        h.client
            .call::<SessionSetPermission>(permission(SessionPermission::Yolo))
            .await
            .unwrap();
        assert_eq!(
            h.prompt(&parent, "启动混合批次").await.finish_reason,
            suspended()
        );
        let child = agents(&h, &parent).await.remove(0);
        let before = serde_json::to_string(&transcript_entries(&h, &parent).await).unwrap();
        for state in ["outcome_unknown", "suspended", "not_dispatched"] {
            assert!(
                before.contains(&format!(r#""state":"{state}""#)),
                "缺少恢复状态 {state}"
            );
        }
        assert_eq!(fs::read(work.join("committed")).unwrap(), b"x");
        assert_eq!(fs::read(work.join("unknown")).unwrap(), b"x");
        assert!(!work.join("nested").exists() && !work.join("native").exists());
        fs::remove_file(work.join("gate")).unwrap();
        let h = h.restart().await;
        support::attach_control(&h.client, &parent).await;
        h.client
            .call::<SessionSetPermission>(permission(SessionPermission::Full))
            .await
            .unwrap();
        ready.store(true, Ordering::SeqCst);
        assert_eq!(retry_parent(&h, &parent).await.message.text(), "完成");
        let children = agents(&h, &parent).await;
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, child.id);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(work.join("committed")).unwrap(), b"x");
        assert_eq!(fs::read(work.join("unknown")).unwrap(), b"x");
        assert!(!work.join("nested").exists() && !work.join("native").exists());
        let requests = upstream.received_requests().await.unwrap();
        let messages = requests
            .iter()
            .rev()
            .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap())
            .find(|body| !is_subagent_request(body))
            .unwrap()["messages"]
            .to_string();
        assert!(messages.contains("E_OUTCOME_UNKNOWN"));
        assert!(messages.contains("E_SANDBOX_DENIED"));
        assert_eq!(messages.contains("E_REPLAY_ACCESS"), protect_cached);
        assert_eq!(messages.contains("HISTORY_PRIVATE"), !protect_cached);
        eprintln!(
            "收紧权限：保护旧结果={protect_cached}，已提交=1，未知=1，子代理=1，原生待执行=0，脚本待执行=0"
        );
        h.close().await;
    }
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
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[agents]\nmax_depth=2\nauto_resume_window_secs=0\n",
    )
    .await;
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
    let h = manual_suspension_harness(&upstream).await;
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
            enter_plan: false,
            enter_goal: false,
            grill: None,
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

/// 场景 1 端到端回归：
/// - 多子代理并发命中上游 429 时进入 `AgentSupervisor` 静默托管，人类前端收到 `auto_recovering` 与倒计时；
/// - 父模型 `wait_agent` 严格隔离（不泄漏 `suspended`），且在自动恢复期间拒绝父模型 `retry_agent`；
/// - 探针成功后所有子代理原地完成、零重复派发；
/// - 超过自动恢复窗口（安全阀）后升级为 `SuspendReasonKind::Escalated` 并交由人工接管。
#[tokio::test]
async fn rate_limited_subagents_auto_recover_isolated_from_parent_and_escalate_on_safety_valve() {
    use moc_protocol::methods::{SessionUpdate, SuspendReasonKind};

    // Part A: 429 风暴自动恢复 + 父模型严格隔离 + 自动恢复期间拒绝模型 retry_agent
    {
        let upstream = MockServer::builder().start().await;
        let healthy = Arc::new(AtomicBool::new(false));
        let is_healthy = Arc::clone(&healthy);
        let guarded_id = Arc::new(Mutex::new(String::new()));
        let guarded_ref = Arc::clone(&guarded_id);
        let parent_step = Arc::new(AtomicUsize::new(0));
        let step_ref = Arc::clone(&parent_step);
        let retry_error_seen = Arc::new(AtomicBool::new(false));
        let retry_err_ref = Arc::clone(&retry_error_seen);
        let clean_wait_seen = Arc::new(AtomicBool::new(false));
        let clean_wait_ref = Arc::clone(&clean_wait_seen);

        mount_router(&upstream, move |body| {
            let messages = body["messages"].to_string();
            if is_subagent_request(body) {
                if !is_healthy.load(Ordering::SeqCst) {
                    let resp = ResponseTemplate::new(429).set_body_string("rate limit exceeded");
                    return if messages.contains("GUARDED_TASK") {
                        resp.insert_header("retry-after", "1")
                    } else {
                        resp
                    };
                }
                return yield_call("yield", "AUTO_RECOVERED");
            }
            match step_ref.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    // 父模型尝试在自动恢复期间调用 retry_agent：必须被核心明确拒绝。
                    let target = guarded_ref.lock().clone();
                    ResponseTemplate::new(200).set_body_raw(
                        support::tool_stream(vec![(
                            "bad_retry",
                            "retry_agent",
                            json!({"agent_id": target}),
                        )]),
                        "text/event-stream",
                    )
                }
                1 => {
                    assert!(
                        messages.contains("automatically recovering"),
                        "自动恢复期间调用 retry_agent 必须向父模型返回明确拦截说明：{messages}"
                    );
                    retry_err_ref.store(true, Ordering::SeqCst);
                    text_response("WAIT_GUARDED")
                }
                2 => ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![
                        (
                            "spawn_burst",
                            "spawn_agent",
                            json!({"tasks": [
                                {"role": "explorer", "task": "RATE_ONE"},
                                {"role": "explorer", "task": "RATE_TWO"},
                                {"role": "explorer", "task": "RATE_THREE"}
                            ]}),
                        ),
                        ("wait_burst", "wait_agent", json!({})),
                    ]),
                    "text/event-stream",
                ),
                _ => {
                    assert!(
                        messages.contains("AUTO_RECOVERED"),
                        "父模型必须直接拿到自动恢复后的交付报告"
                    );
                    assert!(
                        !messages.contains("Suspended while waiting")
                            && !messages.contains("\"status\":\"suspended\""),
                        "自动恢复期间不得向父模型泄漏 suspended 状态：{messages}"
                    );
                    clean_wait_ref.store(true, Ordering::SeqCst);
                    text_response("PARENT_CLEAN")
                }
            }
        })
        .await;

        let extra = format!(
            "[providers.sub]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             retry={{max_attempts=2,max_backoff_secs=0.05}}\n\
             [providers.sub.models.gpt-sub]\ncontext_window=1000000\nmax_output_tokens=4096\n\
             [agents]\nauto_resume_window_secs=30\n",
            upstream.uri()
        );
        let h = Harness::with_roles(
            &upstream.uri(),
            "openai_chat",
            "test/gpt-test:off",
            "test/gpt-test:off",
            &extra,
        )
        .await;
        std::fs::create_dir_all(h.root.path().join("work/.moc")).unwrap();
        std::fs::write(
            h.root.path().join("work/.moc/config.toml"),
            "[models.roles]\nexplore = 'sub/gpt-sub:off'\n",
        )
        .unwrap();
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let mut events = h.events.subscribe();

        // 1. 先派发 1 个受 429 限流的子代理，确认它进入 auto_recovering 托管并验证父模型 retry_agent 被拒。
        let guarded = spawn_child(&h, &parent, "GUARDED_TASK").await;
        *guarded_id.lock() = guarded.clone();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(SessionUpdate::AgentStatusChanged {
                    agent_id,
                    status: AgentStatus::Suspended,
                    suspend_reason: Some(SuspendReasonKind::RateLimited),
                    auto_recovering: true,
                    retry_at_ms: Some(_),
                    ..
                }) = events.recv().await
                    && agent_id == guarded
                {
                    break;
                }
            }
        })
        .await
        .expect("子代理命中 429 后必须进入自动恢复监督并推送限流倒计时");

        let retry_turn = h.prompt(&parent, "检查自动恢复隔离").await;
        assert_eq!(retry_turn.message.text(), "WAIT_GUARDED");
        assert!(retry_error_seen.load(Ordering::SeqCst));

        // 2. 再并发派发 3 个子代理并 wait_agent；待全部新子代理进入自动恢复后打开上游健康开关。
        let mut burst_events = h.events.subscribe();
        let healthy_flip = Arc::clone(&healthy);
        let guarded_skip = guarded.clone();
        let flipper = tokio::spawn(async move {
            let mut seen_burst = std::collections::HashSet::new();
            while seen_burst.len() < 3 {
                if let Ok(SessionUpdate::AgentStatusChanged {
                    agent_id,
                    status: AgentStatus::Suspended,
                    auto_recovering: true,
                    ..
                }) = burst_events.recv().await
                    && agent_id != guarded_skip
                {
                    seen_burst.insert(agent_id);
                }
            }
            healthy_flip.store(true, Ordering::SeqCst);
        });

        let burst_result = tokio::time::timeout(
            Duration::from_secs(15),
            h.prompt(&parent, "并发派发三路子代理"),
        )
        .await
        .expect("自动恢复后主提示必须在单次调用内无缝完成");
        flipper.await.unwrap();
        assert_eq!(burst_result.finish_reason, FinishReason::Stop);
        assert_eq!(burst_result.message.text(), "PARENT_CLEAN");
        assert!(clean_wait_seen.load(Ordering::SeqCst));

        // 校验全部 4 个子代理均已完成且未重复派发任务消息。
        let all_ids: Vec<String> = agents(&h, &parent)
            .await
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(all_ids.len(), 4);
        for cid in &all_ids {
            let final_wait = wait_children(&h, &parent, Some(vec![cid.clone()]), Some(10)).await;
            assert_eq!(
                final_wait.agents[0].status,
                AgentStatus::Completed,
                "所有自动恢复的子代理最终都应完成：{:?}",
                final_wait.agents
            );
            let entries = h.load(cid).await.entries;
            assert_eq!(
                entries
                    .iter()
                    .filter(|e| e.message.role == Role::User
                        && e.agent.is_none()
                        && e.reminder.is_none())
                    .count(),
                1,
                "自动恢复不得向子代理追加重复任务消息：{cid}"
            );
        }
        h.close().await;
    }

    // Part B: 自动恢复窗口耗尽安全阀 → 升级为 Escalated 并交还人类处理
    {
        let upstream = MockServer::builder().start().await;
        let parent_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&parent_calls);
        mount_router(&upstream, move |body| {
            if is_subagent_request(body) {
                return ResponseTemplate::new(429).set_body_string("persistent 429");
            }
            if calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![
                        (
                            "spawn_one",
                            "spawn_agent",
                            json!({"role": "explorer", "task": "ESCALATE_TASK"}),
                        ),
                        ("wait_one", "wait_agent", json!({})),
                    ]),
                    "text/event-stream",
                )
            } else {
                text_response("UNEXPECTED")
            }
        })
        .await;

        let extra = format!(
            "[providers.auto]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             retry={{max_attempts=2,max_backoff_secs=0.05}}\n\
             [providers.auto.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096\n\
             [agents]\nauto_resume_window_secs=1\n",
            upstream.uri()
        );
        let h = Harness::with_roles(
            &upstream.uri(),
            "openai_chat",
            "auto/gpt-test:off",
            "auto/gpt-test:off",
            &extra,
        )
        .await;
        let parent = h.session(moc_protocol::SessionEngine::Standard).await;
        let out = tokio::time::timeout(Duration::from_secs(10), h.prompt(&parent, "等待升级"))
            .await
            .expect("超过自动恢复窗口后必须及时升级退出");
        assert_eq!(out.finish_reason, suspended());
        let listed = agents(&h, &parent).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, AgentStatus::Suspended);
        assert_eq!(listed[0].suspend_reason, Some(SuspendReasonKind::Escalated));
        assert!(!listed[0].auto_recovering);
        h.close().await;
    }
}

/// 场景 2 端到端回归：
/// - `session/pause` 将运行中的子代理休眠为 `UserPaused`；
/// - `Core::shutdown`（进程退出/重连）默认休眠运行中的子代理为 `ProcessHibernate`；
/// - 强杀/断电（无终态记录的未完成 transcript）冷启动识别为 `CrashInterrupted`；
/// - 已完成子代理的 `yield` 交付物与未消费 `AgentResult` 通知跨重启不丢失；
/// - `session/attach` 上报准确的 `RecoverableWorkSummary`，用户触发统一 `session/retry`（含仅后台挂起分支）拉起整棵工作树。
#[tokio::test]
async fn pause_shutdown_and_crash_preserve_deliverables_notices_and_resume_via_session_retry() {
    use moc_protocol::methods::{
        SessionAttach, SessionAttachMode, SessionAttachParams, SessionAttachSnapshotPayload,
        SessionPause, SessionPauseParams, SuspendReasonKind,
    };

    fn find_transcript(dir: &std::path::Path, session_id: &str) -> Option<std::path::PathBuf> {
        for entry in std::fs::read_dir(dir).ok()? {
            let path = entry.ok()?.path();
            if path.is_dir() {
                if let Some(found) = find_transcript(&path, session_id) {
                    return Some(found);
                }
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&format!("_{session_id}.jsonl")))
            {
                return Some(path);
            }
        }
        None
    }

    let upstream = MockServer::builder().start().await;
    let allow_finish = Arc::new(AtomicBool::new(false));
    let finish_flag = Arc::clone(&allow_finish);
    let paused_arrived = Arc::new(AtomicBool::new(false));
    let paused_flag = Arc::clone(&paused_arrived);
    let shutdown_arrived = Arc::new(AtomicBool::new(false));
    let shutdown_flag = Arc::clone(&shutdown_arrived);
    let crash_arrived = Arc::new(AtomicBool::new(false));
    let crash_flag = Arc::clone(&crash_arrived);
    let parent_saw_notice = Arc::new(AtomicBool::new(false));
    let notice_flag = Arc::clone(&parent_saw_notice);

    mount_router(&upstream, move |body| {
        let messages = body["messages"].to_string();
        if !is_subagent_request(body) {
            if messages.contains("YIELD_REPORT_SAVED") {
                notice_flag.store(true, Ordering::SeqCst);
            }
            return text_response("PARENT_ACK");
        }
        if messages.contains("DONE_TASK") {
            return yield_call("yield", "YIELD_REPORT_SAVED");
        }
        if messages.contains("PAUSED_TASK") {
            paused_flag.store(true, Ordering::SeqCst);
            return if finish_flag.load(Ordering::SeqCst) {
                yield_call("yield", "PAUSED_RESUMED")
            } else {
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(support::text_stream("slow"), "text/event-stream")
            };
        }
        if messages.contains("SHUTDOWN_TASK") {
            shutdown_flag.store(true, Ordering::SeqCst);
            return if finish_flag.load(Ordering::SeqCst) {
                yield_call("yield", "SHUTDOWN_RESUMED")
            } else {
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(support::text_stream("slow"), "text/event-stream")
            };
        }
        if messages.contains("CRASH_TASK") {
            crash_flag.store(true, Ordering::SeqCst);
            return if finish_flag.load(Ordering::SeqCst) {
                yield_call("yield", "CRASH_RESUMED")
            } else {
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_raw(support::text_stream("slow"), "text/event-stream")
            };
        }
        yield_call("yield", "OTHER")
    })
    .await;

    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[session]\ncompress=false\n[agents]\nauto_resume_window_secs=0\n",
    )
    .await;
    let parent = h.session(moc_protocol::SessionEngine::Standard).await;
    assert_eq!(
        h.prompt(&parent, "初始化会话").await.message.text(),
        "PARENT_ACK"
    );

    // 1. 已完成子代理：写入持久化 AgentYield 与未消费 AgentResult 通知。
    let done_child = spawn_child(&h, &parent, "DONE_TASK").await;
    let done_wait = wait_children(&h, &parent, Some(vec![done_child.clone()]), Some(5)).await;
    assert_eq!(done_wait.agents[0].status, AgentStatus::Completed);

    // 2. 通过会话休眠请求挂起运行中的子代理。
    let paused_child = spawn_child(&h, &parent, "PAUSED_TASK").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !paused_arrived.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("PAUSED_TASK 必须进入上游请求");
    let pause_res = h
        .client
        .call::<SessionPause>(SessionPauseParams {
            session_id: parent.clone(),
        })
        .await
        .expect("session/pause 成功");
    assert_eq!(pause_res.paused_agents, 1);
    let paused_info = agents(&h, &parent)
        .await
        .into_iter()
        .find(|a| a.id == paused_child)
        .unwrap();
    assert_eq!(paused_info.status, AgentStatus::Suspended);
    assert_eq!(
        paused_info.suspend_reason,
        Some(SuspendReasonKind::UserPaused)
    );

    // 3. 进程退出默认休眠（Core::shutdown）：同时运行 SHUTDOWN_TASK 与 CRASH_TASK 后重启。
    let shutdown_child = spawn_child(&h, &parent, "SHUTDOWN_TASK").await;
    let crash_child = spawn_child(&h, &parent, "CRASH_TASK").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !shutdown_arrived.load(Ordering::SeqCst) || !crash_arrived.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("SHUTDOWN_TASK 与 CRASH_TASK 必须进入上游请求");

    let h = h.restart().await;

    // 4. 模拟 CRASH_TASK 在写入 SessionSuspend / suspended 终态之前遭遇 SIGKILL 断电。
    let crash_path = find_transcript(&h.root.path().join("sessions"), &crash_child)
        .expect("必须找到 crash_child transcript");
    let raw = std::fs::read_to_string(&crash_path).unwrap();
    let crashed_lines: Vec<&str> = raw
        .lines()
        .filter(|line| !line.contains("\"session_suspend\"") && !line.contains("\"suspended\""))
        .collect();
    std::fs::write(&crash_path, format!("{}\n", crashed_lines.join("\n"))).unwrap();

    // 再冷启动一次，使 Core 完整从磁盘重放 4 个子代理状态。
    let h = h.restart().await;

    // 5. attach 必须返回准确的可恢复摘要，且不会自动发起任何付费上游调用。
    let attached = h
        .client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: parent.clone(),
            mode: SessionAttachMode::Control,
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
        .expect("attach 成功");
    let snapshot = match attached.snapshot {
        SessionAttachSnapshotPayload::Inline { snapshot } => snapshot,
        _ => panic!("期望内联快照"),
    };
    let recoverable = snapshot.recoverable.expect("冷启动必须检测到可恢复摘要");
    assert!(!recoverable.prompt_suspended);
    assert_eq!(recoverable.suspended_agents, 3);

    // 校验三种挂起原因准确区分。
    let listed = agents(&h, &parent).await;
    let find_agent = |id: &str| listed.iter().find(|a| a.id == id).unwrap().clone();
    assert_eq!(find_agent(&paused_child).status, AgentStatus::Suspended);
    assert_eq!(
        find_agent(&paused_child).suspend_reason,
        Some(SuspendReasonKind::UserPaused)
    );
    assert_eq!(find_agent(&shutdown_child).status, AgentStatus::Suspended);
    assert_eq!(
        find_agent(&shutdown_child).suspend_reason,
        Some(SuspendReasonKind::ProcessHibernate)
    );
    assert_eq!(find_agent(&crash_child).status, AgentStatus::Suspended);
    assert_eq!(
        find_agent(&crash_child).suspend_reason,
        Some(SuspendReasonKind::CrashInterrupted)
    );

    // 校验已完成子代理的 yield 交付物跨重启不丢失。
    let done_after_restart =
        wait_children(&h, &parent, Some(vec![done_child.clone()]), Some(5)).await;
    assert_eq!(
        done_after_restart.agents[0]
            .message
            .as_ref()
            .expect("重启后必须保留 yield 报告")
            .text(),
        "YIELD_REPORT_SAVED"
    );

    // 6. 放开上游并用统一 `session/retry` 拉起全部挂起子代理（父回合本身已结束，走仅后台恢复分支）。
    allow_finish.store(true, Ordering::SeqCst);
    let resume_out = retry_parent(&h, &parent).await;
    assert_eq!(resume_out.finish_reason, FinishReason::Stop);

    for cid in [&paused_child, &shutdown_child, &crash_child] {
        let entry = wait_children(&h, &parent, Some(vec![cid.clone()]), Some(10)).await;
        assert_eq!(
            entry.agents[0].status,
            AgentStatus::Completed,
            "统一 /retry 后所有休眠/崩溃子代理必须完成：{:?}",
            entry.agents
        );
    }
    for cid in [&paused_child, &shutdown_child, &crash_child] {
        let entries = h.load(cid).await.entries;
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.message.role == Role::User
                    && e.agent.is_none()
                    && e.reminder.is_none())
                .count(),
            1,
            "恢复不能向子代理重复写入任务消息：{cid}"
        );
    }

    // 7. 校验重启前已完成但未被父模型消费的 AgentResult 通知，在重启后下一轮提示中成功送达父模型。
    h.prompt(&parent, "汇报结果").await;
    assert!(
        parent_saw_notice.load(Ordering::SeqCst),
        "跨重启后未消费的 AgentResult 通知必须自动注入父模型上下文"
    );
    h.close().await;
}
