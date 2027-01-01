//! 用真实前台进程的回执区分「未派发」和「已写入但尚未返回」。

use crate::support::{self, Harness};
use moc_protocol::{FinishReason, methods::*};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, time::Duration};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const CONFIG: &str = "[compaction]\nenabled=false\n[tools.bash]\nshell='sh'\nprefer_builtin=false\n[tools.job]\nenabled=false";

fn command(command: &str) -> Value {
    json!({"description":"记录工具进入次数", "command":command})
}

async fn retry(h: &Harness, id: &str) {
    let result = h
        .client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.into(),
        })
        .await
        .unwrap();
    assert_eq!(result.message.text(), "完成");
}

async fn interrupt(h: &Harness, id: &str, pause: bool) {
    if pause {
        h.client
            .call::<SessionPause>(SessionPauseParams {
                session_id: id.into(),
            })
            .await
            .unwrap();
    } else {
        let cancelled = h
            .client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.into(),
                operation_id: None,
            })
            .await
            .unwrap();
        assert!(cancelled.cancelled);
    }
}

enum Interruption {
    Stop,
    Hibernate,
    MissingResult,
}

async fn interrupt_after_write(nested: bool, interruption: Interruption, engine: SessionEngine) {
    let pause = matches!(interruption, Interruption::Hibernate);
    let missing = matches!(interruption, Interruption::MissingResult);
    let upstream = MockServer::builder().start().await;
    let args =
        command("printf x >> receipt; if [ -p gate ]; then read -r token < gate; fi; printf done");
    let (name, args) = if nested {
        let next = command("printf x >> dependent");
        (
            "execute",
            json!({"description":"验证脚本中断", "code":format!(
                "try {{ await tools.bash({args}); }} catch (_) {{}} return await tools.bash({next});"
            )}),
        )
    } else {
        ("bash", args)
    };
    support::mount_tool_rounds(
        &upstream,
        [support::tool_stream(vec![("effect", name, args)])],
    )
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", CONFIG).await;
    let id = h.session(engine).await;
    let work = h.root.path().join("work");
    let gate = work.join("gate");
    let receipt = work.join("receipt");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let interrupt = async {
        while fs::read(&receipt).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        interrupt(&h, &id, pause).await;
    };
    let (first, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(h.prompt(&id, "写回执"), interrupt)
    })
    .await
    .expect("命令应在回执落盘后被中断");
    assert_eq!(
        first.finish_reason,
        if pause {
            FinishReason::Other("suspended".into())
        } else {
            FinishReason::Cancelled
        }
    );
    assert_eq!(fs::read(&receipt).unwrap(), b"x");
    fs::remove_file(gate).unwrap();
    let h = h.restart().await;
    if missing {
        // 模拟写完回执后进程退出：磁盘上有 assistant 调用，但尚无对应的外层结果。
        use moc_core::session::{entries::Entry, store::SessionStore};
        let store = SessionStore::new(h.root.path().join("sessions"));
        let paths = store.find(&id).await.unwrap().unwrap();
        let entries = store.read_entries(&paths).await.unwrap();
        let cutoff = entries.iter().position(|entry| matches!(entry, Entry::Message { tool: Some(tool), .. } if tool.tool_call_id == "effect")).unwrap();
        store
            .open(&paths)
            .await
            .unwrap()
            .rewrite(&entries[..cutoff])
            .await
            .unwrap();
    }
    support::attach_control(&h.client, &id).await;
    retry(&h, &id).await;
    let count = fs::read(&receipt).unwrap().len();
    let dependent = work.join("dependent").exists();
    eprintln!(
        "{name} 结果返回前中断：引擎={engine:?}，休眠={pause}，日志缺失结果={missing}，总派发={count}，后续写入={dependent}"
    );
    assert_eq!(count, 1, "不能重复写入");
    assert!(!dependent, "脚本不能捕获未知结果后继续写入");
    let entries = support::transcript_entries(&h, &id).await;
    let log = serde_json::to_string(&entries).unwrap();
    assert!(
        log.contains("E_OUTCOME_UNKNOWN"),
        "{name} pause={pause}: {log}"
    );
    assert!(log.contains("\"state\":\"outcome_unknown\""));
    let requests = upstream.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert!(body["messages"].to_string().contains("E_OUTCOME_UNKNOWN"));
    h.close().await;
}

#[tokio::test]
async fn native_interruption_after_effect_is_unknown() {
    for interruption in [
        Interruption::Hibernate,
        Interruption::Stop,
        Interruption::MissingResult,
    ] {
        interrupt_after_write(false, interruption, SessionEngine::Standard).await;
    }
    interrupt_after_write(
        false,
        Interruption::MissingResult,
        SessionEngine::ClmExperimental,
    )
    .await;
}

#[tokio::test]
async fn execute_interruption_after_effect_is_unknown() {
    assert!(support::require_moc_bin("脚本副作用发生后中断"));
    for interruption in [
        Interruption::Hibernate,
        Interruption::Stop,
        Interruption::MissingResult,
    ] {
        interrupt_after_write(true, interruption, SessionEngine::Standard).await;
    }
}

#[tokio::test]
async fn mixed_batch_replays_only_proven_undispatched_tools() {
    let upstream = MockServer::builder().start().await;
    support::mount_tool_rounds(
        &upstream,
        [support::tool_stream(vec![
            (
                "todo",
                "todo",
                json!({"op":"init","items":["保留这个进度"]}),
            ),
            (
                "completed",
                "bash",
                command("printf x >> completed; printf COMPLETED"),
            ),
            (
                "unknown",
                "bash",
                command("printf x >> unknown; read -r token < gate; printf UNKNOWN"),
            ),
            (
                "pending",
                "bash",
                command("printf x >> pending; printf PENDING"),
            ),
        ])],
    )
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", CONFIG).await;
    let id = h.session(SessionEngine::Standard).await;
    let work = h.root.path().join("work");
    let gate = work.join("gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let receipt = work.join("unknown");
    let interrupt = async {
        while fs::read(&receipt).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        interrupt(&h, &id, false).await;
    };
    let (prompt, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(h.prompt(&id, "运行混合批次"), interrupt)
    })
    .await
    .expect("中断应发生在第二个命令写入回执后");
    assert_eq!(prompt.finish_reason, FinishReason::Cancelled);
    assert_eq!(fs::read(work.join("completed")).unwrap(), b"x");
    assert_eq!(fs::read(&receipt).unwrap(), b"x");
    assert!(!work.join("pending").exists());
    fs::remove_file(gate).unwrap();

    let h = h.restart().await;
    support::attach_control(&h.client, &id).await;
    retry(&h, &id).await;
    assert_eq!(fs::read(work.join("completed")).unwrap(), b"x");
    assert_eq!(fs::read(&receipt).unwrap(), b"x");
    assert_eq!(fs::read(work.join("pending")).unwrap(), b"x");
    let entries = support::transcript_entries(&h, &id).await;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| matches!(entry, moc_core::session::entries::Entry::Todos { .. }))
            .count(),
        1
    );
    let log = serde_json::to_string(&entries).unwrap();
    let completed_results = entries
        .iter()
        .map(|entry| match entry {
            moc_core::session::entries::Entry::Message { message, .. } => message
                .tool_results()
                .filter(|result| result.content.contains("COMPLETED"))
                .count(),
            _ => 0,
        })
        .sum::<usize>();
    assert_eq!(completed_results, 1);
    assert!(log.contains("E_OUTCOME_UNKNOWN"));
    assert!(log.contains("\"state\":\"outcome_unknown\""));
    let pending = entries
        .iter()
        .filter_map(|entry| match entry {
            moc_core::session::entries::Entry::Message { tool, .. } => tool.as_ref(),
            _ => None,
        })
        .filter(|tool| tool.tool_call_id == "pending")
        .count();
    assert_eq!(pending, 1);
    h.close().await;
}

#[tokio::test]
async fn retry_preserves_a_committed_tool_result() {
    assert!(support::require_moc_bin("外层结果提交后恢复"));
    for nested in [false, true] {
        let args = command("printf x >> receipt; printf 'ORIGINAL-%s' RESULT");
        let (name, args) = if nested {
            (
                "execute",
                json!({"description":"验证已提交的脚本结果", "code":format!("return (await tools.bash({args})).content;")}),
            )
        } else {
            ("bash", args)
        };
        let stream = support::tool_stream(vec![("committed", name, args)]);
        let upstream = MockServer::builder().start().await;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |_request: &wiremock::Request| {
                match counter.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        ResponseTemplate::new(200).set_body_raw(stream.clone(), "text/event-stream")
                    }
                    1 => ResponseTemplate::new(401),
                    _ => ResponseTemplate::new(200)
                        .set_body_raw(support::text_stream("已复用原结果"), "text/event-stream"),
                }
            })
            .mount(&upstream)
            .await;

        let h = Harness::new(&upstream.uri(), "openai_chat", CONFIG).await;
        let id = h.session(SessionEngine::Standard).await;
        h.client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![InputPart::Text {
                    text: "执行一次命令".into(),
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
            .expect_err("工具结果提交后，上游失败必须进入可重试状态");
        assert_eq!(fs::read(h.root.path().join("work/receipt")).unwrap(), b"x");
        if nested {
            let store = moc_core::session::store::SessionStore::new(h.root.path().join("sessions"));
            let paths = store.find(&id).await.unwrap().unwrap();
            let journal = paths.sidecar.join("execute-replay");
            assert!(
                fs::read_dir(journal).unwrap().next().is_none(),
                "脚本外层结果提交后应清理宿主日志"
            );
        }
        let h = h.restart().await;
        support::attach_control(&h.client, &id).await;

        let retried = h
            .client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(retried.message.text(), "已复用原结果");
        assert_eq!(fs::read(h.root.path().join("work/receipt")).unwrap(), b"x");
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        let upstream_requests = upstream.received_requests().await.unwrap();
        let retry_body: Value =
            serde_json::from_slice(&upstream_requests.last().unwrap().body).unwrap();
        assert!(
            retry_body["messages"]
                .to_string()
                .contains("ORIGINAL-RESULT")
        );
        let entries = support::transcript_entries(&h, &id).await;
        assert_eq!(
            entries
                .iter()
                .flat_map(|entry| match entry {
                    moc_core::session::entries::Entry::Message { message, .. } => {
                        message.tool_results().collect::<Vec<_>>()
                    }
                    _ => Vec::new(),
                })
                .filter(|result| result.content.contains("ORIGINAL-RESULT"))
                .count(),
            1,
        );
        eprintln!("结果已提交后上游中断：{name} 总派发=1，重启后复用原结果");
        h.close().await;
    }
}

/// 以权限请求作派发前门闩；脚本先提交一项，确保恢复时能同时核对两个序号。
async fn interrupt_before_dispatch(
    nested: bool,
    pause: bool,
    engine: SessionEngine,
) -> (MockServer, Harness, String, String) {
    let upstream = MockServer::builder().start().await;
    let first = command("printf x >> committed; printf 'ORIGINAL_%s' VALUE");
    let blocked = command("printf x >> pending; printf guard_probe");
    let (name, args) = if nested {
        (
            "execute",
            json!({"description":"先记录回执再等待授权", "code":format!(
                "let first; try {{ first = await tools.bash({first}); }} catch (_) {{}} await tools.bash({blocked}); return first.content;"
            )}),
        )
    } else {
        ("bash", blocked)
    };
    let round = support::tool_stream(vec![("same_id", name, args)]);
    support::mount_tool_rounds(&upstream, [round.clone()]).await;
    let config = CONFIG.replace(
        "[tools.bash]",
        "[sandbox]\ndefault_mode='full'\n[tools.bash]\ndeny_patterns=['guard_probe']",
    );
    let h = Harness::with_ask_support(&upstream.uri(), "openai_chat", &config).await;
    let id = h.session(engine).await;
    let mut events = h.events.subscribe();
    let stop = async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionUpdate::InteractionRequested { .. }
        ) {}
        interrupt(&h, &id, pause).await;
    };
    let (prompt, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(h.prompt(&id, "等待授权"), stop)
    })
    .await
    .expect("授权之前必须能挂起");
    assert_eq!(
        prompt.finish_reason,
        if pause {
            FinishReason::Other("suspended".into())
        } else {
            FinishReason::Cancelled
        }
    );
    assert!(!h.root.path().join("work/pending").exists());
    if nested {
        assert_eq!(
            fs::read(h.root.path().join("work/committed")).unwrap(),
            b"x"
        );
    }
    (upstream, h, id, round)
}

async fn allow(h: &Harness, id: &str) {
    h.client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id.into(),
            permission: moc_protocol::SessionPermission::Yolo,
            clear_grants: true,
            policy_version: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn manual_stop_before_dispatch_resumes_in_the_same_session() {
    assert!(support::require_moc_bin("手动停止后恢复"));
    for (nested, engine) in [
        (false, SessionEngine::Standard),
        (true, SessionEngine::Standard),
        (false, SessionEngine::ClmExperimental),
    ] {
        let (upstream, h, id, _) = interrupt_before_dispatch(nested, false, engine).await;
        allow(&h, &id).await;
        retry(&h, &id).await;
        let work = h.root.path().join("work");
        assert_eq!(fs::read(work.join("pending")).unwrap(), b"x");
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
        let messages = body["messages"].to_string();
        assert!(!messages.contains("this call was not executed or was terminated"));
        if nested {
            assert_eq!(fs::read(work.join("committed")).unwrap(), b"x");
            assert!(messages.contains("ORIGINAL_VALUE"));
            let children = h.load(&id).await.child_calls;
            assert_eq!(children.len(), 2, "恢复后的历史不能同时显示占位和终态");
            assert!(
                children
                    .iter()
                    .all(|call| call.status == ToolStatus::Completed)
            );
        }
        eprintln!(
            "派发前手动终止：引擎={engine:?}，嵌套={nested}，同进程待执行项 0→1，已提交项不重跑"
        );
        h.close().await;
    }
}

#[tokio::test]
async fn cancelling_retry_during_mcp_setup_preserves_dispatch_evidence() {
    assert!(support::require_moc_bin("重试准备阶段再次中断"));
    let (_upstream, h, id, _) =
        interrupt_before_dispatch(true, false, SessionEngine::Standard).await;
    let slow = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_delay(Duration::from_secs(1)))
        .mount(&slow)
        .await;
    fs::write(
        h.root.path().join("home/mcp.json"),
        json!({"mcpServers":{"slow":{"url":format!("{}/mcp", slow.uri())}}}).to_string(),
    )
    .unwrap();
    let h = h.restart().await;
    support::attach_control(&h.client, &id).await;
    allow(&h, &id).await;
    let mut events = h.events.subscribe();
    let stop = async {
        while !matches!(events.recv().await.unwrap(), SessionUpdate::McpConnecting { servers, .. } if !servers.is_empty())
        {
        }
        interrupt(&h, &id, false).await;
    };
    let interrupted = h.client.call::<SessionRetry>(SessionRetryParams {
        session_id: id.clone(),
    });
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(interrupted, stop)
    })
    .await
    .expect("重试启动时应等待 MCP");
    assert!(result.is_err() || result.unwrap().finish_reason == FinishReason::Cancelled);
    let work = h.root.path().join("work");
    assert!(!work.join("pending").exists());
    let entries = support::transcript_entries(&h, &id).await;
    assert!(
        entries.iter().any(|entry| matches!(
            entry,
            moc_core::session::entries::Entry::Message {
                recovery: Some(moc_core::session::entries::ToolRecovery::Suspended { .. }),
                ..
            }
        )),
        "尚未进入批次，不能把已知等待改成未知结果"
    );
    retry(&h, &id).await;
    assert_eq!(fs::read(work.join("committed")).unwrap(), b"x");
    assert_eq!(fs::read(work.join("pending")).unwrap(), b"x");
    h.close().await;
}

#[tokio::test]
async fn mcp_timeout_after_dispatch_cannot_be_caught_to_continue_writing() {
    assert!(support::require_moc_bin("MCP 派发后超时"));
    let upstream = MockServer::builder().start().await;
    let mcp = MockServer::builder().start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let id = &body["id"];
            let result = match body["method"].as_str().unwrap() {
                "initialize" => json!({"protocolVersion":"2025-11-25", "capabilities":{"tools":{}},
                    "serverInfo":{"name":"probe", "version":"1"}}),
                "tools/list" => {
                    json!({"tools":[{"name":"record", "inputSchema":{"type":"object"}}]})
                }
                "tools/call" => {
                    calls.fetch_add(1, Ordering::SeqCst);
                    return ResponseTemplate::new(200).set_delay(Duration::from_secs(2));
                }
                _ if id.is_null() => return ResponseTemplate::new(202),
                _ => return ResponseTemplate::new(200).set_body_json(json!({
                    "jsonrpc":"2.0", "id":id, "error":{"code":-32601,"message":"Method not found"}
                })),
            };
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc":"2.0", "id":id, "result":result}))
        })
        .mount(&mcp)
        .await;
    let code = "try { await tools.mcp__probe__record({}); } catch (_) {} await state.store('dependent', true);";
    support::mount_tool_rounds(
        &upstream,
        [support::tool_stream(vec![(
            "script",
            "execute",
            json!({"description":"核对超时回执", "code":code}),
        )])],
    )
    .await;
    let config = format!(
        "[mcp]\ncall_timeout_secs=1\n[mcp.servers.probe]\nurl='{}/mcp'",
        mcp.uri()
    );
    let h = Harness::new(&upstream.uri(), "openai_chat", &config).await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "远端写入").await;
    let entries = support::transcript_entries(&h, &id).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(
        !entries
            .iter()
            .any(|e| matches!(e, moc_core::session::entries::Entry::PtcState { .. }))
    );
    let requests = upstream.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert!(body["messages"].to_string().contains("E_OUTCOME_UNKNOWN"));
    h.close().await;
}

#[tokio::test]
async fn restart_replays_only_the_unstarted_call_independently_of_display_text() {
    use moc_core::session::{
        entries::{Entry, ToolRecovery, ToolWait},
        store::SessionStore,
    };
    assert!(support::require_moc_bin("派发前恢复"));
    for (nested, legacy) in [(false, false), (false, true), (true, false)] {
        let (upstream, h, id, _) =
            interrupt_before_dispatch(nested, true, SessionEngine::Standard).await;
        let h = h.restart().await;
        let store = SessionStore::new(h.root.path().join("sessions"));
        let paths = store.find(&id).await.unwrap().unwrap();
        let mut entries = store.read_entries(&paths).await.unwrap();
        let mut changed = 0;
        for entry in &mut entries {
            if let Entry::Message {
                message,
                recovery,
                tool: Some(tool),
                ..
            } = entry
                && tool.tool_call_id == "same_id"
            {
                if nested {
                    assert!(matches!(
                        recovery,
                        Some(ToolRecovery::Suspended {
                            wait: ToolWait::Execute {
                                next_id: Some(2),
                                arguments: None
                            }
                        })
                    ));
                } else {
                    assert_eq!(*recovery, Some(ToolRecovery::NotDispatched));
                }
                let text = if legacy {
                    *recovery = None;
                    "Prompt cancelled; this call was not executed."
                } else {
                    "任意展示文案"
                };
                *message = moc_llm::Message::tool_result("same_id", text, true);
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
        support::attach_control(&h.client, &id).await;
        allow(&h, &id).await;
        retry(&h, &id).await;
        assert_eq!(fs::read(h.root.path().join("work/pending")).unwrap(), b"x");
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        let messages = body["messages"].to_string();
        assert!(!messages.contains("任意展示文案"));
        if nested {
            assert_eq!(
                fs::read(h.root.path().join("work/committed")).unwrap(),
                b"x"
            );
            assert!(
                messages.contains("ORIGINAL_VALUE"),
                "应复用已提交的宿主结果"
            );
        }
        eprintln!("派发前休眠：嵌套={nested}，旧日志={legacy}，待执行项 0→1，已提交项不重跑");
        h.close().await;
    }
}

#[tokio::test]
async fn damaged_journal_or_failed_marker_stops_the_script_before_the_next_write() {
    use moc_core::session::store::SessionStore;
    assert!(support::require_moc_bin("脚本恢复记录故障"));
    for expected in [
        "E_OUTCOME_UNKNOWN",
        "E_REPLAY_READ",
        "E_REPLAY_MISMATCH",
        "E_REPLAY_WRITE",
    ] {
        let (upstream, h, id, _) =
            interrupt_before_dispatch(true, false, SessionEngine::Standard).await;
        let h = h.restart().await;
        let store = SessionStore::new(h.root.path().join("sessions"));
        let paths = store.find(&id).await.unwrap().unwrap();
        let mut dirs = fs::read_dir(paths.sidecar.join("execute-replay")).unwrap();
        let dir = dirs.next().unwrap().unwrap().path();
        assert!(dirs.next().is_none());
        let path = dir.join("0.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(record["phase"]["state"], "completed");
        match expected {
            "E_REPLAY_WRITE" => fs::create_dir(dir.join("1.tmp")).unwrap(),
            "E_REPLAY_READ" => fs::write(path, b"{").unwrap(),
            _ => {
                if expected == "E_OUTCOME_UNKNOWN" {
                    record["phase"] = json!({"state":"dispatched"});
                } else {
                    record["operation"]["arguments"]["command"] = json!("different");
                }
                fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
            }
        }
        support::attach_control(&h.client, &id).await;
        allow(&h, &id).await;
        retry(&h, &id).await;
        assert_eq!(
            fs::read(h.root.path().join("work/committed")).unwrap(),
            b"x"
        );
        assert!(!h.root.path().join("work/pending").exists());
        let requests = upstream.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        let messages = body["messages"].to_string();
        assert!(messages.contains(expected), "{expected}: {messages}");
        assert!(!messages.contains("ORIGINAL_VALUE"));
        eprintln!("宿主日志故障 {expected}：已提交项 1，后续写入 0");
        h.close().await;
    }
}

#[tokio::test]
async fn fork_and_rewind_cannot_borrow_a_suspended_script_by_call_id() {
    assert!(support::require_moc_bin("回退和分叉后的脚本归属"));
    let (upstream, h, id, round) =
        interrupt_before_dispatch(true, true, SessionEngine::Standard).await;
    let initial = h.load(&id).await;
    let user = initial
        .entries
        .iter()
        .find(|entry| entry.message.role == moc_llm::Role::User)
        .unwrap();
    let original = &initial
        .entries
        .iter()
        .find(|entry| entry.message.tool_calls().any(|call| call.id == "same_id"))
        .unwrap()
        .id;
    let fork = h
        .client
        .call::<SessionFork>(SessionForkParams {
            session_id: id.clone(),
            entry_id: None,
            title: None,
        })
        .await
        .unwrap()
        .session
        .id;
    support::attach_control(&h.client, &fork).await;
    allow(&h, &fork).await;
    retry(&h, &fork).await;
    let work = h.root.path().join("work");
    assert_eq!(fs::read(work.join("committed")).unwrap(), b"x");
    assert!(!work.join("pending").exists());
    let fork_results = support::transcript_entries(&h, &fork).await;
    assert!(
        serde_json::to_string(&fork_results)
            .unwrap()
            .contains("E_OUTCOME_UNKNOWN")
    );
    h.client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: id.clone(),
            entry_id: user.id.clone(),
            max_entries: None,
            omit_auxiliary: true,
        })
        .await
        .unwrap();
    upstream.reset().await;
    support::mount_tool_rounds(&upstream, [round]).await;
    allow(&h, &id).await;
    assert_eq!(h.prompt(&id, "回退后新派发").await.message.text(), "完成");
    let replayed = h.load(&id).await;
    let owner = replayed
        .entries
        .iter()
        .find(|entry| entry.message.tool_calls().any(|call| call.id == "same_id"))
        .expect("回退后的新调用应已落盘");
    assert_ne!(&owner.id, original);
    let disk = support::transcript_entries(&h, &id).await;
    let children: Vec<_> = disk
        .iter()
        .filter_map(|entry| match entry {
            moc_core::session::entries::Entry::ChildTool { call, .. } => {
                Some((&call.name, &call.status, &call.result))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        children.len(),
        2,
        "新一轮子调用：{children:?}，会话 {id}，原始 {original}，新归属 {}",
        owner.id
    );
    let results: Vec<_> = replayed
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .collect();
    assert!(
        results
            .iter()
            .any(|result| !result.is_error && result.content.contains("ORIGINAL_VALUE")),
        "新调用没有产生独立回执：{results:?}"
    );
    assert_eq!(fs::read(work.join("committed")).unwrap(), b"xx");
    assert_eq!(fs::read(work.join("pending")).unwrap(), b"x");
    h.close().await;
}
