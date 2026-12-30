//! 用离线上游验证真实的根工具与并行子会话；没有内核沙盒时单独验证拒绝启动。
use super::*;
use moc_protocol::methods::*;

fn call(name: &str, args: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        support::tool_stream(vec![("decision", name, args)]),
        "text/event-stream",
    )
}

fn task(id: &str) -> TurboStartParams {
    TurboStartParams {
        session_id: id.into(),
        input: vec![InputPart::Text {
            text: "Fix the retry bug in queue.rs. Add a test.".into(),
        }],
    }
}

#[tokio::test]
async fn no_sandbox_does_not_fall_back_to_full() {
    let upstream = MockServer::start().await;
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "inherit",
        "[sandbox]\ndefault_mode='full'",
        moc_core::sandbox::SandboxSupport::full_only(),
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert!(h.client.call::<TurboStart>(task(&id)).await.is_err());
    assert!(!h.root.path().join("work/.git").exists());
    assert!(upstream.received_requests().await.unwrap().is_empty());
    h.close().await;
}

#[tokio::test]
async fn same_file_candidates_and_independent_tester() {
    let upstream = MockServer::start().await;
    let support = moc_core::sandbox::detect();
    let real = support.supports(SessionPermission::WorkspaceOnly);
    let offline = support
        .offline_modes
        .contains(&SessionPermission::WorkspaceOnly);
    let support = if real {
        support
    } else {
        moc_core::sandbox::SandboxSupport {
            workspace_runner: Some(moc_core::sandbox::SandboxRunner::Bubblewrap),
            modes: vec![SessionPermission::WorkspaceOnly, SessionPermission::Full],
            ..moc_core::sandbox::SandboxSupport::full_only()
        }
    };
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "inherit",
        &format!("[sandbox]\ndefault_mode='full'\non_denied='deny'\nshare_host_tmp=false\nnetwork={}\n[worktree]\noffline_install_fallback=true\n[turbo]\nmax_verifications=1",!offline),
        support,
    )
    .await;
    let root = h.root.path().join("work");
    let id = h.session(SessionEngine::Standard).await;
    if real {
        std::fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::create_dir(root.join("node_modules")).unwrap();
        std::fs::write(root.join("package-lock.json"), "{}").unwrap();
        let network = if cfg!(target_os = "linux") && offline {
            "test ! -r /proc/net/route || test \"$(wc -l < /proc/net/route)\" -le 1"
        } else {
            ":"
        };
        std::fs::write(root.join("installer.sh"),format!("set -e\ntest ! -w '{}'\ntest ! -w .git\ntest -w \"$CARGO_TARGET_DIR\"\n{network}\nmkdir -p node_modules\ntouch node_modules/private-dependency\necho isolated-success\n",root.display())).unwrap();
    }
    let histories = Arc::new(Mutex::new(Vec::new()));
    let seen = histories.clone();
    let lead = AtomicUsize::new(0);
    mount_router(&upstream,move |body| {
        let messages = body["messages"].to_string();
        let tools = tool_names(body);
        if tools.contains(&"turbo") {
            assert!(!tools.contains(&"write") && !tools.contains(&"spawn_agent"));
            let task_id = messages.split("task_id=").nth(1).unwrap().split(' ').next().unwrap();
            return match lead.fetch_add(1,Ordering::SeqCst) {
                0 => call("turbo",json!({"task_id":task_id,"action":"plan","write":true,"groups":[{"id":"q","objective":"fix queue","bug":true,"directions":["locking","deduplication"]}]})),
                1 if real => call("turbo",json!({"task_id":task_id,"action":"select","candidate":"q.2","reason":"handles retry"})),
                2 if real => call("turbo",json!({"task_id":task_id,"action":"deliver","reason":"verified"})),
                1 => call("turbo",json!({"task_id":task_id,"action":"pause","reason":"execution unavailable"})),
                _ => text_response("DONE"),
            };
        }
        assert!(tools.contains(&"yield") && !tools.contains(&"spawn_agent") && !tools.contains(&"job"));
        let tester = messages.contains("Direction: Independent acceptance");
        let good = messages.contains("Direction: deduplication");
        let results=body["messages"].as_array().unwrap().iter().filter(|m|m["role"]=="tool").count();
        if real && !tester && results==0 {
            return call("bash",json!({"command":"sh installer.sh","description":"Prepare private test dependencies"}));
        }
        if results==usize::from(real && !tester) {
            if real && !tester {assert!(messages.contains("isolated-success"),"{:?}",body["messages"].as_array().unwrap().last());}
            let (path,content) = if tester {("check.sh","test \"$(cat queue.rs)\" = correct\n")} else if good {("queue.rs","correct\n")} else {("queue.rs","wrong\n")};
            seen.lock().push(content);
            return call("write",json!({"path":path,"content":content}));
        }
        call("yield",json!({"report":"done","result":{"status":"done","evidence":"queue.rs","commands":if tester {vec!["sh check.sh"]} else {vec![]}}}))
    }).await;
    let result = tokio::time::timeout(
        Duration::from_secs(35),
        h.client.call::<TurboStart>(task(&id)),
    )
    .await
    .expect("Turbo 调度超时");
    let view = h
        .client
        .call::<TurboView>(TurboViewParams {
            session_id: id.clone(),
            candidate: None,
        })
        .await
        .unwrap();
    let summary = view.turbo.expect("缺少 Turbo 摘要");
    assert!(result.is_ok(), "{result:?} {summary:?}");
    assert_eq!(histories.lock().len(), 3, "{summary:?}");
    if real {
        assert!(!root.join("node_modules/private-dependency").exists());
        assert_eq!(summary.phase, TurboPhase::Delivered, "{summary:?}");
        assert_eq!(summary.candidates[1].status, TurboStatus::Failed);
        assert_eq!(summary.candidates[2].status, TurboStatus::Selected);
        assert_eq!(
            std::fs::read_to_string(root.join("queue.rs")).unwrap(),
            "correct\n"
        );
        assert!(root.join("check.sh").exists());
    } else {
        assert_eq!(summary.phase, TurboPhase::Paused);
        assert!(
            summary
                .candidates
                .iter()
                .all(|v| v.status != TurboStatus::Selected)
        );
        assert!(!root.join("queue.rs").exists());
    }
    assert!(!root.join(".git/index").exists());
    h.close().await;
}

async fn wait_for_choice(h: &Harness, id: &str, revision: u64) -> TurboSummary {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let view = h
                .client
                .call::<TurboView>(TurboViewParams {
                    session_id: id.to_owned(),
                    candidate: None,
                })
                .await
                .unwrap();
            if let Some(task) = view.turbo {
                assert!(
                    task.phase.active() && task.phase != TurboPhase::Paused,
                    "{task:?}"
                );
                if task.phase == TurboPhase::Choosing && task.revision == revision {
                    return task;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("未到达手工选择阶段")
}

#[tokio::test]
async fn manual_selection_after_new_evidence_rechecks_and_merges_local_edits() {
    let support = moc_core::sandbox::detect();
    if !support.supports(SessionPermission::WorkspaceOnly) {
        return;
    }
    let upstream = MockServer::start().await;
    let h=Harness::with_sandbox_support(&upstream.uri(),"openai_chat","test/gpt-test:off","inherit","[sandbox]\ndefault_mode='full'\non_denied='deny'\nshare_host_tmp=false\n[turbo]\nselection='manual'\nmax_worktrees=1\nmax_helpers=1",support).await;
    let root = h.root.path().join("work");
    let id = h.session(SessionEngine::Standard).await;
    let queue = root.join("queue.rs");
    std::fs::write(&queue, "broken\n2\n3\n4\nold\n").unwrap();
    let original = queue.display().to_string();
    let lead = AtomicUsize::new(0);
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    mount_router(&upstream,move |body| {
        let messages=body["messages"].to_string();
        let tools=tool_names(body);
        if tools.contains(&"turbo") {
            let Some(raw)=messages.split("task_id=").nth(1) else {return text_response("DONE");};
            let task_id=raw.split(' ').next().unwrap();
            return match lead.fetch_add(1,Ordering::SeqCst) {
                0=>call("turbo",json!({"task_id":task_id,"action":"plan","write":true,"groups":[{"id":"q","objective":"retry","bug":true,"directions":["deduplication"]}]})),
                1=>{
                    assert!(messages.contains("new constraint"));
                    call("turbo",json!({"task_id":task_id,"action":"respond","through":1,"question":false,"affected":["q"],"reason":"retest"}))
                }
                2=>call("turbo",json!({"task_id":task_id,"action":"advance"})),
                3=>call("turbo",json!({"task_id":task_id,"action":"deliver","reason":"verified"})),
                _=>text_response("DONE"),
            };
        }
        let tester=messages.contains("Direction: Independent acceptance");
        let revised=messages.contains("new constraint");
        let expected=if revised {"revised"} else {"fixed"};
        if !messages.contains("\"role\":\"tool\"") {
            count.fetch_add(1,Ordering::SeqCst);
            if tester {return call("write",json!({"path":"check.sh","content":format!("grep -qx {expected} queue.rs\n")}));}
            let command=format!("test ! -w '{original}' && test ! -w .git && printf '{expected}\\n2\\n3\\n4\\nold\\n' > queue.rs");
            return call("bash",json!({"command":command,"description":"Check isolation and update queue","force_bash":true}));
        }
        call("yield",json!({"report":"done","result":{"status":"done","evidence":"queue.rs","commands":if tester {vec!["sh check.sh"]} else {vec![]}}}))
    }).await;
    let client = h.client.clone();
    let request = task(&id);
    let running = tokio::spawn(async move { client.call::<TurboStart>(request).await });
    let first = wait_for_choice(&h, &id, 1).await;
    assert_eq!(
        std::fs::read_to_string(&queue).unwrap(),
        "broken\n2\n3\n4\nold\n"
    );
    let SessionAttachSnapshotPayload::Inline { snapshot } =
        support::attach_control(&h.client, &id).await.snapshot
    else {
        panic!("测试快照不应分块")
    };
    std::fs::write(&queue, "broken\n2\n3\n4\nuser\n").unwrap();
    let accepted = h
        .client
        .call::<SessionSteer>(SteerParams {
            session_id: id.clone(),
            target_operation_id: snapshot.main_operation_id.unwrap(),
            input: vec![InputPart::Text {
                text: "new constraint".into(),
            }],
        })
        .await
        .unwrap();
    assert!(accepted.accepted);
    let choose = |task: &TurboSummary| TurboControlParams {
        session_id: id.clone(),
        task_id: task.task_id.clone(),
        version: task.version,
        action: TurboAction::Choose {
            candidate: "q.1".into(),
        },
    };
    assert!(h.client.call::<TurboControl>(choose(&first)).await.is_err());
    let second = wait_for_choice(&h, &id, 2).await;
    assert_eq!(first.task_id, second.task_id);
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    h.client
        .call::<TurboControl>(choose(&second))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(15), running)
        .await
        .unwrap()
        .unwrap();
    let view = h
        .client
        .call::<TurboView>(TurboViewParams {
            session_id: id,
            candidate: Some("q.1".into()),
        })
        .await
        .unwrap();
    assert!(result.is_ok(), "{result:?} {view:?}");
    assert_eq!(
        view.turbo.unwrap().phase,
        TurboPhase::Delivered,
        "{:?}",
        view.detail
    );
    assert_eq!(
        std::fs::read_to_string(queue).unwrap(),
        "revised\n2\n3\n4\nuser\n"
    );
    assert!(
        std::fs::read_to_string(root.join("check.sh"))
            .unwrap()
            .contains("revised")
    );
    h.close().await;
}

#[tokio::test]
async fn first_verified_resumes_the_same_task_and_resolves_only_internal_conflicts() {
    let support = moc_core::sandbox::detect();
    if !support.supports(SessionPermission::WorkspaceOnly) {
        return;
    }
    let upstream = MockServer::start().await;
    let h=Harness::with_sandbox_support(&upstream.uri(),"openai_chat","test/gpt-test:off","inherit","[sandbox]\ndefault_mode='full'\non_denied='deny'\nshare_host_tmp=false\n[turbo]\nselection='first_verified'",support).await;
    let root = h.root.path().join("work");
    let id = h.session(SessionEngine::Standard).await;
    let lead = AtomicUsize::new(0);
    let integrations = Arc::new(AtomicUsize::new(0));
    let count = integrations.clone();
    mount_router(&upstream,move |body| {
        let messages=body["messages"].to_string();
        if tool_names(body).contains(&"turbo") {
            let n=lead.fetch_add(1,Ordering::SeqCst);
            if matches!(n,2|4..) {return text_response("DONE");}
            let task_id=messages.split("task_id=").nth(1).unwrap().split(' ').next().unwrap();
            return match n {
                0=>call("turbo",json!({"task_id":task_id,"action":"plan","write":true,"groups":[{"id":"q","objective":"retry","bug":true,"directions":["enable guard"]}]})),
                1=>call("turbo",json!({"task_id":task_id,"action":"pause","reason":"wait"})),
                _=>call("turbo",json!({"task_id":task_id,"action":"deliver","reason":"verified"})),
            };
        }
        let tester=messages.contains("Direction: Independent acceptance");
        let integrator=messages.contains("Resolve only the marked internal conflicts");
        if !messages.contains("\"role\":\"tool\"") {
            if integrator {
                count.fetch_add(1,Ordering::SeqCst);
                return call("bash",json!({"command":"grep -q '<<<<<<<' queue.rs && printf 'flag=ready\\ntest \"$flag\" = ready\\n' > queue.rs","description":"Resolve the internal conflict in queue","force_bash":true}));
            }
            let content=if tester {"test \"$flag\" = ready\n"} else {"flag=ready\n"};
            return call("write",json!({"path":"queue.rs","content":content}));
        }
        call("yield",json!({"report":"done","result":{"status":"done","evidence":"queue.rs","commands":if tester {vec!["sh queue.rs"]} else {vec![]}}}))
    }).await;
    h.client.call::<TurboStart>(task(&id)).await.unwrap();
    let view = TurboViewParams {
        session_id: id.clone(),
        candidate: None,
    };
    let paused = h
        .client
        .call::<TurboView>(view.clone())
        .await
        .unwrap()
        .turbo
        .unwrap();
    assert_eq!(paused.phase, TurboPhase::Paused, "{paused:?}");
    assert_eq!(
        paused.candidates[1].status,
        TurboStatus::Selected,
        "{paused:?}"
    );
    assert!(!root.join("queue.rs").exists());
    h.client
        .call::<SessionRetry>(SessionRetryParams { session_id: id })
        .await
        .unwrap();
    let result = h
        .client
        .call::<TurboView>(view)
        .await
        .unwrap()
        .turbo
        .unwrap();
    assert_eq!(result.phase, TurboPhase::Delivered, "{result:?}");
    assert_eq!(paused.task_id, result.task_id);
    assert_eq!(integrations.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(root.join("queue.rs")).unwrap(),
        "flag=ready\ntest \"$flag\" = ready\n"
    );
    h.close().await;
}
