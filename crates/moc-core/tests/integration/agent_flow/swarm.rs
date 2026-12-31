//! 只用本机模拟供应商，验证跨会话派单、按角色选模与真实停轮。

use super::*;
use moc_protocol::methods::*;

fn call(id: &str, name: &str, args: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        support::tool_stream(vec![(id, name, args)]),
        "text/event-stream",
    )
}

fn add(name: &str, kind: &str) -> ResponseTemplate {
    call(
        name,
        "swarm",
        json!({"action":"add","name":name,"kind":kind,"group":"parser",
        "task":format!("{name} assignment"),"writes":[],"dependencies":"AST contract","acceptance":"independent evidence"}),
    )
}

async fn board(h: &Harness, id: &str) -> SwarmBoard {
    h.client
        .call::<SwarmView>(SwarmViewParams {
            session_id: id.into(),
        })
        .await
        .unwrap()
        .board
        .unwrap()
}

fn control(b: &SwarmBoard, action: SwarmAction) -> SwarmControlParams {
    SwarmControlParams {
        session_id: b.summary.root_id.clone(),
        swarm_id: b.summary.swarm_id.clone(),
        version: b.summary.version,
        action,
    }
}

fn task(id: &str) -> SwarmStartParams {
    SwarmStartParams {
        session_id: id.into(),
        input: vec![InputPart::Text {
            text: "修复解析器并独立验收".into(),
        }],
    }
}

async fn wait_for(h: &Harness, id: &str, done: impl Fn(&SwarmBoard) -> bool) -> SwarmBoard {
    let mut events = h.events.subscribe();
    let mut b = board(h, id).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !done(&b) {
            let _ = events.recv().await.unwrap();
            b = board(h, id).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("蜂群未达到预期：{b:?}"));
    b
}

#[tokio::test]
async fn paused_worker_resumes_alone_and_new_groups_cannot_use_old_history() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let busy = Arc::new(tokio::sync::Notify::new());
    let started = busy.clone();
    mount_router(&upstream, move |_| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 | 4 => add("author", "execute"),
            1 | 5 => call("submit", "swarm", json!({"action":"submit"})),
            2 => {
                started.notify_one();
                text_response("not delivered").set_delay(Duration::from_secs(30))
            }
            3 => call("rest", "swarm_wait", json!({})),
            _ => text_response("unexpected"),
        }
    })
    .await;
    let h = Harness::for_frontend("tui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    let live = h
        .client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap()
        .board
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), busy.notified())
        .await
        .unwrap();
    let result = h
        .client
        .call::<SessionPause>(SessionPauseParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(result.paused_agents, 1);
    let paused = board(&h, &id).await;
    assert!(paused.summary.paused && paused.members[1].suspended);
    let h = h.restart_for("webui").await;
    let attached = support::attach_control(&h.client, &id).await;
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("测试快照过大")
    };
    assert_eq!(snapshot.recoverable.unwrap().suspended_agents, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 3, "重连不主动请求供应商");
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let ready = wait_for(&h, &id, |b| {
        !b.members[1].suspended
            && b.members[1].steps > 0
            && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(ready.members[1].session_id, live.members[1].session_id);
    assert_eq!(ready.summary.head, 1, "不重发简报");
    assert_eq!(calls.load(Ordering::SeqCst), 4, "不重跑协调者");
    let old = ready.members[1].session_id.clone().unwrap();
    h.client
        .call::<SwarmControl>(control(&ready, SwarmAction::Off))
        .await
        .unwrap();
    assert_eq!(board(&h, &old).await.summary.phase, SwarmPhase::Off);
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let fresh = board(&h, &id).await;
    assert_ne!(fresh.summary.swarm_id, live.summary.swarm_id);
    assert!(fresh.members[1].session_id.is_none());
    assert_eq!(fresh.summary.head, 0);
    assert!(
        h.client
            .call::<SwarmMessages>(SwarmMessagesParams {
                session_id: id.clone(),
                swarm_id: live.summary.swarm_id.clone(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    assert!(
        h.client
            .call::<SwarmControl>(control(&live, SwarmAction::Off))
            .await
            .is_err()
    );
    let first = h
        .load(&id)
        .await
        .entries
        .into_iter()
        .find(|e| e.message.role == moc_protocol::Role::User)
        .unwrap();
    h.client
        .call::<SessionRewind>(SessionRewindParams {
            session_id: id.clone(),
            entry_id: first.id,
            omit_auxiliary: false,
            max_entries: None,
        })
        .await
        .unwrap();
    assert!(
        h.client
            .call::<SwarmView>(SwarmViewParams {
                session_id: id.clone()
            })
            .await
            .unwrap()
            .board
            .is_none()
    );
    assert!(
        h.client
            .call::<SwarmView>(SwarmViewParams { session_id: old })
            .await
            .unwrap()
            .board
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    h.close().await;
}

#[tokio::test]
async fn nested_ptc_and_clm_keep_role_gates_and_stop_on_submission() {
    for engine in [
        moc_protocol::SessionEngine::Ptc,
        moc_protocol::SessionEngine::ClmExperimental,
    ] {
        let upstream = MockServer::start().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let calls = counter.clone();
        mount_router(&upstream,move |_| {
            let n = calls.fetch_add(1,Ordering::SeqCst);
            if engine==moc_protocol::SessionEngine::Ptc {
                return match n {
                    0 => call("draft", "execute", json!({"description":"校验权限并提交蜂群初始分工", "code":r#"
                        try { await tools.spawn_agent({task:'no',role:'explore'}); throw new Error('agent scope bypassed'); }
                        catch(e) { if (!e.code) throw e; }
                        await tools.swarm({action:'add',name:'author',kind:'execute',group:'parser',task:'verify',writes:[],dependencies:'AST',acceptance:'tests'});
                        await tools.swarm({action:'submit'});
                    "#})),
                    1 => call("rest", "execute", json!({"description":"等待板上下一次点名", "code":"await tools.swarm_wait({});"})),
                    _ => text_response("unexpected"),
                };
            }
            match n {
                0=>add("author","execute"),
                1=>call("submit","swarm",json!({"action":"submit"})),
                2=>call("rest","swarm_wait",json!({})),
                _=>text_response("unexpected"),
            }
        }).await;
        let h =
            Harness::for_frontend("tui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
        let id = h.session(engine).await;
        h.client.call::<SwarmStart>(task(&id)).await.unwrap();
        let pending = board(&h, &id).await;
        assert_eq!(
            pending.summary.phase,
            SwarmPhase::Pending,
            "{engine:?}: {:?}",
            support::tool_result_texts(&h.load(&id).await)
        );
        h.client
            .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
            .await
            .unwrap();
        let live = wait_for(&h, &id, |b| {
            b.members[1].steps > 0 && b.members[1].status == SwarmStatus::Waiting
        })
        .await;
        assert_eq!(
            counter.load(Ordering::SeqCst),
            if engine == moc_protocol::SessionEngine::Ptc {
                2
            } else {
                3
            }
        );
        h.client
            .call::<SwarmControl>(control(&live, SwarmAction::Off))
            .await
            .unwrap();
        h.close().await;
    }
}
#[tokio::test]
async fn approvals_survive_restart_and_only_fresh_unattended_submission_autostarts() {
    for mode in [
        SessionAutonomy::Default,
        SessionAutonomy::DontAsk,
        SessionAutonomy::Unattended,
    ] {
        let upstream = MockServer::start().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        mount_router(&upstream, move |body| {
            requests.lock().push(body.clone());
            match counter.fetch_add(1, Ordering::SeqCst) {
                0 => add("author", "execute"),
                1 => call("submit", "swarm", json!({"action":"submit"})),
                2 => call("sleep", "swarm_wait", json!({})),
                _ => text_response("unexpected"),
            }
        })
        .await;
        let h = Harness::for_frontend("tui", &upstream.uri(), "[providers.test.models.worker]\n[providers.test.models.override]\n[swarm]\nrequire_approval=true\n[swarm.models]\nexecute='test/worker:off'").await;
        let id = h.session(moc_protocol::SessionEngine::Standard).await;
        h.client
            .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                session_id: id.clone(),
                autonomy: mode,
            })
            .await
            .unwrap();
        assert!(
            h.client
                .call::<SwarmView>(SwarmViewParams {
                    session_id: id.clone()
                })
                .await
                .unwrap()
                .board
                .is_none()
        );
        h.client.call::<SwarmStart>(task(&id)).await.unwrap();
        let draft = board(&h, &id).await;
        assert_eq!(
            draft.members.len(),
            2,
            "{:?}",
            support::tool_result_texts(&h.load(&id).await)
        );
        assert_eq!(draft.members[1].source, "settings");
        let h = if mode != SessionAutonomy::Unattended {
            assert_eq!(draft.summary.phase, SwarmPhase::Pending);
            assert!(draft.members[1].session_id.is_none());
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            h.client
                .call::<SessionSetAutonomy>(SessionSetAutonomyParams {
                    session_id: id.clone(),
                    autonomy: SessionAutonomy::Unattended,
                })
                .await
                .unwrap();
            let h = h.restart_for("webui").await;
            support::attach_control(&h.client, &id).await;
            assert_eq!(board(&h, &id).await.summary, draft.summary);
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            let per_kind = h
                .client
                .call::<SwarmControl>(control(
                    &draft,
                    SwarmAction::KindModel {
                        kind: SwarmKind::Execute,
                        model: "test/worker:off".into(),
                    },
                ))
                .await
                .unwrap()
                .board
                .unwrap();
            assert_eq!(per_kind.members[1].source, "group");
            assert!(
                h.client
                    .call::<SwarmControl>(control(
                        &per_kind,
                        SwarmAction::Model {
                            name: "author".into(),
                            model: "test/missing:off".into()
                        }
                    ))
                    .await
                    .is_err()
            );
            let updated = h
                .client
                .call::<SwarmControl>(control(
                    &per_kind,
                    SwarmAction::Model {
                        name: "author".into(),
                        model: "test/override:off".into(),
                    },
                ))
                .await
                .unwrap()
                .board
                .unwrap();
            assert_eq!(updated.members[1].source, "member");
            assert!(
                h.client
                    .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
                    .await
                    .is_err()
            );
            let approve = control(&updated, SwarmAction::Approve);
            let (a, b) = tokio::join!(
                h.client.call::<SwarmControl>(approve.clone()),
                h.client.call::<SwarmControl>(approve)
            );
            assert_ne!(
                a.is_ok(),
                b.is_ok(),
                "重复确认只有一个请求可以成功：{a:?} {b:?}"
            );
            h
        } else {
            h
        };
        let running = wait_for(&h, &id, |b| {
            b.members[1].steps == 1 && b.members[1].status == SwarmStatus::Waiting
        })
        .await;
        assert_eq!(
            running.summary.automatic,
            mode == SessionAutonomy::Unattended
        );
        assert_eq!(running.summary.head, 1);
        let child = running.members[1].session_id.as_ref().unwrap();
        assert_eq!(
            board(&h, child).await.summary.swarm_id,
            running.summary.swarm_id
        );
        assert!(
            h.client
                .call::<AgentMessage>(AgentMessageParams {
                    session_id: id.clone(),
                    target: child.clone(),
                    message: "bypass".into(),
                    from_user: true
                })
                .await
                .is_err()
        );
        let off = h
            .client
            .call::<SwarmControl>(control(&running, SwarmAction::Off))
            .await
            .unwrap();
        assert!(off.read_only);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let skills = h
            .client
            .call::<SkillsList>(SkillsListParams {
                session_id: Some(id.clone()),
                cwd: None,
            })
            .await
            .unwrap();
        assert!(!skills.skills.iter().any(|s| s.name.starts_with("swarm")));
        {
            let requests = seen.lock();
            assert_eq!(
                requests[2]["model"],
                if mode == SessionAutonomy::Unattended {
                    "worker"
                } else {
                    "override"
                }
            );
            assert!(requests[0].to_string().contains("swarm-pane"));
            assert!(!tool_names(&requests[0]).contains(&"post_message"));
            assert!(
                !tool_names(&requests[2])
                    .iter()
                    .any(|n| matches!(*n, "yield" | "spawn_agent" | "ask"))
            );
        }
        h.close().await;
    }
}

#[tokio::test]
async fn direct_review_handoff_wakes_coordinator_without_agent_results() {
    let upstream = MockServer::start().await;
    let lead = AtomicUsize::new(0);
    let author = AtomicUsize::new(0);
    let review = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        match body["model"].as_str().unwrap() {
            "author" => match author.fetch_add(1, Ordering::SeqCst) {
                0 => call(
                    "request",
                    "post_message",
                    json!({"text":"@REVIEWER [review] check #1"}),
                ),
                _ => call("park-author", "swarm_wait", json!({})),
            },
            "reviewer" => match review.fetch_add(1, Ordering::SeqCst) {
                0 => call("park", "swarm_wait", json!({})),
                1 => call("inspect", "read_board", json!({})),
                2 => call(
                    "answer",
                    "post_message",
                    json!({"text":"@coordinator [done] verified #3"}),
                ),
                _ => call("park-again", "swarm_wait", json!({})),
            },
            _ => match lead.fetch_add(1, Ordering::SeqCst) {
                0 => add("author", "execute"),
                1 => add("reviewer", "review"),
                2 => call("submit", "swarm", json!({"action":"submit"})),
                3 => call("results", "read_board", json!({})),
                4 => call("done", "post_message", json!({"text":"[done] accepted #4"})),
                _ => text_response("已独立验收"),
            },
        }
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), &format!("[providers.test.models.author]\n[providers.audit]\napi='openai_chat'\nbase_url='{}/v1'\n[providers.audit.models.reviewer]\n[swarm]\nrequire_approval=true\n[swarm.models]\nexecute='test/author:off'\nreview='audit/reviewer:off'",upstream.uri())).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap();
    let complete = wait_for(&h, &id, |b| {
        b.summary.phase == SwarmPhase::Complete
            && b.members.iter().all(|m| m.status == SwarmStatus::Waiting)
    })
    .await;
    let page = h
        .client
        .call::<SwarmMessages>(SwarmMessagesParams {
            session_id: id.clone(),
            swarm_id: complete.summary.swarm_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 5);
    assert_eq!(page.messages[2].recipients, ["reviewer"]);
    assert_eq!(page.messages[3].recipients, ["coordinator"]);
    assert_eq!(complete.members[2].processed, 3);
    assert!(
        !h.updates
            .lock()
            .iter()
            .any(|u| matches!(u, SessionUpdate::AgentResult { .. }))
    );
    assert!(
        h.load(&id)
            .await
            .entries
            .iter()
            .any(|e| e.message.text() == "已独立验收")
    );
    h.close().await;
}

/// 只在推进定时器时冻结时钟；模拟供应商的本机 HTTP 与超时仍使用正常时钟。
async fn advance_watch() {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(181)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn monitor_checks_silently_and_escalates_an_unanswered_nudge() {
    let upstream = MockServer::start().await;
    let monitor = Arc::new(AtomicUsize::new(0));
    let calls = monitor.clone();
    let lead = AtomicUsize::new(0);
    mount_router(&upstream, move |body| {
        match body["model"].as_str().unwrap() {
            "watch" => {
                assert!(body.to_string().contains("swarm-monitor"));
                assert!(
                    !tool_names(body)
                        .iter()
                        .any(|n| matches!(*n, "bash" | "write" | "spawn_agent"))
                );
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => call(
                        "nudge",
                        "post_message",
                        json!({"text":"[stall] @worker check #1"}),
                    ),
                    2 => call(
                        "escalate",
                        "post_message",
                        json!({"text":"[stall] @coordinator unanswered #2"}),
                    ),
                    _ => text_response("idle"),
                }
            }
            "worker" => text_response("idle"),
            _ => match lead.fetch_add(1, Ordering::SeqCst) {
                0 => add("worker", "execute"),
                1 => call("submit", "swarm", json!({"action":"submit"})),
                2 => call("done", "post_message", json!({"text":"[done] reviewed #3"})),
                _ => text_response("已确认"),
            },
        }
    })
    .await;
    let h = Harness::for_frontend("tui",&upstream.uri(),"[providers.test.models.worker]\n[providers.test.models.watch]\n[swarm]\nmax_members=1\nrequire_approval=true\n[swarm.models]\nexecute='test/worker:off'\nmonitor='test/watch:off'").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let draft = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
        .await
        .unwrap();
    wait_for(&h, &id, |b| {
        b.members[1].steps == 1 && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(monitor.load(Ordering::SeqCst), 0);
    advance_watch().await;
    let mut last = wait_for(&h, &id, |b| {
        b.summary.head == 2
            && b.members[1].steps == 2
            && b.members.iter().all(|m| m.status == SwarmStatus::Waiting)
    })
    .await;
    for _ in 0..2 {
        advance_watch().await;
        last = wait_for(&h, &id, |b| b.summary.revision > last.summary.revision).await;
        assert_eq!(
            monitor.load(Ordering::SeqCst),
            2,
            "两次静默检查不应请求模型"
        );
    }
    advance_watch().await;
    let done = wait_for(&h, &id, |b| {
        b.summary.phase == SwarmPhase::Complete
            && b.members.iter().all(|m| m.status == SwarmStatus::Waiting)
    })
    .await;
    assert_eq!(done.summary.head, 4);
    assert_eq!(done.members.len(), 3, "辅助角色不占任务名额");
    advance_watch().await;
    assert_eq!(board(&h, &id).await.summary, done.summary);
    assert_eq!(monitor.load(Ordering::SeqCst), 4);
    h.close().await;
}

#[tokio::test]
async fn quota_rejection_keeps_the_brief_and_waits_for_explicit_recovery() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    mount_router(&upstream, move |body| {
        match counter.fetch_add(1, Ordering::SeqCst) {
            0 => add("worker", "execute"),
            1 => call("submit", "swarm", json!({"action":"submit"})),
            2 => ResponseTemplate::new(429).set_body_json(json!({"error":{
                "type":"insufficient_quota", "code":"insufficient_quota", "message":"quota exceeded"
            }})),
            3 => {
                assert_eq!(body["model"], "replacement");
                call("ready", "post_message", json!({"text":"resumed"}))
            }
            _ => text_response("idle"),
        }
    })
    .await;
    let h = Harness::for_frontend(
        "webui",
        &upstream.uri(),
        "[providers.test.models.replacement]\n[swarm]\nrequire_approval=true",
    )
    .await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let draft = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
        .await
        .unwrap();
    let blocked = wait_for(&h, &id, |b| b.members[1].suspended).await;
    assert!(
        blocked.members[1]
            .reason
            .as_deref()
            .unwrap()
            .contains("429")
    );
    h.client
        .call::<SwarmControl>(control(
            &blocked,
            SwarmAction::Model {
                name: "worker".into(),
                model: "test/replacement:off".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "未恢复前不能自动切换供应商或重试"
    );
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let ready = wait_for(&h, &id, |b| {
        b.summary.head == 2 && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(blocked.members[1].session_id, ready.members[1].session_id);
    assert_eq!(ready.members[1].model, "test/replacement:off");
    assert!(!ready.members[1].suspended);
    assert!(
        h.client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: id.clone()
            })
            .await
            .is_err()
    );
    let idle = board(&h, &id).await;
    assert_eq!(
        idle.summary.pulse.interrupted, 0,
        "拒绝空重试不应把协调者标记为失败"
    );
    assert_eq!(idle.members[0].status, ready.members[0].status);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    h.close().await;
}

#[tokio::test]
async fn batch_recovery_is_scoped_durable_and_accounts_for_actual_models() {
    let upstream = MockServer::start().await;
    let lead = AtomicUsize::new(0);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let wrote = AtomicUsize::new(0);
    let log = requests.clone();
    mount_router(&upstream, move |body| {
        let model = body["model"].as_str().unwrap();
        log.lock().push(model.to_owned());
        match model {
            "gpt-test" => match lead.fetch_add(1, Ordering::SeqCst) {
                0 => text_response("before swarm"),
                1 => add("author", "execute"),
                2 => add("reader", "review"),
                3 => add("parked", "verify"),
                4 => call("submit", "swarm", json!({"action":"submit"})),
                _ => text_response("unexpected"),
            },
            "park" => call("wait", "swarm_wait", json!({})),
            "writer" if wrote.fetch_add(1, Ordering::SeqCst) == 0 => {
                call("checkpoint", "post_message", json!({"text":"phase-one-evidence"}))
            }
            "writer" => ResponseTemplate::new(400).set_body_json(json!({"error":{"message":"model retired"}})),
            "backup" => {
                let messages = body["messages"].to_string();
                assert_eq!(messages.matches(" assignment").count(), 1, "只沿用原简报");
                if messages.contains("author assignment") {
                    assert!(messages.contains("phase-one-evidence"), "保留已完成的工具调用");
                    assert!(body["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool"), "保留工具结果");
                }
                ResponseTemplate::new(200).set_body_raw(
                    "data: {\"id\":\"response\",\"model\":\"backup\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3,\"total_tokens\":13}}\n\ndata: [DONE]\n\n",
                    "text/event-stream",
                )
            }
            _ => ResponseTemplate::new(429).set_body_json(json!({"error":{
                "code":"insufficient_quota", "message":"quota exceeded"
            }})),
        }
    }).await;
    let h = Harness::for_frontend("webui", &upstream.uri(), &format!(
        "[providers.test.models.park]\n[providers.test.models.backup]\n[providers.test.models.writer]\n\
         [providers.old]\napi='openai_chat'\nbase_url='{}/v1'\nretry={{max_attempts=1}}\n\
         [providers.old.models.failed]\n[swarm]\nrequire_approval=true\n[swarm.models]\nexecute='test/writer:off'\nreview='old/failed:off'\nverify='test/park:off'",
        upstream.uri(),
    )).await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "普通对话").await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let draft = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
        .await
        .unwrap();
    let blocked = wait_for(&h, &id, |b| {
        b.summary.pulse.interrupted == 2
            && b.members[3].steps > 0
            && b.summary.pulse.working == 0
            && b.summary.pulse.queued == 0
    })
    .await;
    let h = h.restart_for("tui").await;
    support::attach_control(&h.client, &id).await;
    let paused = board(&h, &id).await;
    let before = requests.lock().len();
    let batch = |names: &[&str], resume| SwarmAction::Batch {
        names: names.iter().map(|n| n.to_string()).collect(),
        model: Some("test/backup:off".into()),
        resume,
    };
    assert!(
        h.client
            .call::<SwarmControl>(control(&paused, batch(&["author", "missing"], true)))
            .await
            .is_err()
    );
    assert_eq!(
        board(&h, &id).await,
        paused,
        "整批校验，失败不能部分切模或开工"
    );
    let staged = h
        .client
        .call::<SwarmControl>(control(
            &paused,
            batch(&["author", "reader", "parked"], false),
        ))
        .await
        .unwrap()
        .board
        .unwrap();
    assert!(staged.summary.paused);
    assert_eq!(requests.lock().len(), before);
    let first = control(&staged, batch(&["author"], true));
    h.client.call::<SwarmControl>(first.clone()).await.unwrap();
    assert!(h.client.call::<SwarmControl>(first).await.is_err());
    let partial = wait_for(&h, &id, |b| {
        b.members[1].tokens == 13 && b.summary.pulse.working == 0
    })
    .await;
    assert!(partial.members[2].suspended);
    assert_eq!(partial.summary.pulse.interrupted, 1);
    h.client
        .call::<SwarmControl>(control(
            &partial,
            SwarmAction::Batch {
                names: vec!["reader".into()],
                model: None,
                resume: true,
            },
        ))
        .await
        .unwrap();
    let done = wait_for(&h, &id, |b| {
        b.members[2].tokens == 13 && b.summary.pulse.working == 0
    })
    .await;
    assert_eq!(&requests.lock()[before..], ["backup", "backup"]);
    assert_eq!(done.summary.head, blocked.summary.head);
    assert_eq!(done.members[1].posts, 1, "恢复不能重复发帖");
    assert!(
        done.recent
            .iter()
            .any(|item| item.text.contains("phase-one-evidence"))
    );
    for (old, new) in blocked.members.iter().zip(&done.members) {
        assert_eq!(
            (&old.session_id, old.processed),
            (&new.session_id, new.processed)
        );
    }
    assert_eq!(
        done.members[3].next_model.as_deref(),
        Some("test/backup:off")
    );
    let usage = h
        .client
        .call::<SessionUsage>(SessionUsageParams { session_id: id })
        .await
        .unwrap();
    let swarm = usage.swarm.unwrap();
    assert_eq!(swarm.members.len(), 4);
    assert_eq!(
        swarm.total.calls + 1,
        usage.total.calls,
        "开群前的对话不计入本群"
    );
    assert_eq!(
        (swarm.total.input_tokens, swarm.total.output_tokens),
        (20, 6)
    );
    assert_eq!(
        swarm.total.calls,
        swarm.members.iter().map(|m| m.total.calls).sum::<u64>()
    );
    assert!(swarm.members.iter().any(|m| m.models.len() == 2));
    h.close().await;
}

#[tokio::test]
async fn planning_failure_recovers_coordinator_without_resubmitting_the_task() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream, move |body| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => ResponseTemplate::new(400)
                .set_body_json(json!({"error":{"message":"Model retired"}})),
            1 => {
                assert_eq!(body["model"], "backup");
                assert_eq!(
                    body["messages"]
                        .to_string()
                        .matches("修复解析器并独立验收")
                        .count(),
                    1
                );
                add("worker", "execute")
            }
            2 => call("submit", "swarm", json!({"action":"submit"})),
            _ => text_response("unexpected"),
        }
    })
    .await;
    let h = Harness::for_frontend(
        "tui",
        &upstream.uri(),
        "[providers.test.models.backup]\n[swarm]\nrequire_approval=true",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    let _ = h.client.call::<SwarmStart>(task(&id)).await;
    let failed = board(&h, &id).await;
    assert_eq!(failed.summary.pulse.interrupted, 1);
    let action = control(
        &failed,
        SwarmAction::Batch {
            names: vec!["coordinator".into()],
            model: Some("test/backup:off".into()),
            resume: true,
        },
    );
    h.client.call::<SwarmControl>(action).await.unwrap();
    let draft = wait_for(&h, &id, |b| b.summary.phase == SwarmPhase::Pending).await;
    assert_eq!(draft.summary.swarm_id, failed.summary.swarm_id);
    assert_eq!(draft.summary.pulse.interrupted, 0);
    assert!(draft.members[1].session_id.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    h.close().await;
}
#[cfg(unix)]
#[tokio::test]
async fn parked_member_wakes_once_for_its_own_background_job() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream,move |body| match count.fetch_add(1, Ordering::SeqCst) {
        0 => add("worker", "execute"),
        1 => call("submit","swarm",json!({"action":"submit"})),
        2 => call("start-job","bash",json!({"description":"Wait for the test signal", "command":"read -r signal < gate; printf 'job-%s' \"$signal\"", "async":true})),
        3 => call("park","swarm_wait",json!({})),
        4 => {
            assert!(body.to_string().contains("job-delivered"));
            assert!(body.to_string().contains("@worker"));
            text_response("idle")
        }
        _ => text_response("unexpected"),
    }).await;
    let h = Harness::for_frontend("tui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let gate = h.root.path().join("work/gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let draft = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
        .await
        .unwrap();
    let waiting = wait_for(&h, &id, |b| {
        b.members[1].steps == 2 && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    let child = waiting.members[1].session_id.as_ref().unwrap();
    let history = h.load(child).await;
    assert!(history.entries.iter().any(|e| {
        e.message
            .tool_results()
            .any(|r| r.tool_call_id == "start-job" && !r.is_error)
    }));
    tokio::fs::write(gate, "delivered\n").await.unwrap();
    let ready = wait_for(&h, &id, |b| {
        b.members[1].steps == 3 && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(ready.members[0].steps, waiting.members[0].steps);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    h.close().await;
}
#[tokio::test]
async fn non_primary_frontends_cannot_create_or_discover_swarms() {
    let upstream = MockServer::start().await;
    let h = Harness::for_frontend("acp", &upstream.uri(), "").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    assert!(h.client.call::<SwarmStart>(task(&id)).await.is_err());
    assert!(
        h.client
            .call::<SwarmView>(SwarmViewParams { session_id: id })
            .await
            .is_err()
    );
    assert!(upstream.received_requests().await.unwrap().is_empty());
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn coordinator_can_use_workspace_edits_and_background_jobs() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream, move |body| match count.fetch_add(1, Ordering::SeqCst) {
        0 => {
            let names = tool_names(body);
            for required in ["bash", "job", "write", "edit"] {
                assert!(names.contains(&required), "协调者应可使用 {required}：{names:?}");
            }
            ResponseTemplate::new(200).set_body_raw(
                support::tool_stream(vec![
                    (
                        "probe",
                        "bash",
                        json!({"description": "Run sync probe", "command": "printf 'probe-ok'"}),
                    ),
                    (
                        "bg",
                        "bash",
                        json!({"description": "Start background job", "command": "printf bg", "async": true}),
                    ),
                    (
                        "bash_write",
                        "bash",
                        json!({"description": "Check prefer_builtin redirect", "command": "printf hacked > sample.txt"}),
                    ),
                    (
                        "direct_write",
                        "write",
                        json!({"path": "sample.txt", "content": "updated\n"}),
                    ),
                ]),
                "text/event-stream",
            )
        }
        1 => add("worker", "execute"),
        2 => call("submit", "swarm", json!({"action": "submit"})),
        _ => text_response("unexpected"),
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let work = h.root.path().join("work");
    std::fs::write(work.join("sample.txt"), "original\n").unwrap();
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let history = h.load(&id).await;
    let results: std::collections::HashMap<_, _> = history
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .map(|r| (r.tool_call_id.as_str(), (r.is_error, r.content.as_str())))
        .collect();
    assert!(!results["probe"].0);
    assert!(results["probe"].1.contains("probe-ok"));
    assert!(
        !results["bg"].0,
        "协调者应可启动后台 bash 任务：{}",
        results["bg"].1
    );
    assert!(results["bash_write"].0);
    assert!(
        results["bash_write"].1.contains("E_PREFER_BUILTIN"),
        "协调者可写工作区时 prefer_builtin 应返回 E_PREFER_BUILTIN 而非 E_MODE：{}",
        results["bash_write"].1
    );
    assert!(
        !results["direct_write"].0,
        "协调者应可直接写入工作区文件：{}",
        results["direct_write"].1
    );
    assert_eq!(
        std::fs::read_to_string(work.join("sample.txt")).unwrap(),
        "updated\n"
    );
    h.close().await;
}

#[tokio::test]
async fn idle_running_swarm_restart_reports_swarm_paused_and_allows_retry_and_prompt() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream, move |_| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => add("worker", "execute"),
            1 => call("submit", "swarm", json!({"action": "submit"})),
            // 工蜂完成后回到 Waiting，但协调者尚未发 [done] 帖，阶段仍为 Running。
            2 => call("rest", "swarm_wait", json!({})),
            3 => text_response("已收到你的追问，全部成员均空闲待命"),
            _ => text_response("unexpected"),
        }
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let draft = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&draft, SwarmAction::Approve))
        .await
        .unwrap();
    let idle = wait_for(&h, &id, |b| {
        b.members[1].steps == 1 && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(idle.summary.phase, SwarmPhase::Running);
    assert!(!idle.summary.paused);

    // 优雅停机再重启：Running 态调度与监控已解除布防，须标记 swarm_paused 且不误报挂起子代理。
    let h = h.restart_for("webui").await;
    let attached = support::attach_control(&h.client, &id).await;
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("测试快照过大")
    };
    let rec = snapshot
        .recoverable
        .expect("Running 态重启后应提示蜂群调度已暂停");
    assert!(rec.swarm_paused);
    assert!(!rec.prompt_suspended);
    assert_eq!(rec.suspended_agents, 0);
    assert!(!rec.active_goal);
    let after_restart = board(&h, &id).await;
    assert!(after_restart.summary.paused);
    assert_eq!(after_restart.summary.pulse.interrupted, 0);

    // `/retry` 可在不请求任何上游模型的情况下重新布防蜂群调度与监控。
    h.updates.lock().clear();
    let retried = h
        .client
        .call::<moc_protocol::SessionRetry>(moc_protocol::SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(retried.finish_reason, moc_llm::FinishReason::Stop);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "仅恢复调度与监控不得额外请求模型"
    );
    let rearmed = board(&h, &id).await;
    assert!(!rearmed.summary.paused);
    assert_eq!(rearmed.summary.pulse.interrupted, 0);
    let updates = h.updates.lock().clone();
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::GuardNotice {
            terminal: false,
            message,
            ..
        } if message.contains("蜂群调度") || message.contains("swarm scheduler")
    )));

    // 再次停机重启后直接对协调者发消息也必须成功，不应被「蜂群已挂起」拒绝。
    let h = h.restart_for("webui").await;
    let reply = h.prompt(&id, "全部做完了吗？给我总结一下").await;
    assert!(reply.message.text().contains("已收到你的追问"));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    h.close().await;
}

#[tokio::test]
async fn coordinator_prompt_rearms_paused_swarm_keeping_suspended_workers_isolated_and_resumes_via_tool()
 {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let busy = Arc::new(tokio::sync::Notify::new());
    let started = busy.clone();
    mount_router(&upstream, move |body| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => add("author", "execute"),
            1 => call("submit", "swarm", json!({"action": "submit"})),
            2 => {
                started.notify_one();
                text_response("interrupted").set_delay(Duration::from_secs(30))
            }
            // 用户给协调者发消息：先通过 status 看到 author 处于 suspended，再决定暂不恢复。
            3 => call("inspect", "swarm", json!({"action": "status"})),
            4 => {
                let tool_content = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|m| m["role"] == "tool")
                    .and_then(|m| m["content"].as_str())
                    .expect("应包含 swarm status 工具返回");
                let status: Value = serde_json::from_str(tool_content).unwrap();
                assert_eq!(
                    status["members"][1]["suspended"],
                    json!(true),
                    "协调者应能看见中断成员状态：{status}"
                );
                text_response("author 当前处于挂起态，等待你的指令")
            }
            // 用户下达恢复指令：协调者调用 swarm(action="resume", name="author")。
            5 => call(
                "wake",
                "swarm",
                json!({"action": "resume", "name": "author"}),
            ),
            6 => text_response("已恢复 author 继续执行"),
            7 => call(
                "finish",
                "post_message",
                json!({"text": "[done] resumed work finished"}),
            ),
            _ => text_response("done"),
        }
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), busy.notified())
        .await
        .unwrap();

    // 中途暂停并重启 moc。
    let paused_res = h
        .client
        .call::<SessionPause>(SessionPauseParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(paused_res.paused_agents, 1);
    let h = h.restart_for("webui").await;
    support::attach_control(&h.client, &id).await;

    // 重启后直接向协调者发消息：放行协调者对话，同时中断工蜂仍保持 suspended 隔离不偷跑。
    let reply = h.prompt(&id, "先帮我看下蜂群现状").await;
    assert!(reply.message.text().contains("挂起态"));
    let isolated = board(&h, &id).await;
    assert!(!isolated.summary.paused);
    assert!(
        isolated.members[1].suspended,
        "中断工蜂不应被普通对话擅自拉起"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "不得擅自向中断工蜂发模型请求"
    );

    // 协调者经 swarm(action="resume") 显式恢复挂起成员，工蜂继续跑完原简报并正常发帖。
    let resumed_reply = h.prompt(&id, "把 author 拉起来继续完成任务").await;
    assert!(resumed_reply.message.text().contains("已恢复 author"));
    let finished = wait_for(&h, &id, |b| {
        !b.members[1].suspended
            && b.summary.head >= 2
            && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert!(
        finished
            .recent
            .iter()
            .any(|ev| ev.text.contains("resumed work finished"))
    );
    h.close().await;
}

#[tokio::test]
async fn retry_resume_emits_non_terminal_guard_notice_with_accurate_count() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let busy = Arc::new(tokio::sync::Notify::new());
    let started = busy.clone();
    mount_router(&upstream, move |_| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => add("author", "execute"),
            1 => call("submit", "swarm", json!({"action": "submit"})),
            2 => {
                started.notify_one();
                text_response("interrupted").set_delay(Duration::from_secs(30))
            }
            3 => call("rest", "swarm_wait", json!({})),
            _ => text_response("unexpected"),
        }
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), busy.notified())
        .await
        .unwrap();
    h.client
        .call::<SessionPause>(SessionPauseParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();

    let mut events = h.events.subscribe();
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let mut saw_resume_notice = false;
    while let Ok(update) = events.try_recv() {
        if let SessionUpdate::GuardNotice {
            terminal, message, ..
        } = update
            && message.contains('1')
        {
            assert!(!terminal, "恢复成功通知不得标为 terminal 错误：{message}");
            saw_resume_notice = true;
        }
    }
    assert!(saw_resume_notice, "应收到恢复子代理的非终态 GuardNotice");
    h.close().await;
}

#[tokio::test]
async fn batch_pause_resume_and_batch_kill_affect_only_selected_members() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let busy_started = Arc::new(tokio::sync::Notify::new());
    let notify = busy_started.clone();
    mount_router(&upstream, move |body| {
        let idx = count.fetch_add(1, Ordering::SeqCst);
        let text = body.to_string();
        match idx {
            0 => call(
                "add-two",
                "swarm",
                json!({
                    "action": "add",
                    "name": "worker",
                    "kind": "execute",
                    "group": "core",
                    "writes": [],
                    "dependencies": "none",
                    "acceptance": "ok",
                    "tasks": ["slow", "fast"]
                }),
            ),
            1 => call("submit", "swarm", json!({"action": "submit"})),
            _ if text.contains("slow") => {
                if idx <= 3 {
                    notify.notify_one();
                    text_response("delayed").set_delay(Duration::from_secs(30))
                } else {
                    call("rest-1", "swarm_wait", json!({}))
                }
            }
            _ => call("rest-2", "swarm_wait", json!({})),
        }
    })
    .await;
    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    h.client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), busy_started.notified())
        .await
        .unwrap();
    let running = wait_for(&h, &id, |b| {
        b.members
            .iter()
            .any(|m| m.name == "worker-2" && m.status == SwarmStatus::Waiting && !m.suspended)
    })
    .await;

    // 整批校验：空名单、包含协调者或不存在成员均不得产生副作用
    assert!(
        h.client
            .call::<SwarmControl>(control(&running, SwarmAction::BatchPause { names: vec![] }))
            .await
            .is_err()
    );
    assert!(
        h.client
            .call::<SwarmControl>(control(
                &running,
                SwarmAction::BatchPause {
                    names: vec!["worker-1".into(), "coordinator".into()]
                }
            ))
            .await
            .is_err()
    );
    assert!(
        h.client
            .call::<SwarmControl>(control(
                &running,
                SwarmAction::BatchKill {
                    names: vec!["worker-1".into(), "missing".into()]
                }
            ))
            .await
            .is_err()
    );

    // 只暂停 worker-1：不得把整群置为 paused，worker-2 保持正常 Waiting
    let after_pause = h
        .client
        .call::<SwarmControl>(control(
            &running,
            SwarmAction::BatchPause {
                names: vec!["worker-1".into()],
            },
        ))
        .await
        .unwrap()
        .board
        .unwrap();
    assert!(!after_pause.summary.paused);
    let w1 = after_pause
        .members
        .iter()
        .find(|m| m.name == "worker-1")
        .unwrap();
    let w2 = after_pause
        .members
        .iter()
        .find(|m| m.name == "worker-2")
        .unwrap();
    assert!(w1.suspended, "被暂停的在途成员应保存为 suspended");
    assert!(!w2.suspended && w2.status == SwarmStatus::Waiting);

    // 立即恢复 worker-1，不应撞上 stale
    h.client
        .call::<SwarmControl>(control(
            &after_pause,
            SwarmAction::Batch {
                names: vec!["worker-1".into()],
                model: None,
                resume: true,
            },
        ))
        .await
        .unwrap();
    let resumed = wait_for(&h, &id, |b| {
        b.members
            .iter()
            .find(|m| m.name == "worker-1")
            .is_some_and(|m| !m.suspended && m.status == SwarmStatus::Waiting)
            && b.summary.pulse.working == 0
    })
    .await;

    // 批量移除两名成员
    let killed = h
        .client
        .call::<SwarmControl>(control(
            &resumed,
            SwarmAction::BatchKill {
                names: vec!["worker-1".into(), "worker-2".into()],
            },
        ))
        .await
        .unwrap()
        .board
        .unwrap();
    assert!(
        killed
            .members
            .iter()
            .filter(|m| m.kind.is_some())
            .all(|m| m.status == SwarmStatus::Killed)
    );
    h.close().await;
}

#[tokio::test]
async fn swarm_wakeups_persist_as_custom_entries_without_impersonating_user() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen_bodies = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let count = calls.clone();
    let captured = seen_bodies.clone();
    mount_router(&upstream, move |req| {
        captured.lock().push(req.to_string());
        match count.fetch_add(1, Ordering::SeqCst) {
            // 协调者规划并提交草案
            0 => add("author", "execute"),
            1 => call("submit", "swarm", json!({"action":"submit"})),
            // 成员收到 Brief，发帖 @coordinator 唤醒协调者
            2 => call(
                "report",
                "post_message",
                json!({"text":"@coordinator [done] implementation ready"}),
            ),
            3 => call("rest", "swarm_wait", json!({})),
            // 协调者被 Board 唤醒，读取消息板并汇报
            4 => call("read", "read_board", json!({"since": 0})),
            5 => text_response("all verified"),
            _ => text_response("unexpected"),
        }
    })
    .await;

    let h = Harness::for_frontend("webui", &upstream.uri(), "[swarm]\nrequire_approval=true").await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();
    let pending = board(&h, &id).await;
    let live = h
        .client
        .call::<SwarmControl>(control(&pending, SwarmAction::Approve))
        .await
        .unwrap()
        .board
        .unwrap();
    let worker_id = live.members[1].session_id.clone().unwrap();

    // 等待成员发帖并触发协调者完成 Board 唤醒轮次
    let done = wait_for(&h, &id, |b| {
        b.summary.head >= 2
            && b.members[0].steps >= 3
            && b.members[0].status == SwarmStatus::Waiting
            && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(done.summary.head, 2);

    // 1. 根会话（协调者）：仅有用户最初发起的那一条 Role::User；Board 唤醒以 Role::Custom + swarm_wake 落库
    let root_entries = h.load(&id).await.entries;
    let root_users: Vec<_> = root_entries
        .iter()
        .filter(|e| e.message.role == moc_protocol::Role::User)
        .collect();
    assert_eq!(root_users.len(), 1, "协调者历史中不应出现伪造的用户消息");
    assert_eq!(root_users[0].message.text(), "修复解析器并独立验收");

    let board_wakes: Vec<_> = root_entries
        .iter()
        .filter_map(|e| e.swarm_wake.as_ref().map(|meta| (e, meta)))
        .collect();
    assert_eq!(board_wakes.len(), 1);
    assert_eq!(board_wakes[0].0.message.role, moc_protocol::Role::Custom);
    assert_eq!(board_wakes[0].1.kind, SwarmWakeKind::Board);
    assert_eq!(board_wakes[0].1.head, Some(2));
    assert!(board_wakes[0].0.message.text().contains("#2"));

    // 2. 实时更新流：仅初始用户输入发 UserMessageCommitted，Board 唤醒发 SessionUpdate::SwarmWake
    let updates = h.updates.lock().clone();
    let committed_users = updates
        .iter()
        .filter(|u| matches!(u, SessionUpdate::UserMessageCommitted { .. }))
        .count();
    assert_eq!(committed_users, 1, "蜂群唤醒不得触发 UserMessageCommitted");
    assert!(
        updates.iter().any(|u| matches!(
            u,
            SessionUpdate::SwarmWake { meta, .. }
                if meta.kind == SwarmWakeKind::Board && meta.head == Some(2)
        )),
        "实时事件流应发出 SessionUpdate::SwarmWake"
    );

    // 3. 成员子会话：零条 Role::User，初始简报以 Role::Custom + SwarmWakeKind::Brief 落库
    let worker_entries = h.load(&worker_id).await.entries;
    assert!(
        worker_entries
            .iter()
            .all(|e| e.message.role != moc_protocol::Role::User),
        "成员子会话不应以人类用户身份写入简报"
    );
    let brief_entry = worker_entries
        .iter()
        .find(|e| e.swarm_wake.is_some())
        .expect("成员子会话应含 Brief 唤醒条目");
    assert_eq!(brief_entry.message.role, moc_protocol::Role::Custom);
    assert_eq!(
        brief_entry.swarm_wake.as_ref().unwrap().kind,
        SwarmWakeKind::Brief
    );

    // 4. 发往上游模型的请求带有明确 <swarm-wake> 包装
    let bodies = seen_bodies.lock().clone();
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("<swarm-wake kind=\\\"brief\\\">")),
        "成员简报应带 <swarm-wake kind=\"brief\"> 边界发往模型"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("<swarm-wake kind=\\\"board\\\" head=\\\"2\\\">")),
        "消息板唤醒应带 <swarm-wake kind=\"board\" head=\"2\"> 边界发往模型"
    );

    h.close().await;
}

#[tokio::test]
async fn require_approval_false_starts_running_and_launches_on_add_immediately() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream, move |_| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => call(
                "add-alt",
                "swarm",
                json!({
                    "action": "add",
                    "name": "worker",
                    "kind": "execute",
                    "group": "g",
                    "model": "other/alt:off",
                    "summary": "Run directly on alt model",
                    "task": "Report done to coordinator",
                }),
            ),
            1 => text_response("launched"),
            2 => call(
                "done",
                "post_message",
                json!({"text": "@coordinator [done] finished"}),
            ),
            _ => call("wait", "swarm_wait", json!({})),
        }
    })
    .await;

    let extra = format!(
        "[providers.other]\napi='openai_chat'\nbase_url='{}/v1'\n\
         [providers.other.models.alt]\n\
         [swarm]\nrequire_approval=false\n",
        upstream.uri()
    );
    let h = Harness::for_frontend("webui", &upstream.uri(), &extra).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    // 用户在原话中明确指定 model://other/alt:off，require_approval=false 下应直接以该模型启动。
    h.client
        .call::<SwarmStart>(SwarmStartParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "Ship the fix using model://other/alt:off".into(),
            }],
        })
        .await
        .unwrap();

    let live = wait_for(&h, &id, |b| {
        b.summary.phase == SwarmPhase::Running
            && b.members.len() == 2
            && b.members[1].session_id.is_some()
            && b.summary.head >= 2
    })
    .await;
    assert_eq!(live.summary.phase, SwarmPhase::Running);
    assert_eq!(live.members[1].model, "other/alt:off");
    assert_eq!(live.members[1].source, "member");
    h.close().await;
}

#[tokio::test]
async fn unauthorized_model_on_add_parks_for_confirmation_until_user_decides() {
    let upstream = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    mount_router(&upstream, move |body| {
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => call(
                "add-unauth",
                "swarm",
                json!({
                    "action": "add",
                    "name": "worker",
                    "kind": "execute",
                    "group": "g",
                    "model": "other/alt:off",
                    "summary": "Unauthorized alt model",
                    "task": "Report done to coordinator",
                }),
            ),
            1 => text_response("waiting for model confirmation"),
            2 => {
                // 用户拒绝提案后应以配置推导模型 gpt-test 启动，绝不用未经授权的 alt 模型。
                assert_eq!(body["model"], "gpt-test");
                call(
                    "done",
                    "post_message",
                    json!({"text": "@coordinator [done] finished on default"}),
                )
            }
            _ => call("wait", "swarm_wait", json!({})),
        }
    })
    .await;

    let extra = format!(
        "[providers.other]\napi='openai_chat'\nbase_url='{}/v1'\n\
         [providers.other.models.alt]\n\
         [swarm]\nrequire_approval=false\n",
        upstream.uri()
    );
    let h = Harness::for_frontend("webui", &upstream.uri(), &extra).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();

    let parked = board(&h, &id).await;
    assert_eq!(parked.members.len(), 2);
    assert_eq!(
        parked.members[1].session_id, None,
        "未确认前不得创建并启动子会话"
    );
    assert_eq!(parked.members[1].model, "test/gpt-test:off");
    assert_eq!(
        parked.members[1].proposed_model.as_deref(),
        Some("other/alt:off")
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "未确认前不得发起工蜂上游请求"
    );

    // 用户点击拒绝：清除 proposed_model 并按配置默认模型立即启动工蜂。
    h.client
        .call::<SwarmControl>(control(
            &parked,
            SwarmAction::DecideModel {
                name: "worker".into(),
                accept: false,
            },
        ))
        .await
        .unwrap();
    let done = wait_for(&h, &id, |b| {
        b.members[1].session_id.is_some()
            && b.members[1].done
            && b.members[1].status == SwarmStatus::Waiting
    })
    .await;
    assert_eq!(done.members[1].model, "test/gpt-test:off");
    assert_eq!(done.members[1].proposed_model, None);
    h.close().await;
}

#[tokio::test]
async fn swarm_worker_auto_recovers_buffering_capacity_error_without_waking_coordinator() {
    let upstream = MockServer::start().await;
    let lead_calls = Arc::new(AtomicUsize::new(0));
    let worker_calls = Arc::new(AtomicUsize::new(0));
    let lc = lead_calls.clone();
    let wc = worker_calls.clone();
    mount_router(&upstream, move |body| {
        match body["model"].as_str().unwrap() {
            "gpt-test" => match lc.fetch_add(1, Ordering::SeqCst) {
                0 => call(
                    "add-worker",
                    "swarm",
                    json!({
                        "action": "add",
                        "name": "worker",
                        "kind": "execute",
                        "group": "g",
                        "summary": "Run worker",
                        "task": "Finish task",
                    }),
                ),
                1 => text_response("started"),
                // 收到工蜂 [done] 后收尾。
                _ => text_response("all done"),
            },
            "worker-model" => {
                // 前 2 次（耗尽单轮 max_attempts=2）返回网关误包成 model_not_found 的缓冲容量枯竭错误，
                // 触发 AgentSupervisor 后台静默自动恢复；第 3 次（监督器探针唤醒）发帖完工，第 4 次停轮。
                match wc.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => ResponseTemplate::new(400).set_body_json(json!({
                        "error": {
                            "code": "model_not_found",
                            "message": "Request body buffering capacity is exhausted; retry later",
                            "type": "invalid_request_error"
                        }
                    })),
                    2 => call(
                        "finish",
                        "post_message",
                        json!({"text": "@coordinator [done] recovered automatically"}),
                    ),
                    _ => call("park", "swarm_wait", json!({})),
                }
            }
            other => panic!("unexpected model {other}"),
        }
    })
    .await;

    let extra = format!(
        "[providers.workerp]\napi='openai_chat'\nbase_url='{}/v1'\n\
         retry={{max_attempts=2, initial_backoff_secs=0.01, max_backoff_secs=0.05, jitter=false}}\n\
         [providers.workerp.models.worker-model]\n\
         [agents]\nauto_resume_window_secs=30\n\
         [swarm]\nrequire_approval=false\n\
         [swarm.models]\nexecute='workerp/worker-model:off'\n",
        upstream.uri()
    );
    let h = Harness::for_frontend("webui", &upstream.uri(), &extra).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();

    let done = wait_for(&h, &id, |b| {
        b.members.len() == 2
            && b.members[1].done
            && b.members[1].status == SwarmStatus::Waiting
            && !b.members[1].suspended
            && b.summary.pulse.working == 0
    })
    .await;
    assert_eq!(done.summary.pulse.interrupted, 0);
    assert!(
        done.recent
            .iter()
            .any(|ev| ev.text.contains("recovered automatically")),
        "工蜂应通过 AgentSupervisor 后台自动恢复并完成发帖: {:?}",
        done.recent
    );
    assert_eq!(
        worker_calls.load(Ordering::SeqCst),
        4,
        "2 次缓冲容量枯竭 + 1 次监督器探针唤醒发帖 + 1 次工具后收尾"
    );
    // 协调者仅在开群（2 次调用）与收到 [done] 后唤醒一次（第 3 次），自动恢复期间零额外唤醒。
    assert_eq!(
        lead_calls.load(Ordering::SeqCst),
        3,
        "瞬态故障自动恢复期间绝不应唤醒协调者"
    );
    h.close().await;
}

#[tokio::test]
async fn swarm_permanent_failure_notifies_coordinator_once_per_model_and_blocks_switch() {
    let upstream = MockServer::start().await;
    let lead_calls = Arc::new(AtomicUsize::new(0));
    let wake_messages = Arc::new(Mutex::new(Vec::<String>::new()));
    let lc = lead_calls.clone();
    let wm = wake_messages.clone();
    mount_router(&upstream, move |body| {
        match body["model"].as_str().unwrap() {
            "gpt-test" => {
                let n = lc.fetch_add(1, Ordering::SeqCst);
                if n >= 2 {
                    if let Some(last) = body["messages"]
                        .as_array()
                        .and_then(|arr| arr.last())
                        .and_then(|m| m["content"].as_str())
                    {
                        wm.lock().push(last.to_owned());
                    }
                }
                match n {
                    0 => call(
                        "add-two",
                        "swarm",
                        json!({
                            "action": "add",
                            "name": "broken",
                            "kind": "execute",
                            "group": "g",
                            "tasks": ["part 1", "part 2"],
                            "summaries": ["Part 1", "Part 2"],
                        }),
                    ),
                    1 => text_response("launched two workers"),
                    // 收到一次性故障通知后，即便模型试图擅自切模也会被拦进 proposed_model。
                    2 => call(
                        "try-switch",
                        "swarm",
                        json!({
                            "action": "model",
                            "name": "broken-1",
                            "model": "test/gpt-test:off",
                        }),
                    ),
                    _ => text_response("reported unhealthy model to user and parked"),
                }
            }
            "dead-model" => ResponseTemplate::new(404).set_body_json(json!({
                "error": {
                    "code": "model_not_found",
                    "message": "The model `dead-model` does not exist",
                    "type": "invalid_request_error"
                }
            })),
            other => panic!("unexpected model {other}"),
        }
    })
    .await;

    let extra = format!(
        "[providers.badp]\napi='openai_chat'\nbase_url='{}/v1'\n\
         retry={{max_attempts=1}}\n\
         [providers.badp.models.dead-model]\n\
         [swarm]\nrequire_approval=false\n\
         [swarm.models]\nexecute='badp/dead-model:off'\n",
        upstream.uri()
    );
    let h = Harness::for_frontend("webui", &upstream.uri(), &extra).await;
    let id = h.session(moc_protocol::SessionEngine::Standard).await;
    h.client.call::<SwarmStart>(task(&id)).await.unwrap();

    let failed = wait_for(&h, &id, |b| {
        b.members.len() == 3
            && b.summary.pulse.interrupted == 2
            && b.summary.pulse.working == 0
            && b.summary.pulse.queued == 0
            && b.members[1].proposed_model.as_deref() == Some("test/gpt-test:off")
    })
    .await;
    // 两个同模型工蜂失败，协调者只被唤醒一次（开群 2 次 + 单次故障汇报轮 2 次 = 4 次）。
    assert_eq!(lead_calls.load(Ordering::SeqCst), 4);
    assert_eq!(failed.members[1].next_model, None, "擅自换模绝不能直接生效");
    assert_eq!(
        failed.members[1].proposed_model.as_deref(),
        Some("test/gpt-test:off")
    );
    let wakes = wake_messages.lock().clone();
    assert!(
        wakes
            .iter()
            .any(|msg| msg
                .contains("do NOT call swarm(action=\"resume\") or swarm(action=\"model\")")),
        "故障通知应明确禁止自主重试与换模: {wakes:?}"
    );
    h.close().await;
}
