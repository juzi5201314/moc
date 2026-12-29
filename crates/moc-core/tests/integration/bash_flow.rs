//! 手动 Bash 的执行、隐私、持久化和取消边界。

use crate::support;

use crate::support::Harness;
use moc_protocol::{BashCommand, BashParams, SessionBash, methods::*};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn bash(harness: &Harness, id: &str, input: &str) -> moc_protocol::BashResult {
    harness
        .client
        .call::<SessionBash>(BashParams {
            session_id: id.into(),
            command: BashCommand::parse(input).unwrap(),
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn manual_bash_alone_does_not_mark_session_recoverable() {
    let harness = Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let id = harness.session_plan(SessionEngine::Standard).await;
    bash(&harness, &id, "!printf done").await;
    harness
        .client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();

    let attached = support::attach_control(&harness.client, &id).await;
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("期望内联快照");
    };
    assert!(snapshot.recoverable.is_none());
    harness.close().await;
}

#[tokio::test]
async fn manual_bash_context_survives_resume_and_compaction_without_private_output() {
    let upstream = MockServer::builder().start().await;
    let summary = support::soft_checkpoint("保留公开命令与失败退出码");
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                ResponseTemplate::new(200)
                    .set_body_raw(support::text_stream("已读取命令结果"), "text/event-stream")
            } else {
                ResponseTemplate::new(200).set_body_json(support::complete(&summary))
            }
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nmethod='moc'\nkeep_recent_tokens=1\n",
    )
    .await;
    let id = harness.session_plan(SessionEngine::Standard).await;
    let before = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let private = bash(
        &harness,
        &id,
        "!!printf PRIVATE_STDOUT; printf PRIVATE_STDERR >&2; printf done > private-marker",
    )
    .await;
    assert_eq!(private.status, ToolStatus::Completed);
    assert!(private.result.content.contains("PRIVATE_STDOUT"));
    assert!(private.result.content.contains("PRIVATE_STDERR"));
    assert_eq!(
        std::fs::read_to_string(harness.root.path().join("work/private-marker")).unwrap(),
        "done"
    );
    let after = harness
        .client
        .call::<SessionContext>(SessionContextParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(before, after, "!! 不消耗模型上下文预算");
    let public = bash(
        &harness,
        &id,
        "!pwd; printf PUBLIC_STDOUT; printf PUBLIC_STDERR >&2; exit 7",
    )
    .await;
    assert_eq!(public.status, ToolStatus::Error);
    assert!(public.result.content.contains("PUBLIC_STDOUT"));
    assert!(public.result.content.contains("PUBLIC_STDERR"));
    assert!(public.result.content.contains("exit 7"));
    assert!(
        public
            .result
            .content
            .contains(&harness.root.path().join("work").display().to_string())
    );
    assert!(
        upstream.received_requests().await.unwrap().is_empty(),
        "手动命令不得触发模型请求"
    );

    harness
        .client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let loaded = harness.load(&id).await;
    assert!(loaded.entries.iter().any(|entry| {
        entry
            .bash
            .as_ref()
            .is_some_and(|command| command.exclude_from_context)
            && entry.message.text().contains("PRIVATE_STDOUT")
    }));
    assert!(loaded.entries.iter().any(|entry| {
        entry
            .bash
            .as_ref()
            .is_some_and(|command| !command.exclude_from_context)
            && entry
                .tool
                .as_ref()
                .is_some_and(|tool| tool.status == ToolStatus::Error)
    }));
    harness.prompt(&id, "说明公开结果").await;
    harness
        .client
        .call::<SessionCompact>(SessionCompactParams {
            session_id: id.clone(),
            model: None,
        })
        .await
        .unwrap();
    harness.prompt(&id, "压缩后继续").await;
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        let body = String::from_utf8_lossy(&request.body);
        assert!(
            !body.contains("PRIVATE_STDOUT"),
            "!! 正文不得进入生成或压缩请求"
        );
        assert!(
            !body.contains("PRIVATE_STDERR"),
            "!! 错误输出不得进入生成或压缩请求"
        );
        assert!(
            !body.contains("private-marker"),
            "!! 命令本身也不得进入上下文"
        );
    }
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(first["messages"].to_string().contains("PUBLIC_STDOUT"));
    assert!(first["messages"].to_string().contains("PUBLIC_STDERR"));
    assert!(first["messages"].to_string().contains("exit 7"));
    assert!(
        !first["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool"),
        "不得伪造 agent 的工具调用"
    );
    harness.close().await;
}

#[tokio::test]
async fn empty_manual_commands_release_the_session_for_next_execution() {
    let harness = Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let id = harness.session_plan(SessionEngine::Standard).await;
    for input in ["!", "!!", "!  \n  "] {
        let error = harness
            .client
            .call::<SessionBash>(BashParams {
                session_id: id.clone(),
                command: BashCommand::parse(input).unwrap(),
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.code(),
            Some(moc_protocol::RpcErrorCode::InvalidParams.code())
        );
    }
    let result = bash(&harness, &id, "!printf enabled-for-user").await;
    assert_eq!(result.result.content, "enabled-for-user");
    assert_eq!(result.status, ToolStatus::Completed);
    harness.close().await;
}

#[tokio::test]
async fn disabled_jobs_keep_slow_commands_in_the_foreground() {
    let upstream = MockServer::builder().start().await;
    let streams = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&streams);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] != true {
                return ResponseTemplate::new(200).set_body_json(support::complete("摘要"));
            }
            let mut streams = recorder.lock();
            let first = streams.is_empty();
            streams.push(body.to_string());
            drop(streams);
            let response = if first {
                support::tool_stream(vec![(
                    "call_1",
                    "bash",
                    serde_json::json!({"description":"Print test marker","command": "printf foreground-hi"}),
                )])
            } else {
                support::text_stream("完成")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.bash]\nforeground_after_secs=0\n[tools.job]\nenabled=false\n",
    )
    .await;
    let id = harness.session(SessionEngine::Standard).await;
    harness.prompt(&id, "运行命令").await;
    let follow_up = {
        let streams = streams.lock();
        streams.last().cloned().expect("工具结果会回灌给模型")
    };
    assert!(
        follow_up.contains("foreground-hi"),
        "命令输出应留在前台结果里：{follow_up}"
    );
    assert!(
        !follow_up.contains("exceeded the foreground threshold"),
        "job 关闭时超时命令不得自动后台化：{follow_up}"
    );
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn background_wait_survives_sixteen_foreground_commands() {
    use serde_json::json;
    use std::io::Write;
    use std::time::Duration;

    let upstream = MockServer::builder().start().await;
    let ids: Vec<_> = (0..16).map(|i| format!("short_{i}")).collect();
    let mut calls = vec![(
        "long",
        "bash",
        json!({"command":"read -r line < gate; printf '%s' \"$line\"; exit 7", "async":true, "description":"等待完成信号"}),
    )];
    for id in &ids {
        calls.push((
            id,
            "bash",
            json!({"command":format!("printf {id}"), "description":"执行短命令"}),
        ));
    }
    calls.push((
        "wait",
        "job",
        json!({"op":"wait", "job_id":"job_1", "terminal_only":true}),
    ));
    let tail = support::tool_stream(vec![(
        "tail",
        "job",
        json!({"op":"output", "job_id":"job_1"}),
    )]);
    support::mount_tool_rounds(&upstream, [support::tool_stream(calls), tail]).await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n",
    )
    .await;
    let gate = harness.root.path().join("work/gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    // 保持读端打开，即使子进程提前退出，发信号也不会阻塞在打开管道上。
    let mut signal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    let id = harness.session(SessionEngine::Standard).await;
    let mut events = harness.events.subscribe();
    let release = async {
        loop {
            if let SessionUpdate::ToolStarted { tool_call_id, .. } = events.recv().await.unwrap()
                && tool_call_id == "wait"
            {
                signal.write_all(b"long-job-done\n").unwrap();
                break;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(harness.prompt(&id, "等待后台任务"), release);
    })
    .await
    .unwrap();
    let loaded = harness.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .collect();
    assert_eq!(results.len(), 19);
    assert!(results.iter().all(|r| !r.is_error));
    assert!(results[17].content.contains("exit 7"));
    assert!(results[17].content.contains("long-job-done"));
    assert!(results[18].content.contains("long-job-done"));
    assert!(
        loaded
            .entries
            .iter()
            .all(|entry| entry.job_notice.is_none())
    );
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn background_job_finished_during_last_request_wakes_after_prompt_unlocks() {
    for engine in [SessionEngine::Standard, SessionEngine::ClmExperimental] {
        background_job_during_last_request(engine, moc_protocol::FinishReason::Stop, false).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn background_job_wake_can_be_cancelled_and_abnormal_finish_does_not_wake() {
    use moc_protocol::FinishReason;

    for (reason, cancel_wake) in [
        (FinishReason::Stop, true),
        (FinishReason::LoopDetected, false),
        (FinishReason::Length, false),
    ] {
        background_job_during_last_request(SessionEngine::Standard, reason, cancel_wake).await;
    }
}

#[cfg(unix)]
async fn background_job_during_last_request(
    engine: SessionEngine,
    finish_reason: moc_protocol::FinishReason,
    cancel_wake: bool,
) {
    let upstream = MockServer::builder().start().await;
    let streams = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&streams);
    let last_request = Arc::new(tokio::sync::Notify::new());
    let arrived = Arc::clone(&last_request);
    let gate = support::Gate::new();
    let response_gate = gate.clone();
    let wake_request = Arc::new(tokio::sync::Notify::new());
    let wake_arrived = Arc::clone(&wake_request);
    let wake_gate = support::Gate::new();
    let wake_response_gate = wake_gate.clone();
    let response_reason = finish_reason.clone();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let step = {
                let mut streams = recorder.lock();
                streams.push(body.to_string());
                streams.len()
            };
            let response = match step {
                1 => support::tool_stream(vec![(
                    "background",
                    "bash",
                    serde_json::json!({
                        "description": "Wait for the background completion signal",
                        "command": "read -r signal < gate; printf late-job-output",
                        "async": true,
                    }),
                )]),
                2 => {
                    arrived.notify_one();
                    response_gate.wait();
                    match response_reason {
                        moc_protocol::FinishReason::LoopDetected => support::text_stream(
                            &"反复检查现有情况，然后再次确认当前结果。".repeat(150),
                        ),
                        moc_protocol::FinishReason::Length => {
                            support::text_stream("本轮完成").replace("\"stop\"", "\"length\"")
                        }
                        _ => support::text_stream("本轮完成"),
                    }
                }
                _ => {
                    wake_arrived.notify_one();
                    if cancel_wake {
                        wake_response_gate.wait();
                    }
                    support::text_stream("已收到后台结果")
                }
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n[limits]\nmax_length_continues=0\n",
    )
    .await;
    let fifo = harness.root.path().join("work/gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let id = harness.session(engine).await;
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let prompt_session_id = id.clone();
    let prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: prompt_session_id,
                input: vec![InputPart::Text {
                    text: "启动后台任务".into(),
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
    // 最后一次请求已经发出才放行后台进程，且收到完成通知后才让前台提示收尾。
    // 两道屏障固定时序，确保本轮模型看不到结果、完成回调仍被提示锁挡住。
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        last_request.notified().await;
        tokio::fs::write(&fifo, "finish\n").await.unwrap();
        loop {
            if let SessionUpdate::JobFinished { job } = events.recv().await.unwrap() {
                assert_eq!(job.exit_code, Some(0));
                break;
            }
        }
    })
    .await
    .expect("后台任务应在前台最后一次模型请求期间完成");
    gate.open();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), prompt)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.finish_reason, finish_reason);
    if finish_reason != moc_protocol::FinishReason::Stop {
        // RPC 已完整收尾，再等一个通知窗口，确认没有自动接力的模型请求。
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(200),
                wake_request.notified()
            )
            .await
            .is_err(),
            "异常收尾不得补唤醒：{finish_reason:?}",
        );
        assert_eq!(streams.lock().len(), 2);
        harness.close().await;
        return;
    }
    assert_eq!(result.message.text(), "本轮完成");
    if cancel_wake {
        tokio::time::timeout(std::time::Duration::from_secs(5), wake_request.notified())
            .await
            .expect("后台提示应发起模型请求");
        let cancelled = harness
            .client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None,
            })
            .await
            .unwrap();
        // 先保存取消结果，失败时也必须放行 mock，避免测试清理阻塞。
        wake_gate.open();
        assert!(cancelled.cancelled, "session/cancel 应找到后台提示");
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let SessionUpdate::PromptFinished {
                message,
                finish_reason,
                ..
            } = events.recv().await.unwrap()
                && (if cancel_wake {
                    finish_reason == moc_protocol::FinishReason::Cancelled
                } else {
                    message.text() == "已收到后台结果"
                })
            {
                break;
            }
        }
    })
    .await
    .expect("提示解锁后应补唤醒并自动处理后台任务结果");
    let requests = streams.lock().clone();
    assert_eq!(requests.len(), 3, "完成通知应只触发一次补唤醒");
    let follow_up: Value = serde_json::from_str(&requests[2]).unwrap();
    let messages = follow_up["messages"].to_string();
    assert!(messages.contains("Background job job_1 "));
    assert!(messages.contains("late-job-output"));
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_manual_bash_reaps_process_and_unlocks_session() {
    let harness = Harness::new("http://127.0.0.1:1", "openai_chat", "").await;
    let id = harness.session(SessionEngine::Standard).await;
    let client = harness.client.clone();
    let session_id = id.clone();
    let mut events = harness.events.subscribe();
    let gate = harness.root.path().join("work/gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let execution = tokio::spawn(async move {
        client
            .call::<SessionBash>(BashParams {
                session_id,
                command: BashCommand::parse("!!printf '%s' $$ > manual.pid.pending; mv manual.pid.pending manual.pid; read -r input < gate").unwrap(),
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if matches!(
                events.recv().await.unwrap(),
                SessionUpdate::BashStarted { .. }
            ) {
                break;
            }
        }
        while !harness.root.path().join("work/manual.pid").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let pid: i32 = std::fs::read_to_string(harness.root.path().join("work/manual.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let rejected = harness
        .client
        .call::<SessionBash>(BashParams {
            session_id: id.clone(),
            command: BashCommand::parse("!printf should-not-run").unwrap(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        rejected.code(),
        Some(moc_protocol::RpcErrorCode::SessionBusy.code())
    );
    assert!(
        harness
            .client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None,
            })
            .await
            .unwrap()
            .cancelled
    );
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(2), execution)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.status, ToolStatus::Cancelled);
    // SAFETY: 信号 0 只检查本测试刚取消的 shell 进程。
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        bash(&harness, &id, "!printf ready-again")
            .await
            .result
            .content,
        "ready-again"
    );
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn model_kill_produces_no_notice_and_does_not_wake() {
    let upstream = MockServer::builder().start().await;
    let streams = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&streams);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let step = {
                let mut streams = recorder.lock();
                streams.push(body.to_string());
                streams.len()
            };
            let response = match step {
                1 => support::tool_stream(vec![(
                    "start_bg",
                    "bash",
                    serde_json::json!({
                        "description": "Start a persistent background sleep",
                        "command": "exec sleep 30",
                        "async": true,
                        "lifecycle": "persistent",
                    }),
                )]),
                2 => support::tool_stream(vec![(
                    "kill_bg",
                    "job",
                    serde_json::json!({"op": "kill", "job_id": "job_1"}),
                )]),
                3 => support::text_stream("已停止后台任务"),
                _ => support::text_stream("状态正常"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n",
    )
    .await;
    let id = harness.session(SessionEngine::Standard).await;
    let mut events = harness.events.subscribe();

    let result = harness.prompt(&id, "启动并立刻停止后台任务").await;
    assert_eq!(result.message.text(), "已停止后台任务");

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let SessionUpdate::JobFinished { job } = events.recv().await.unwrap()
                && job.job_id == "job_1"
            {
                assert_eq!(job.status, JobStatus::Killed);
                assert_eq!(job.signal, None);
                break;
            }
        }
    })
    .await
    .expect("ModelKill 应正常发出 JobFinished 事件");

    // 等待一个通知窗口，确认未触发任何补唤醒请求。
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(streams.lock().len(), 3, "ModelKill 不得触发空闲唤醒");

    // 下一轮用户输入中不应注入被模型主动停止任务的 notice。
    harness.prompt(&id, "确认状态").await;
    let requests = streams.lock().clone();
    assert_eq!(requests.len(), 4);
    assert!(
        !requests[3].contains("Background job job_1 "),
        "ModelKill 不得写入待送达通知：{}",
        requests[3]
    );
    let loaded = harness.load(&id).await;
    assert!(
        !loaded.entries.iter().any(|entry| entry
            .job_notice
            .as_ref()
            .is_some_and(|job| job.job_id == "job_1")),
        "ModelKill 不得在历史中产生 JobNotice"
    );
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn user_kill_records_notice_without_waking_and_delivers_on_next_prompt() {
    let upstream = MockServer::builder().start().await;
    let streams = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&streams);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let step = {
                let mut streams = recorder.lock();
                streams.push(body.to_string());
                streams.len()
            };
            let response = match step {
                1 => support::tool_stream(vec![(
                    "start_bg",
                    "bash",
                    serde_json::json!({
                        "description": "Start a persistent background service",
                        "command": "exec sleep 30",
                        "async": true,
                        "lifecycle": "persistent",
                    }),
                )]),
                2 => support::text_stream("后台服务已启动"),
                _ => support::text_stream("已同步用户停止结果"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n",
    )
    .await;
    let id = harness.session(SessionEngine::Standard).await;
    let first = harness.prompt(&id, "启动后台服务").await;
    assert_eq!(first.message.text(), "后台服务已启动");
    assert_eq!(streams.lock().len(), 2);

    // 用户经 RPC job/kill 停止：返回终态时 notices 必须已落定，且不触发空闲唤醒。
    let killed = harness
        .client
        .call::<JobKill>(JobTarget {
            session_id: id.clone(),
            job_id: "job_1".into(),
        })
        .await
        .unwrap();
    assert_eq!(killed.job.status, JobStatus::Killed);
    assert_eq!(killed.job.signal, None);

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(streams.lock().len(), 2, "UserKill 在会话空闲时不得唤醒模型");

    // 紧接下一次用户对话时同步送达，并写入带 JobInfo 的 JobNotice 供历史回放。
    let second = harness.prompt(&id, "继续下一步").await;
    assert_eq!(second.message.text(), "已同步用户停止结果");
    let requests = streams.lock().clone();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2].contains("Background job job_1 was stopped by the user"),
        "下次对话必须收到用户停止任务的上下文通知：{}",
        requests[2]
    );
    let loaded = harness.load(&id).await;
    assert!(
        loaded.entries.iter().any(|entry| {
            entry.job_notice.as_ref().is_some_and(|job| {
                job.job_id == "job_1" && job.status == JobStatus::Killed && job.signal.is_none()
            })
        }),
        "历史记录必须保留 UserKill 的 JobNotice 以便回放"
    );
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn foreground_bash_killed_by_user_reports_cancelled_status() {
    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .respond_with(move |_request: &wiremock::Request| {
            let step = {
                let mut count = counter.lock();
                *count += 1;
                *count
            };
            let response = if step == 1 {
                support::tool_stream(vec![(
                    "fg_call",
                    "bash",
                    serde_json::json!({
                        "description": "Wait on foreground command",
                        "command": "exec sleep 30",
                    }),
                )])
            } else {
                support::text_stream("命令已被停止")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n",
    )
    .await;
    let id = harness.session(SessionEngine::Standard).await;
    let mut events = harness.events.subscribe();
    let client = harness.client.clone();
    let prompt_session_id = id.clone();
    let prompt = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: prompt_session_id,
                input: vec![InputPart::Text {
                    text: "运行前台命令".into(),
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
            .unwrap()
    });

    let job_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let SessionUpdate::JobStarted { job } = events.recv().await.unwrap()
                && job.origin == JobOrigin::Foreground
            {
                break job.job_id;
            }
        }
    })
    .await
    .expect("应收到前台任务的 JobStarted 事件");

    let killed = harness
        .client
        .call::<JobKill>(JobTarget {
            session_id: id.clone(),
            job_id,
        })
        .await
        .unwrap();
    assert_eq!(killed.job.status, JobStatus::Killed);

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), prompt)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.message.text(), "命令已被停止");

    let finished_status = harness
        .updates
        .lock()
        .iter()
        .find_map(|update| match update {
            SessionUpdate::ToolFinished {
                tool_call_id,
                status,
                ..
            } if tool_call_id == "fg_call" => Some(*status),
            _ => None,
        })
        .expect("应发出 fg_call 的 ToolFinished 更新");
    assert_eq!(
        finished_status,
        ToolStatus::Cancelled,
        "前台 bash 被 job/kill 停止必须落为 ToolStatus::Cancelled"
    );

    let loaded = harness.load(&id).await;
    let tool = loaded
        .entries
        .iter()
        .find_map(|entry| {
            entry
                .tool
                .as_ref()
                .filter(|tool| tool.tool_call_id == "fg_call")
        })
        .expect("历史应记录 fg_call 工具结果");
    assert_eq!(tool.status, ToolStatus::Cancelled);
    harness.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn persistent_unexpected_exit_zero_and_external_signal_notify_and_wake() {
    let upstream = MockServer::builder().start().await;
    let streams = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&streams);
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let step = {
                let mut streams = recorder.lock();
                streams.push(body.to_string());
                streams.len()
            };
            let response = match step {
                1 => support::tool_stream(vec![(
                    "start_persistent",
                    "bash",
                    serde_json::json!({
                        "description": "Start a persistent worker waiting on gate",
                        "command": "read -r _ < persistent_gate",
                        "async": true,
                        "lifecycle": "persistent",
                    }),
                )]),
                2 => support::text_stream("常驻服务已启动"),
                3 => support::text_stream("已处理常驻意外退出"),
                4 => support::tool_stream(vec![(
                    "start_signaled",
                    "bash",
                    serde_json::json!({
                        "description": "Start a monitored job for external signal",
                        "command": "printf '%s' $$ > sig.pid.tmp && mv sig.pid.tmp sig.pid && exec sleep 30",
                        "async": true,
                    }),
                )]),
                5 => support::text_stream("监控任务已启动"),
                _ => support::text_stream("已处理信号终止"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let harness = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n",
    )
    .await;
    let gate = harness.root.path().join("work/persistent_gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let id = harness.session(SessionEngine::Standard).await;
    let mut events = harness.events.subscribe();

    // 1. persistent 未经主动停止以 exit 0 意外退出：仍写通知并自动唤醒模型。
    harness.prompt(&id, "启动常驻任务").await;
    tokio::fs::write(&gate, "done\n").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut saw_finished = false;
        let mut saw_wake = false;
        while !saw_finished || !saw_wake {
            match events.recv().await.unwrap() {
                SessionUpdate::JobFinished { job } if job.job_id == "job_1" => {
                    assert_eq!(job.lifecycle, JobLifecycle::Persistent);
                    assert_eq!(job.status, JobStatus::Exited);
                    assert_eq!(job.exit_code, Some(0));
                    assert_eq!(job.signal, None);
                    saw_finished = true;
                }
                SessionUpdate::PromptFinished { message, .. }
                    if message.text() == "已处理常驻意外退出" =>
                {
                    saw_wake = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("persistent 意外退出（含 exit 0）必须回报通知并唤醒");

    // 2. 外部信号 SIGTERM 杀死非主动停止任务：JobInfo.signal=Some("SIGTERM") 且通知体现信号名。
    // 仅此任务需要宿主 PID 和原生 wait 状态；不能向宿主上与沙盒内 $$ 同号的进程发信号。
    harness
        .client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id.clone(),
            permission: SessionPermission::Full,
            clear_grants: false,
            policy_version: None,
        })
        .await
        .unwrap();
    harness.prompt(&id, "启动外部信号测试任务").await;
    let pid_file = harness.root.path().join("work/sig.pid");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !pid_file.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("子进程应写出 sig.pid");
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 1);
    // SAFETY: 只查询进程组，确认目标是独立任务的组长。
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    // SAFETY: 仅向本测试启动的独立子进程发送 SIGTERM 验证外部信号终止上报。
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut saw_finished = false;
        let mut saw_wake = false;
        while !saw_finished || !saw_wake {
            match events.recv().await.unwrap() {
                SessionUpdate::JobFinished { job } if job.job_id == "job_2" => {
                    assert_eq!(job.status, JobStatus::Exited);
                    assert_eq!(job.exit_code, None);
                    assert_eq!(job.signal.as_deref(), Some("SIGTERM"));
                    saw_finished = true;
                }
                SessionUpdate::PromptFinished { message, .. }
                    if message.text() == "已处理信号终止" =>
                {
                    saw_wake = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("外部 SIGTERM 终止任务必须上报 signal 并唤醒");

    let requests = streams.lock().clone();
    assert_eq!(requests.len(), 6);
    assert!(
        requests[2].contains("Background job job_1 (persistent) exited unexpectedly (exit 0)"),
        "persistent 意外退出通知内容不符合预期：{}",
        requests[2]
    );
    assert!(
        requests[5].contains("terminated by SIGTERM"),
        "信号终止通知应明确体现 SIGTERM：{}",
        requests[5]
    );
    harness.close().await;
}
