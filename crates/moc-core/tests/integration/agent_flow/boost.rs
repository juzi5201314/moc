//! 本地模拟供应商。按请求顺序核对两棒、验收及失败恢复。
use super::*;
use moc_protocol::methods::*;

mod control;
mod plan;

fn task(id: &str) -> BoostStartParams {
    BoostStartParams {
        session_id: id.into(),
        input: vec![InputPart::Text {
            text: "ORIGINAL_TASK".into(),
        }],
    }
}
fn call(name: &str, args: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        support::tool_stream(vec![("decision", name, args)]),
        "text/event-stream",
    )
}
fn decision(action: &str) -> Value {
    match action {
        "again" => json!({"action":"again","gap":"missing boundary case"}),
        "finish" => {
            json!({"action":"finish","outcome":"incomplete","evidence":"checked boundary case"})
        }
        kind => json!({"action":"start","kind":kind,"context":"CONTEXT_FACT"}),
    }
}
fn report(text: &str) -> Value {
    json!({"report":text,"result":{"status":"done","findings":"tested","evidence":"source:42","remaining":""}})
}
async fn start(h: &Harness, id: &str) -> PromptResult {
    tokio::time::timeout(
        Duration::from_secs(12),
        h.client.call::<BoostStart>(task(id)),
    )
    .await
    .expect("接力未完成")
    .unwrap_or_else(|e| panic!("接力失败: {e:?}"))
}

#[tokio::test]
async fn serial_relay_is_scoped_and_rounds_require_distinct_children() {
    for (kind, limit, engine) in [
        ("code", 0, SessionEngine::Standard),
        ("investigate", 1, SessionEngine::ClmExperimental),
    ] {
        let upstream = MockServer::start().await;
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        mount_router(&upstream, move |body| {
            let mut seen = seen.lock();
            seen.push(body.clone());
            match seen.len() {
                1 => call("boost", decision(kind)),
                2 => call("yield", report("FIRST_REPORT")),
                3 => call("yield", report("IMPROVED_REPORT")),
                4 => call("boost", decision("again")),
                5 if limit == 0 => call("yield", report("REWORK")),
                6 if limit == 0 => call("yield", report("RECHECK")),
                5 | 7 => call("boost", decision("finish")),
                _ => text_response("ANSWER"),
            }
        })
        .await;
        let h = Harness::for_frontend(
            "tui",
            &upstream.uri(),
            &format!("[boost]\nmax_rounds={limit}"),
        )
        .await;
        let id = h.session(engine).await;
        let result = start(&h, &id).await;
        assert_eq!(result.message.text(), "ANSWER");
        let requests = bodies.lock().clone();
        assert_eq!(requests.len(), if limit == 0 { 8 } else { 6 });
        assert!(tool_names(&requests[0]).contains(&"boost"));
        for worker in &requests[1..=2] {
            assert!(worker.to_string().contains("ORIGINAL_TASK"));
            assert!(worker.to_string().contains("CONTEXT_FACT"));
            let tools = tool_names(worker);
            assert!(tools.contains(&"yield"));
            assert_eq!(tools.contains(&"edit"), kind == "code");
            assert!(!tools.contains(&"boost") && !tools.contains(&"spawn_agent"));
        }
        assert!(requests[2].to_string().contains("FIRST_REPORT"));
        assert!(
            requests[3].to_string().contains("IMPROVED_REPORT"),
            "{engine:?}: {}",
            requests[3]["messages"]
        );
        assert!(!tool_names(&requests[3]).contains(&"edit"));
        if limit == 0 {
            assert!(requests[4].to_string().contains("missing boundary case"));
        }
        let agents = h
            .client
            .call::<AgentList>(AgentListParams {
                session_id: id.clone(),
            })
            .await
            .unwrap()
            .agents;
        assert_eq!(agents.len(), if limit == 0 { 4 } else { 2 });
        assert!(
            agents
                .iter()
                .all(|a| a.parent_id == id && a.status == AgentStatus::Completed)
        );
        h.close().await;
    }
}

async fn snapshot(h: &Harness, id: &str) -> Box<SessionSnapshot> {
    let SessionAttachSnapshotPayload::Inline { snapshot } =
        support::attach_control(&h.client, id).await.snapshot
    else {
        panic!("测试快照不应分块")
    };
    snapshot
}

fn goal(id: &str, action: GoalAction) -> SessionGoalParams {
    SessionGoalParams {
        session_id: id.into(),
        action,
    }
}

fn suspended() -> moc_protocol::FinishReason {
    moc_protocol::FinishReason::Other("suspended".into())
}

async fn shake(h: &Harness, id: &str, expected: usize) {
    let result = h
        .client
        .call::<SessionShakeMedia>(SessionShakeMediaParams {
            session_id: id.into(),
        })
        .await
        .unwrap();
    assert_eq!(result.removed as usize, expected);
}

#[tokio::test]
async fn restart_resumes_only_the_unfinished_stage_and_drops_old_media() {
    for (interrupt, phase) in [
        (2, BoostPhase::Work),
        (3, BoostPhase::Improve),
        (4, BoostPhase::Verify),
        (5, BoostPhase::Answer),
    ] {
        let upstream = MockServer::start().await;
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        mount_router(&upstream, move |body| {
            let mut seen = seen.lock();
            seen.push(body.clone());
            let n = seen.len();
            if n == interrupt {
                return ResponseTemplate::new(503).set_body_string("上游暂不可用");
            }
            match n - usize::from(n > interrupt) {
                1 => call("boost", decision("investigate")),
                2 => call("yield", report("ORIGINAL_REPORT")),
                3 => call("yield", report("CORRECTED")),
                4 => call("boost", decision("finish")),
                _ => text_response("RESUMED"),
            }
        })
        .await;
        let h = Harness::with_roles(
            &upstream.uri(),
            "openai_chat",
            "test/vision:off",
            "inherit",
            "[providers.test.models.vision]\ncontext_window=100000\ninput=['text','image']",
        )
        .await;
        let id = h.session(SessionEngine::Standard).await;
        let mut params = task(&id);
        params.input.push(InputPart::Image {
            number: None,
            source: moc_llm::ImageSource::Url("https://example.invalid/old.png".into()),
            detail: None,
        });
        let result = h.client.call::<BoostStart>(params).await.unwrap();
        assert_eq!(result.finish_reason, suspended(), "{phase:?}");
        let cp = snapshot(&h, &id).await.boost.unwrap();
        assert_eq!(cp.phase, phase);
        assert!(cp.suspended.is_some());
        if let Some(child) = cp.worker.as_ref() {
            assert!(
                h.client
                    .call::<SessionRetry>(SessionRetryParams {
                        session_id: child.clone()
                    })
                    .await
                    .is_err()
            );
            assert!(message_agent(&h, &id, child, "禁止唤醒").await.is_err());
        }
        shake(&h, &id, if interrupt < 4 { 2 } else { 1 }).await;
        shake(&h, &id, 0).await;
        let h = h.restart().await;
        assert_eq!(snapshot(&h, &id).await.boost.as_ref(), Some(&cp));
        let result = super::suspension::retry_parent(&h, &id).await;
        assert_eq!(result.message.text(), "RESUMED");
        let requests = bodies.lock().clone();
        assert_eq!(requests.len(), 6, "{phase:?}");
        assert!(
            requests[..interrupt]
                .iter()
                .all(|b| b["messages"].to_string().contains("old.png"))
        );
        for body in &requests[interrupt..] {
            let messages = body["messages"].to_string();
            assert!(!messages.contains("old.png"), "{phase:?}");
            assert!(messages.contains("ORIGINAL_TASK"));
        }
        let snap = snapshot(&h, &id).await;
        assert!(snap.boost.is_none());
        let children = h
            .client
            .call::<AgentList>(AgentListParams {
                session_id: id.clone(),
            })
            .await
            .unwrap()
            .agents;
        assert_eq!(children.len(), 2);
        assert!(children.iter().any(|a| Some(&a.id) == cp.worker.as_ref()));
        if let Some(b) = cp.improver {
            assert!(children.iter().any(|a| a.id == b));
        }
        h.close().await;
    }
}

async fn hold(h: &Harness, id: &str, held: bool) {
    h.client
        .call::<SessionContinuationHold>(SessionContinuationHoldParams {
            session_id: id.into(),
            held,
        })
        .await
        .unwrap();
}
#[tokio::test]
async fn suspended_root_excludes_goal_and_abandon_is_idle_id_bound_and_durable() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    mount_router(&upstream, move |body| {
        if seen.load(Ordering::SeqCst) < 4 {
            assert!(!body["messages"].to_string().contains("<goal_context>"));
        }
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 | 2 => call("boost", decision("code")),
            1 | 3 => ResponseTemplate::new(503),
            _ => text_response("ORDINARY"),
        }
    })
    .await;
    let h = harness(&upstream).await;
    let id = h.session(SessionEngine::Standard).await;
    hold(&h, &id, true).await;
    h.client
        .call::<SessionGoal>(goal(
            &id,
            GoalAction::Create {
                objective: "PAUSED_OBJECTIVE".into(),
            },
        ))
        .await
        .unwrap();
    assert!(h.client.call::<BoostStart>(task(&id)).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    h.client
        .call::<SessionGoal>(goal(&id, GoalAction::Pause))
        .await
        .unwrap();
    hold(&h, &id, false).await;
    assert_eq!(start(&h, &id).await.finish_reason, suspended());
    let h = h.restart().await;
    let snap = snapshot(&h, &id).await;
    assert!(snap.main_operation_id.is_none());
    let a = snap.boost.unwrap();
    let abandon = BoostAbandonParams {
        session_id: id.clone(),
        task_id: a.task_id.clone(),
    };
    assert!(
        h.client
            .call::<SessionGoal>(goal(&id, GoalAction::Resume))
            .await
            .is_err()
    );
    assert!(h.client.call::<BoostStart>(task(&id)).await.is_err());
    for _ in 0..2 {
        h.client
            .call::<BoostAbandon>(abandon.clone())
            .await
            .unwrap();
    }
    let h = h.restart().await;
    let snap = snapshot(&h, &id).await;
    assert!(
        snap.boost.is_none() && snap.recoverable.is_none(),
        "{:?}",
        snap.recoverable
    );
    assert!(
        h.client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone()
            })
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    hold(&h, &id, true).await;
    h.client
        .call::<SessionGoal>(goal(&id, GoalAction::Resume))
        .await
        .unwrap();
    h.client
        .call::<SessionGoal>(goal(&id, GoalAction::Pause))
        .await
        .unwrap();
    hold(&h, &id, false).await;
    assert_eq!(start(&h, &id).await.finish_reason, suspended());
    let b = snapshot(&h, &id).await.boost.unwrap();
    assert_ne!(a.task_id, b.task_id);
    h.client.call::<BoostAbandon>(abandon).await.unwrap();
    assert_eq!(snapshot(&h, &id).await.boost.as_ref(), Some(&b));
    h.client
        .call::<BoostAbandon>(BoostAbandonParams {
            session_id: id.clone(),
            task_id: b.task_id,
        })
        .await
        .unwrap();
    assert_eq!(h.prompt(&id, "ordinary").await.message.text(), "ORDINARY");
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    h.close().await;
}

#[tokio::test]
async fn ptc_only_commits_a_single_successful_decision_after_script_exit() {
    assert!(support::require_moc_bin("Boost PTC 接力"));
    let upstream = MockServer::start().await;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    mount_router(&upstream, move |body| {
        let mut requests = seen.lock();
        requests.push(body.clone());
        let route = format!("await tools.boost({});", decision("investigate"));
        let code = match requests.len() {
            1 => format!("{route} throw new Error('discard');"),
            2 => format!("{route} {route}"),
            3 => route,
            4 => format!("await tools.yield({});", report("PTC_FIRST")),
            5 => format!("await tools.yield({});", report("PTC_SECOND")),
            6 => format!("await tools.boost({});", decision("finish")),
            _ => return text_response("PTC_DONE"),
        };
        call("execute", json!({"code":code,"description":"提交阶段结果"}))
    })
    .await;
    let h = harness(&upstream).await;
    let id = h.session(SessionEngine::Ptc).await;
    let result = start(&h, &id).await;
    assert_eq!(result.message.text(), "PTC_DONE");
    let requests = bodies.lock().clone();
    assert_eq!(requests.len(), 7);
    for r in &requests[..3] {
        assert_eq!(tool_names(r), ["execute"]);
        assert!(r.to_string().contains("Choose code only"));
    }
    assert!(requests[4].to_string().contains("PTC_FIRST"));
    assert!(requests[5].to_string().contains("PTC_SECOND"));
    assert_eq!(
        h.client
            .call::<AgentList>(AgentListParams { session_id: id })
            .await
            .unwrap()
            .agents
            .len(),
        2
    );
    h.close().await;
}

#[tokio::test]
async fn second_worker_only_images_can_be_shaken_twice_across_restarts() {
    use base64::Engine as _;
    let upstream = MockServer::start().await;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    mount_router(&upstream, move |body| {
        let mut requests = seen.lock();
        requests.push(body.clone());
        match requests.len() {
            1 => call("boost", decision("investigate")),
            2 => call("yield", report("PRIOR_RESULT")),
            3 => call("read", json!({"path":"a.png"})),
            4 | 6 => ResponseTemplate::new(503),
            5 => call("read", json!({"path":"b.png"})),
            7 => call("yield", report("CHECKED_RESULT")),
            8 => call("boost", decision("finish")),
            _ => text_response("DONE"),
        }
    })
    .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/vision:off",
        "inherit",
        "[providers.test.models.vision]\ncontext_window=100000\ninput=['text','image']",
    )
    .await;
    let png=base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    for path in ["a.png", "b.png"] {
        std::fs::write(h.root.path().join("work").join(path), &png).unwrap();
    }
    let id = h.session(SessionEngine::Standard).await;
    let mut result = start(&h, &id).await;
    let mut h = h;
    let mut improver = None;
    for _ in 0..2 {
        assert_eq!(result.finish_reason, suspended());
        let cp = snapshot(&h, &id).await.boost.unwrap();
        assert_eq!(cp.phase, BoostPhase::Improve);
        if let Some(previous) = improver.replace(cp.improver.unwrap()) {
            assert_eq!(improver.as_ref(), Some(&previous));
        }
        shake(&h, &id, 1).await;
        shake(&h, &id, 0).await;
        h = h.restart().await;
        support::attach_control(&h.client, &id).await;
        result = super::suspension::retry_parent(&h, &id).await;
    }
    assert_eq!(result.message.text(), "DONE");
    let requests = bodies.lock().clone();
    assert_eq!(requests.len(), 9);
    for (index, req) in requests.iter().enumerate() {
        assert_eq!(
            req["messages"].to_string().contains("data:image/"),
            matches!(index, 3 | 5),
            "第 {} 个请求的图片不符",
            index + 1
        );
    }
    h.close().await;
}

async fn jobs(h: &Harness, id: &str) -> Vec<JobInfo> {
    h.client
        .call::<JobList>(JobListParams {
            session_id: id.into(),
            tail_lines: None,
        })
        .await
        .unwrap()
        .jobs
}

#[cfg(unix)]
#[tokio::test]
async fn verification_commands_cannot_detach_and_stop_only_cancels_this_turn() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    mount_router(&upstream,move |_| match seen.fetch_add(1,Ordering::SeqCst) {
        0=>call("bash",json!({"command":"sleep 30","description":"保留无关作业","async":true,"lifecycle":"persistent"})),
        1=>text_response("已有作业"),
        2=>call("boost",decision("investigate")),
        3|4=>call("yield",report("CHECKED")),
        5=>call("bash",json!({"command":"sleep 10","description":"拒绝后台化","async":true})),
        6=>call("bash",json!({"command":"sleep 20","description":"前台核对"})),
        _=>text_response("意外唤醒"),
    }).await;
    let h = Harness::for_frontend(
        "tui",
        &upstream.uri(),
        "[tools.bash]\nforeground_after_secs=0",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "先启动已有作业").await;
    let client = h.client.clone();
    let params = task(&id);
    let running = tokio::spawn(async move { client.call::<BoostStart>(params).await });
    let foreground = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(job) = jobs(&h, &id)
                .await
                .into_iter()
                .find(|j| j.command == "sleep 20")
            {
                break job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(foreground.origin, JobOrigin::Foreground);
    assert!(
        h.client
            .call::<JobBackground>(JobTarget {
                session_id: id.clone(),
                job_id: foreground.job_id
            })
            .await
            .is_err()
    );
    let cp = snapshot(&h, &id).await.boost.unwrap();
    assert!(
        h.client
            .call::<BoostAbandon>(BoostAbandonParams {
                session_id: id.clone(),
                task_id: cp.task_id
            })
            .await
            .is_err()
    );
    assert!(
        h.client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: id.clone(),
                operation_id: None
            })
            .await
            .unwrap()
            .cancelled
    );
    let _outcome = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap();
    assert!(snapshot(&h, &id).await.boost.is_none());
    let list = jobs(&h, &id).await;
    assert!(!list.iter().any(|j| j.command == "sleep 10"));
    assert!(
        list.iter()
            .any(|j| j.command == "sleep 30" && !j.status.is_terminal())
    );
    assert!(
        !list
            .iter()
            .any(|j| j.command == "sleep 20" && !j.status.is_terminal())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    h.client
        .call::<SessionPause>(SessionPauseParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert!(jobs(&h, &id).await.iter().all(|j| j.status.is_terminal()));
    h.close().await;
}

#[tokio::test]
async fn history_branches_never_rearm_workers_and_invalid_reports_do_not_transfer() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    mount_router(&upstream, move |_| {
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 => call("boost", decision("investigate")),
            1 => call("write", json!({"path":"forbidden.txt","content":"NO"})),
            2 => call("yield", json!({"report":"missing structured result"})),
            _ => text_response("not a delivery"),
        }
    })
    .await;
    let h = harness(&upstream).await;
    let id = h.session(SessionEngine::Standard).await;
    for text in ["", "/ask nested", "/boost nested"] {
        assert!(
            h.client
                .call::<BoostStart>(BoostStartParams {
                    session_id: id.clone(),
                    input: vec![InputPart::Text { text: text.into() }]
                })
                .await
                .is_err()
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(h.client.call::<BoostStart>(task(&id)).await.is_err());
    assert!(snapshot(&h, &id).await.boost.is_none());
    assert!(!h.root.path().join("work/forbidden.txt").exists());
    let agents = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: id.clone(),
        })
        .await
        .unwrap()
        .agents;
    assert_eq!(agents.len(), 1);
    let loaded = h.load(&id).await;
    let decision = loaded
        .entries
        .iter()
        .find(|e| e.message.tool_calls().any(|c| c.name == "boost"))
        .unwrap()
        .id
        .clone();
    let fork = h
        .client
        .call::<SessionFork>(SessionForkParams {
            session_id: id.clone(),
            entry_id: Some(decision.clone()),
            title: None,
        })
        .await
        .unwrap();
    assert!(snapshot(&h, &fork.session.id).await.boost.is_none());
    h.client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: id.clone(),
            entry_id: decision,
            omit_auxiliary: false,
            max_entries: None,
        })
        .await
        .unwrap();
    assert!(snapshot(&h, &id).await.boost.is_none());
    assert!(
        h.client
            .call::<AgentList>(AgentListParams {
                session_id: id.clone()
            })
            .await
            .unwrap()
            .agents
            .is_empty()
    );
    let h = h.restart().await;
    assert!(snapshot(&h, &id).await.boost.is_none());
    assert_eq!(
        h.prompt(&id, "ordinary").await.message.text(),
        "not a delivery"
    );
    h.close().await;
}

#[tokio::test]
async fn early_answers_are_not_committed_and_each_role_uses_its_own_model() {
    let lead = MockServer::start().await;
    let workers = MockServer::start().await;
    let n = AtomicUsize::new(0);
    mount_router(&lead, move |_| match n.fetch_add(1, Ordering::SeqCst) {
        0 | 2 => text_response("UNVERIFIED_ANSWER"),
        1 => call("boost", decision("code")),
        3 => call("boost", decision("finish")),
        _ => text_response("VERIFIED"),
    })
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    mount_router(&workers, move |body| {
        seen.lock().push(body.clone());
        call("yield", report("ROLE_RESULT"))
    })
    .await;
    let h=Harness::new(&lead.uri(),"openai_chat",&format!("[providers.alternate]\napi='openai_chat'\napi_key=''\nbase_url='{}/v1'\nmax_concurrency=1\n[providers.alternate.models.first]\n[providers.alternate.models.second]",workers.uri())).await;
    let dir = h.root.path().join("work/.moc");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"),"[models.roles]\nboost_worker='alternate/first:off'\nboost_improver='alternate/second:high'").unwrap();
    let id = h.session(SessionEngine::Standard).await;
    let result = start(&h, &id).await;
    assert_eq!(result.message.text(), "VERIFIED");
    let sent = requests.lock().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["model"], "first");
    assert_eq!(sent[1]["model"], "second");
    let agents = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: id.clone(),
        })
        .await
        .unwrap()
        .agents;
    assert!(
        agents.iter().any(|a| a.model == "alternate/second:high"),
        "{agents:?}"
    );
    assert!(
        !h.load(&id)
            .await
            .entries
            .iter()
            .any(|e| e.message.text().contains("UNVERIFIED_ANSWER"))
    );
    assert!(!format!("{:?}", h.updates.lock()).contains("UNVERIFIED_ANSWER"));
    h.close().await;
}
