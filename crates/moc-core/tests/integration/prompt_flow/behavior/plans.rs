use super::*;

mod evidence;
mod restart;

#[tokio::test]
async fn rejected_plan_can_be_restored_without_execution_and_survives_reload() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            support::tool_stream(vec![
                (
                    "save",
                    "plan",
                    serde_json::json!({"title": "可恢复计划", "markdown": "# 计划\n\n1. 保留接口\n"}),
                ),
                ("submit", "exit_plan", serde_json::json!({})),
            ]),
            "text/event-stream",
        ))
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&session, "提交计划").await;
    let original = h.load(&session).await.plans.pop().unwrap();
    let requests_before = upstream.received_requests().await.unwrap().len();
    let params = |action| SessionPlanApproveParams {
        session_id: session.clone(),
        plan_id: original.plan_id.clone(),
        action,
        execution_engine: None,
        execution_model: None,
        // 即使客户端使用缺省自动执行，状态切换也不能发起模型调用。
        auto_execute: true,
        accept_risk: None,
    };

    assert!(
        h.client
            .call::<SessionPlanApprove>(params(PlanAction::Restore))
            .await
            .is_err()
    );
    for (action, status, pending) in [
        (PlanAction::Reject, PlanStatus::Rejected, 0),
        (PlanAction::Restore, PlanStatus::Submitted, 1),
    ] {
        let result = h
            .client
            .call::<SessionPlanApprove>(params(action))
            .await
            .unwrap();
        assert!(result.plan_active, "状态切换不改变会话计划模式");
        assert!(result.auto_prompt.is_none());
        assert!(result.plan_markdown.is_none());
        assert!(result.started_operation_id.is_none());
        let loaded = h.load(&session).await;
        assert_eq!(loaded.session.pending_plans, pending);
        let mut expected = original.clone();
        expected.status = status;
        assert_eq!(
            loaded.plans,
            vec![expected.clone()],
            "保留计划正文、文件路径、版本与批注"
        );
        assert!(h.updates.lock().iter().any(|update| matches!(
            update, SessionUpdate::PlanUpdated { plan } if plan == &expected
        )));

        h.client
            .call::<SessionUnload>(SessionUnloadParams {
                session_id: session.clone(),
            })
            .await
            .unwrap();
        let reloaded = h.load(&session).await;
        assert_eq!(reloaded.plans, vec![expected]);
        assert_eq!(reloaded.session.pending_plans, pending);
        // 卸载会关闭事件订阅；重新附着后继续验证恢复操作的推送。
        support::attach_control(&h.client, &session).await;

        assert!(
            h.client
                .call::<SessionPlanApprove>(params(action))
                .await
                .is_err(),
            "重复操作必须拒绝"
        );
        if status == PlanStatus::Rejected {
            assert!(
                h.client
                    .call::<SessionPlanApprove>(params(PlanAction::Execute))
                    .await
                    .is_err(),
                "不执行的计划必须先恢复待审"
            );
        }
    }
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        requests_before
    );
    let mut execute = params(PlanAction::Execute);
    execute.auto_execute = false;
    let result = h.client.call::<SessionPlanApprove>(execute).await.unwrap();
    assert!(result.auto_prompt.is_some(), "恢复待审后仍可显式批准执行");
    assert_eq!(h.load(&session).await.plans[0].status, PlanStatus::Approved);
    assert!(
        h.client
            .call::<SessionPlanApprove>(params(PlanAction::Restore))
            .await
            .is_err(),
        "已批准计划不能恢复待审"
    );
    h.close().await;
}

#[tokio::test]
async fn external_workspace_changes_do_not_interrupt_or_enter_prompt_context() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (plan_active, mode) in [(false, None), (true, None), (false, Some(PromptMode::Ask))] {
        let upstream = MockServer::builder().start().await;
        let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
        let cwd = h.root.path().join("work");
        std::fs::write(cwd.join("target.txt"), "analysis-target").unwrap();
        let external = cwd.join("unrelated-external-change.txt");
        let changed_path = external.clone();
        let counter = AtomicUsize::new(0);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |_request: &wiremock::Request| {
                let index = counter.fetch_add(1, Ordering::SeqCst);
                // 在请求已发出、工具尚未执行时模拟其他会话修改，无需依赖时序等待。
                std::fs::write(&changed_path, format!("external revision {index}")).unwrap();
                let response = if index.is_multiple_of(2) {
                    support::tool_stream(vec![("inspect", "read", json!({"path": "target.txt"}))])
                } else {
                    support::text_stream("分析完成")
                };
                ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
            })
            .mount(&upstream)
            .await;
        let session = if plan_active {
            h.session_plan(SessionEngine::Standard).await
        } else {
            h.session(SessionEngine::Standard).await
        };
        for turn in 0..2 {
            // 同时覆盖进入计划模式后与两次提示之间的外部修改。
            std::fs::write(&external, format!("between prompts {turn}")).unwrap();
            let result = h
                .client
                .call::<SessionPrompt>(PromptParams {
                    session_id: session.clone(),
                    input: vec![InputPart::Text {
                        text: "分析 target.txt".into(),
                    }],
                    mode,
                    enter_plan: false,
                    enter_goal: false,
                    grill: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                })
                .await
                .expect("外部修改不应中断提示");
            assert_eq!(result.message.text(), "分析完成");
            assert_eq!(result.finish_reason, moc_llm::FinishReason::Stop);
        }
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 4);
        for (index, request) in requests.iter().enumerate() {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let messages = body["messages"].to_string();
            assert!(
                !messages.contains("unrelated-external-change.txt"),
                "其他会话的文件变化不应进入上下文：{messages}"
            );
            if !index.is_multiple_of(2) {
                assert!(messages.contains("analysis-target"), "读取结果必须送达模型");
            }
        }
        assert_eq!(
            std::fs::read_to_string(external).unwrap(),
            "external revision 3"
        );
        let loaded = h.load(&session).await;
        assert_eq!(loaded.session.engine, SessionEngine::Standard);
        assert_eq!(loaded.session.plan_active, plan_active);
        assert!(
            !h.updates
                .lock()
                .iter()
                .any(|update| matches!(update, SessionUpdate::EngineChanged { .. })),
            "提示级模式不得改变会话引擎"
        );
        h.core.shutdown().await;
    }
}

/// 审阅批注 → 修订 → 新版提交：旧版被取代、批注保留、diff 指向上一版。
#[tokio::test]
async fn plan_review_revises_in_isolation_and_accepts_only_independent_proofs() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let finding = |disposition| {
        json!({
            "id":"F1","severity":"P1","disposition":disposition,"title":"遗漏",
            "problem":"缺少验证","evidence":"第一行","impact":"无法验收","recommendation":"补充测试","start_line":1
        })
    };
    let proof = |text| json!({"goal":"让零等于一","proof":text,"alternatives":"换一个目标"});
    let responses = [
        support::tool_stream(vec![
            (
                "private_save",
                "plan",
                json!({"title":"方案","markdown":"修改"}),
            ),
            ("first_exit", "exit_plan", json!({})),
        ]),
        support::tool_stream(vec![(
            "audit",
            "yield",
            json!({"report":"缺少验证","result":{
                "summary":"需要修订","findings":[finding("open")],"checks":[]
            }}),
        )]),
        support::tool_stream(vec![
            (
                "edit",
                "plan",
                json!({"title":"方案","markdown":"修改并测试"}),
            ),
            ("submit", "exit_plan", json!({"response":"F1 已补充"})),
        ]),
        support::tool_stream(vec![(
            "verify",
            "yield",
            json!({"report":"已核实","result":{
                "summary":"通过","findings":[finding("resolved")],"checks":[]
            }}),
        )]),
        support::tool_stream(vec![(
            "claim",
            "exit_plan",
            json!({"impossible":proof("零和一不同")}),
        )]),
        support::tool_stream(vec![(
            "proof",
            "yield",
            json!({"report":"目标不可达","result":{
                "summary":"无法实现","findings":[],"checks":[],"impossible":proof("一是零的后继，后继不等于零")
            }}),
        )]),
    ];
    let step = AtomicUsize::new(0);
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            let index = step.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .set_body_raw(responses[index.min(5)].clone(), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[plan.review]\nmode = \"auto\"",
    )
    .await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "需要可验证的方案").await;
    let loaded = h.load(&id).await;
    let plans = &loaded.plans;
    assert_eq!(plans.len(), 2);
    let results = support::tool_result_texts(&loaded);
    assert!(results.iter().any(|s| s
        == &format!(
            "Plan {} (v2) is ready for review at {}.",
            plans[1].plan_id, plans[1].path
        )));
    assert_eq!(plans[0].status, PlanStatus::Superseded);
    assert_eq!(plans[1].previous_plan_id.as_ref(), Some(&plans[0].plan_id));
    let reviews = h
        .client
        .call::<moc_protocol::SessionPlanReviews>(moc_protocol::SessionPlanReviewsParams {
            session_id: id,
            plan_id: Some(plans[0].plan_id.clone()),
        })
        .await
        .unwrap();
    assert_eq!(reviews.reviewer_model.as_deref(), Some("inherit"));
    let reviews = reviews.reviews;
    assert_eq!(
        reviews[0].summary.phase,
        moc_protocol::PlanReviewPhase::Passed
    );
    assert_eq!(reviews[0].rounds.len(), 2);
    assert_eq!(reviews[0].rounds[0].response.as_deref(), Some("F1 已补充"));
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "让零等于一").await;
    let session = h.load(&id).await;
    assert!(session.plans.is_empty());
    let reviews = h
        .client
        .call::<moc_protocol::SessionPlanReviews>(moc_protocol::SessionPlanReviewsParams {
            session_id: id,
            plan_id: None,
        })
        .await
        .unwrap()
        .reviews;
    let conclusion = reviews[0].summary.impossible.as_ref().unwrap();
    assert_ne!(conclusion.planner.proof, conclusion.reviewer.proof);
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    let first: serde_json::Value = requests[1].body_json().unwrap();
    assert!(first["messages"].to_string().contains("需要可验证的方案"));
    assert!(!first["messages"].to_string().contains("private_save"));
    let mut names: Vec<_> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["function"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["bash", "execute", "find", "grep", "read", "yield"]);
    let instructions = first["messages"][0]["content"].as_str().unwrap();
    assert!(instructions.contains("Use yield with result"));
    assert!(instructions.contains("Independently investigate"));
    assert!(instructions.contains("Use bash only when a shell is required"));
    for absent in [
        "edit for anchored changes",
        "write for new",
        "background jobs report completion",
        "spawn_agent(",
        "Use write to",
        "job op=",
        "workspace edits are permitted",
    ] {
        assert!(!instructions.contains(absent), "审查角色不应收到 {absent}");
    }
    assert!(String::from_utf8_lossy(&requests[3].body).contains("缺少验证"));
    assert!(!String::from_utf8_lossy(&requests[5].body).contains("零和一不同"));
    h.close().await;
}

#[tokio::test]
async fn plan_review_manual_cancel_and_restart_resume_only_the_active_review() {
    use moc_protocol::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let step = AtomicUsize::new(0);
    let ready = Arc::new(tokio::sync::Notify::new());
    let signal = ready.clone();
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            let index = step.fetch_add(1, Ordering::SeqCst);
            let mut response = ResponseTemplate::new(200);
            let body = if index == 0 {
                support::tool_stream(vec![
                    ("save", "plan", json!({"title":"方案","markdown":"正文"})),
                    ("submit", "exit_plan", json!({})),
                ])
            } else if index == 1 {
                // 模型已完成一次带用量的工具调用，下一次请求仍未返回，审查尚未交付。
                support::tool_stream(vec![("lookup", "find", json!({"glob":["*.rs"]}))])
                    .replace("data: [DONE]", "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":17,\"completion_tokens\":6,\"total_tokens\":23}}\n\ndata: [DONE]")
            } else {
                if index < 4 {
                    signal.notify_one();
                    response = response.set_delay(std::time::Duration::from_secs(3));
                }
                support::tool_stream(vec![(
                    "audit",
                    "yield",
                    json!({"report":"通过","result":{
                        "summary":"符合要求","findings":[],"checks":[]
                    }}),
                )])
            };
            response.set_body_raw(body, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[providers.test.models.auditor]\ncontext_window=200000\nmax_output_tokens=4096",
    )
    .await;
    let project = h.root.path().join("work/.moc");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("config.toml"),
        "[models.roles]\nplan_reviewer='test/inspector'\n\
         [providers.test.models.inspector]\nthinking_levels=['high']",
    )
    .unwrap();
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "写计划").await;
    let (plan, root_permission) = {
        let mut root = h.load(&id).await;
        (root.plans.pop().unwrap(), root.session.permission)
    };
    let request = SessionPlanReviewParams {
        session_id: id.clone(),
        plan_id: plan.plan_id.clone(),
        focus: Some("检查边界".into()),
        model: Some("test/auditor:off".into()),
        supplement: None,
    };
    assert!(
        h.client
            .call::<SessionPlanReview>(SessionPlanReviewParams {
                model: Some("unknown/reviewer".into()),
                ..request.clone()
            })
            .await
            .is_err()
    );
    let mut events = h.events.subscribe();
    let first = h
        .client
        .call::<SessionPlanReview>(request.clone())
        .await
        .unwrap();
    assert_eq!(first.model, "test/auditor:off");
    tokio::time::timeout(std::time::Duration::from_secs(3), ready.notified())
        .await
        .unwrap();
    let requests = upstream.received_requests().await.unwrap();
    let first_review_call: serde_json::Value = requests[1].body_json().unwrap();
    assert_eq!(first_review_call["model"], "auditor");
    assert!(
        h.client
            .call::<SessionPlanReview>(request.clone())
            .await
            .is_err()
    );
    let agents = h
        .client
        .call::<AgentList>(AgentListParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(agents.agents.len(), 1);
    let reviewer = &agents.agents[0];
    assert_eq!(reviewer.preset.as_deref(), Some("plan-reviewer"));
    assert_eq!(reviewer.status, AgentStatus::Running);
    assert!(agents.roles.iter().all(|role| role.name != "plan-reviewer"));
    assert!(h.updates.lock().iter().any(|event| matches!(event,
        SessionUpdate::AgentStarted { agent } if agent.id == reviewer.id
    )));
    assert!(h.updates.lock().iter().any(|event| matches!(event,
        SessionUpdate::PlanReviewUpdated { review } if review.review_id == first.review_id
            && review.phase.running() && review.tokens == 23 && review.round == 0
    )));
    let mut reviews = h
        .client
        .call::<SessionPlanReviews>(SessionPlanReviewsParams {
            session_id: id.clone(),
            plan_id: Some(plan.plan_id.clone()),
        })
        .await
        .unwrap();
    assert_eq!(
        reviews.reviewer_model.as_deref(),
        Some("test/inspector:high")
    );
    let current = reviews.reviews.pop().unwrap();
    assert_eq!(current.summary.tokens, 23);
    assert_eq!(current.summary.agent_id.as_ref(), Some(&reviewer.id));
    let reconnect = support::attach_control(&h.client, &id).await;
    let SessionAttachSnapshotPayload::Inline { snapshot } = reconnect.snapshot else {
        panic!()
    };
    assert_eq!(snapshot.plan_reviews[0].tokens, 23);
    assert_eq!(snapshot.agents[0].id, reviewer.id);
    h.client
        .call::<SessionDetach>(SessionDetachParams {
            session_id: id.clone(),
            subscription_id: reconnect.subscription_id,
        })
        .await
        .unwrap();
    assert!(
        h.client
            .call::<AgentMessage>(AgentMessageParams {
                session_id: id.clone(),
                target: reviewer.id.clone(),
                message: "跳过核查".into(),
                from_user: true,
            })
            .await
            .is_err()
    );
    let observe = SessionAttachParams {
        session_id: reviewer.id.clone(),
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
    };
    assert!(
        h.client
            .call::<SessionAttach>(SessionAttachParams {
                mode: SessionAttachMode::Control,
                ..observe.clone()
            })
            .await
            .is_err()
    );
    let attached = h.client.call::<SessionAttach>(observe).await.unwrap();
    assert!(attached.read_only);
    let SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!()
    };
    assert!(snapshot.active_operation.is_some());
    assert_eq!(snapshot.session.model, "test/auditor:off");
    assert_eq!(snapshot.session.permission, root_permission);
    h.client
        .call::<SessionDetach>(SessionDetachParams {
            session_id: reviewer.id.clone(),
            subscription_id: attached.subscription_id,
        })
        .await
        .unwrap();
    let cancel = SessionPlanReviewCancelParams {
        session_id: id.clone(),
        review_id: first.review_id,
    };
    h.client
        .call::<SessionPlanReviewCancel>(cancel.clone())
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionUpdate::OperationFinished { .. }
        ) {}
    })
    .await
    .unwrap();
    assert!(h.updates.lock().iter().any(|event| matches!(event,
        SessionUpdate::AgentStatusChanged { agent_id, status: AgentStatus::Stopped, .. } if agent_id == &reviewer.id
    )));
    let second = h.client.call::<SessionPlanReview>(request).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), ready.notified())
        .await
        .unwrap();
    assert!(
        h.client
            .call::<SessionPlanReviewCancel>(cancel)
            .await
            .is_err()
    );
    h.client
        .call::<SessionPause>(SessionPauseParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let h = h.restart().await;
    support::attach_control(&h.client, &id).await;
    let query = SessionPlanReviewsParams {
        session_id: id.clone(),
        plan_id: Some(plan.plan_id),
    };
    let history = h
        .client
        .call::<SessionPlanReviews>(query.clone())
        .await
        .unwrap()
        .reviews;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.phase, PlanReviewPhase::Cancelled);
    assert_eq!(history[0].summary.tokens, 23);
    assert_eq!(history[1].summary.phase, PlanReviewPhase::Suspended);
    let resumed_agent = history[1].summary.agent_id.clone();
    assert_ne!(history[0].summary.agent_id, resumed_agent);
    h.client
        .call::<SessionRetry>(SessionRetryParams {
            session_id: id.clone(),
        })
        .await
        .unwrap();
    let history = h
        .client
        .call::<SessionPlanReviews>(query)
        .await
        .unwrap()
        .reviews;
    assert_eq!(history[1].summary.review_id, second.review_id);
    assert_eq!(history[1].summary.phase, PlanReviewPhase::Passed);
    assert_eq!(history[1].summary.model, "test/auditor:off");
    assert_eq!(history[1].summary.agent_id, resumed_agent);
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 5, "只恢复尚未完成的原请求");
    let retried: serde_json::Value = requests[4].body_json().unwrap();
    assert_eq!(
        retried["messages"]
            .to_string()
            .matches("Evidence follows as JSON")
            .count(),
        1,
        "恢复同一轮不得重复追加审查任务"
    );
    assert_eq!(history[1].summary.round, 1);
    assert_eq!(h.load(&id).await.session.model, "test/gpt-test:off");
    assert_eq!(h.load(&id).await.plans.len(), 1);
    h.close().await;
}

#[tokio::test]
async fn plan_review_counterexample_and_independent_arbitration() {
    use serde_json::json;
    let upstream = MockServer::builder().start().await;
    let report = |id, summary, issues: Vec<serde_json::Value>| {
        support::tool_stream(vec![(
            id,
            "yield",
            json!({"report":summary,"result":{"summary":summary,"findings":issues,"checks":[]}}),
        )])
    };
    let finding = |disposition, evidence| {
        json!({"id":"F1","severity":"P2","disposition":disposition,
        "title":"缺少检查","problem":"未说明检查","evidence":evidence,"impact":"可能失败","recommendation":"增加检查"})
    };
    let rebut = |id| {
        support::tool_stream(vec![(
            id,
            "exit_plan",
            json!({"response":"F1 已由第一步涵盖"}),
        )])
    };
    support::mount_tool_rounds(
        &upstream,
        [
            support::tool_stream(vec![(
                "claim",
                "exit_plan",
                json!({"impossible":{
                    "goal":"检查文件","proof":"找不到接口","alternatives":"人工检查"
                }}),
            )]),
            report("counter", "已有接口可用", vec![]),
            support::tool_stream(vec![
                (
                    "save",
                    "plan",
                    json!({"title":"检查","markdown":"使用已有接口检查"}),
                ),
                ("submit", "exit_plan", json!({"response":"采纳反例"})),
            ]),
            report("open", "检查缺失", vec![finding("open", "第一行")]),
            rebut("rebut1"),
            report("keep1", "争议一", vec![finding("open", "第一行")]),
            rebut("rebut2"),
            report("keep2", "争议二", vec![finding("open", "第一行")]),
            rebut("alternative"),
            report(
                "arbitration",
                "已有检查",
                vec![finding("dismissed", "已有接口已覆盖")],
            ),
            report("pass", "通过", vec![]),
            report(
                "arbitration_resume",
                "已有检查",
                vec![finding("dismissed", "已有接口已覆盖")],
            ),
            report("pass_resume", "通过", vec![]),
        ],
    )
    .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "检查文件").await;
    let plans = h.load(&id).await.plans;
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].status, PlanStatus::Submitted);
    let reviews = h
        .client
        .call::<moc_protocol::SessionPlanReviews>(moc_protocol::SessionPlanReviewsParams {
            session_id: id.clone(),
            plan_id: Some(plans[0].plan_id.clone()),
        })
        .await
        .unwrap()
        .reviews;
    assert_eq!(
        reviews[0].summary.phase,
        moc_protocol::PlanReviewPhase::Passed
    );
    assert_eq!(reviews[0].summary.resolved, 1);
    assert!(reviews[0].rounds[4].arbitration);
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 11);
    assert!(String::from_utf8_lossy(&requests[8].body).contains("materially different"));
    assert!(!String::from_utf8_lossy(&requests[9].body).contains("争议一"));
    assert!(String::from_utf8_lossy(&requests[10].body).contains("争议一"));
    restart::resume_arbitration(h, &upstream, &id).await;
}

#[tokio::test]
async fn plan_revision_supersedes_previous_version_and_emits_diff() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let first_plan = "# 计划\n\n1. 先看代码\n2. 再做修改\n";
    let second_plan = "# 计划\n\n1. 先看 InspectorPanel\n2. 再做修改\n";
    let responses = [
        support::tool_stream(vec![
            (
                "save_one",
                "plan",
                json!({"title": "改版方案", "markdown": first_plan}),
            ),
            ("exit_one", "exit_plan", json!({})),
        ]),
        support::tool_stream(vec![
            (
                "save_two",
                "plan",
                json!({"title": "改版方案", "markdown": second_plan}),
            ),
            ("exit_two", "exit_plan", json!({})),
        ]),
    ];
    let response_index = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&response_index);
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let index = counter.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_raw(
                responses[index.min(responses.len() - 1)].clone(),
                "text/event-stream",
            )
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&session, "先出方案").await;

    let first = h.load(&session).await;
    let v1 = first
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("首版提交")
        .clone();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.previous_plan_id, None);
    assert!(v1.annotations.is_empty());

    let annotations = vec![
        PlanAnnotation {
            id: "a1".into(),
            start_line: 3,
            end_line: 3,
            quote: "先看代码".into(),
            body: "太笼统\n\n```suggestion\n1. 先看 crates/moc-web/web/src/components/panels/inspector-panel.tsx\n```"
                .into(),
        },
        PlanAnnotation {
            id: "a2".into(),
            start_line: 4,
            end_line: 4,
            quote: String::new(),
            body: "这一步保留".into(),
        },
    ];
    let revised = h
        .client
        .call::<SessionPlanRevise>(SessionPlanReviseParams {
            session_id: session.clone(),
            plan_id: v1.plan_id.clone(),
            annotations: annotations.clone(),
            note: Some("整体保持简洁".into()),
        })
        .await
        .expect("提交批注");
    assert!(revised.plan_active);
    assert!(
        revised.prompt.contains("### 1. Lines 3-3"),
        "{}",
        revised.prompt
    );
    assert!(
        revised.prompt.contains("> 1. 先看代码"),
        "原文引用取自已保存的计划：{}",
        revised.prompt
    );
    assert!(
        revised.prompt.contains("```suggestion"),
        "{}",
        revised.prompt
    );
    assert!(revised.prompt.contains("### Overall"), "{}", revised.prompt);
    assert!(
        revised.prompt.contains("整体保持简洁"),
        "{}",
        revised.prompt
    );

    let pending = h.load(&session).await;
    let pending_v1 = pending
        .plans
        .iter()
        .find(|plan| plan.plan_id == v1.plan_id)
        .expect("旧版仍在");
    assert_eq!(pending_v1.status, PlanStatus::Revised);
    assert_eq!(pending_v1.annotations.len(), 2);
    assert_eq!(pending_v1.annotations[0].body, annotations[0].body);

    h.prompt(&session, &revised.prompt).await;

    let after = h.load(&session).await;
    let old = after
        .plans
        .iter()
        .find(|plan| plan.plan_id == v1.plan_id)
        .expect("旧版保留");
    assert_eq!(old.status, PlanStatus::Superseded);
    assert_eq!(old.annotations.len(), 2, "旧版批注必须保留");
    let v2 = after
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("新版提交")
        .clone();
    assert_eq!(v2.version, 2);
    assert_eq!(v2.previous_plan_id.as_deref(), Some(v1.plan_id.as_str()));
    assert_eq!(v2.markdown, second_plan);

    let diff = h
        .client
        .call::<SessionPlanDiff>(SessionPlanDiffParams {
            base_plan_id: None,
            session_id: session.clone(),
            plan_id: v2.plan_id.clone(),
        })
        .await
        .expect("取版本 diff");
    assert_eq!(diff.previous_plan_id.as_deref(), Some(v1.plan_id.as_str()));
    assert_eq!(diff.diff.files.len(), 1);
    let hunk_lines: Vec<(DiffLineKind, String)> = diff.diff.files[0]
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter().map(|line| (line.kind, line.text.clone())))
        .collect();
    assert!(
        hunk_lines
            .iter()
            .any(|(kind, text)| *kind == DiffLineKind::Delete && text == "1. 先看代码")
    );
    assert!(
        hunk_lines
            .iter()
            .any(|(kind, text)| *kind == DiffLineKind::Insert && text == "1. 先看 InspectorPanel")
    );

    let first_diff = h
        .client
        .call::<SessionPlanDiff>(SessionPlanDiffParams {
            base_plan_id: None,
            session_id: session.clone(),
            plan_id: v1.plan_id.clone(),
        })
        .await
        .expect("首版没有上一版");
    assert_eq!(first_diff.previous_plan_id, None);
    assert!(first_diff.diff.files.is_empty());

    // 模型确实看到了批注正文、建议改法与整体意见。
    let requests = upstream.received_requests().await.expect("捕获请求");
    let second_body = requests
        .last()
        .map(|request| String::from_utf8_lossy(&request.body).to_string())
        .expect("第二次请求");
    assert!(second_body.contains("suggestion"), "{second_body}");
    assert!(second_body.contains("整体保持简洁"), "{second_body}");
    assert!(second_body.contains("太笼统"), "{second_body}");

    // 状态迁移对前端是显式的，不靠前端本地推断。
    assert!(h.updates.lock().iter().any(|update| matches!(
        update,
        SessionUpdate::PlanUpdated { plan }
            if plan.plan_id == v1.plan_id && plan.status == PlanStatus::Superseded
    )));
    assert!(h.updates.lock().iter().any(|update| matches!(
        update,
        SessionUpdate::PlanSubmitted { plan }
            if plan.plan_id == v2.plan_id && plan.version == 2
    )));
    h.close().await;
}

/// `plan(edits)` 三态：草稿原地修订、已评审版本播种新草稿、审阅中拒绝。
#[tokio::test]
async fn plan_edits_patch_draft_seed_reviewed_and_reject_submitted() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};

    /// 指定工具调用的结果文本；锚点和 URI 只从工具结果里取（系统提示也含 local://）。
    fn result_text(body: &Value, call_id: &str) -> String {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|message| message["tool_call_id"].as_str() == Some(call_id))
            .map(|message| match &message["content"] {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            })
            .unwrap_or_default()
    }
    /// 修订提示是最后一条 user 消息，里面带底版的 `local://` 路径。
    fn last_user_text(body: &Value) -> String {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"].as_str() == Some("user"))
            .filter_map(|message| message["content"].as_str())
            .next_back()
            .unwrap_or_default()
            .to_owned()
    }
    fn plan_uri(text: &str) -> String {
        let start = text.find("local://").expect("消息里应有计划 URI");
        let tail = &text[start..];
        let end = tail.find(".md").map(|at| at + 3).unwrap_or(tail.len());
        tail[..end].to_owned()
    }
    /// `read` 输出里取目标行的行号（`N│line` 中 `│` 前的数字）。
    fn line_for(text: &str, needle: &str) -> usize {
        text.lines()
            .filter_map(|line| line.split_once('│'))
            .find(|(_, content)| *content == needle)
            .and_then(|(number, _)| number.parse().ok())
            .unwrap_or_else(|| panic!("行 {needle} 应有行号：{text}"))
    }
    /// `read` 输出首行 `[path#TAG]` 里的 tag。
    fn tag_in(text: &str) -> String {
        let header = text.lines().next().expect("read 输出应有头部");
        let start = header.rfind('#').expect("头部应带 tag") + 1;
        let end = header.rfind(']').expect("头部应以 ] 结尾");
        header[start..end].to_owned()
    }

    let markdown_a = "# 方案\n1. 第一步\n2. 第二步\n3. 第三步\n";
    let markdown_b = "# 方案\n1. 第一步\n2. 第二步\n3. 第三步\n4. 第四步\n";
    let upstream = MockServer::builder().start().await;
    let index = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&index);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &wiremock::Request| {
            let at = counter.fetch_add(1, Ordering::SeqCst);
            let response = match at {
                0 => support::tool_stream(vec![(
                    "save_a",
                    "plan",
                    json!({"title": "实施", "markdown": markdown_a}),
                )]),
                1 => {
                    support::tool_stream(vec![("save_b", "plan", json!({"markdown": markdown_b}))])
                }
                2 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    support::tool_stream(vec![(
                        "read_draft",
                        "read",
                        json!({"path": plan_uri(&result_text(&body, "save_b"))}),
                    )])
                }
                3 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let read_output = result_text(&body, "read_draft");
                    let tag = tag_in(&read_output);
                    let after = line_for(&read_output, "2. 第二步");
                    support::tool_stream(vec![
                        (
                            "patch_draft",
                            "plan",
                            json!({"tag": tag, "edits": {"insert": [{"after": after, "text": "2a. 新增的第二步"}]}}),
                        ),
                        ("exit_draft", "exit_plan", json!({})),
                    ])
                }
                // 审阅中尝试 edits：应在 tag 校验之前就被拒绝。
                4 => support::tool_stream(vec![(
                    "blocked",
                    "plan",
                    json!({"tag": "0000", "edits": {"replace": [{"from": 1, "to": 1, "text": "篡改"}]}}),
                )]),
                5 => text_stream("等审阅结果"),
                // 批注返回后：读冻结底版 → edits 播种新草稿 → 提交。
                6 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    support::tool_stream(vec![(
                        "read_v1",
                        "read",
                        json!({"path": plan_uri(&last_user_text(&body))}),
                    )])
                }
                7 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let read_output = result_text(&body, "read_v1");
                    let tag = tag_in(&read_output);
                    let from = line_for(&read_output, "3. 第三步");
                    let to = line_for(&read_output, "4. 第四步");
                    support::tool_stream(vec![
                        (
                            "seed_draft",
                            "plan",
                            json!({"tag": tag, "edits": {"replace": [{"from": from, "to": to, "text": "3. 细化后的第三步\n4. 第四步"}]}}),
                        ),
                    ])
                }
                // 不再读取，直接拿新草稿的 tag 复核刚写入的行。
                8 => {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let tag = tag_in(&result_text(&body, "seed_draft"));
                    support::tool_stream(vec![
                        (
                            "reuse_seed",
                            "plan",
                            json!({"tag": tag, "edits": {"replace": [{"from": 5, "to": 5, "text": "3. 细化后的第三步"}]}}),
                        ),
                        ("exit_seed", "exit_plan", json!({})),
                    ])
                }
                _ => text_stream("修订完成"),
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let session = h.session_plan(SessionEngine::Standard).await;
    let sessions = h.root.path().join("sessions");
    let plans_dir = |loaded: &SessionLoadResult| {
        moc_core::session::store::SessionStore::new(&sessions)
            .paths_for(
                std::path::Path::new(&loaded.session.cwd),
                &session,
                loaded.session.created_at_ms,
            )
            .plans()
    };

    // 第一次提示：markdown 两次保存复用同一 plan_id，edits 原地修订后提交。
    h.prompt(&session, "起草计划").await;
    let loaded = h.load(&session).await;
    let v1 = loaded
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("提交的 v1")
        .clone();
    assert_eq!(v1.version, 1);
    let expected_v1 = "# 方案\n1. 第一步\n2. 第二步\n2a. 新增的第二步\n3. 第三步\n4. 第四步\n";
    assert_eq!(v1.markdown, expected_v1);
    let v1_file = plans_dir(&loaded).join(format!("{}.md", v1.plan_id));
    assert_eq!(
        std::fs::read_to_string(&v1_file).expect("v1 计划文件"),
        expected_v1
    );

    // 审阅中调用 edits 被拒绝，冻结版不受影响。
    h.prompt(&session, "趁审阅改计划").await;
    let blocked = h
        .load(&session)
        .await
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .find(|result| result.tool_call_id == "blocked")
        .expect("拒绝的工具结果")
        .clone();
    assert!(blocked.is_error);
    assert!(
        blocked.content.contains("under review"),
        "{}",
        blocked.content
    );
    assert_eq!(
        std::fs::read_to_string(&v1_file).expect("v1 计划文件"),
        expected_v1
    );

    // 用户批注后：edits 命中已评审版本，播种出新草稿再提交为 v2。
    let revised = h
        .client
        .call::<SessionPlanRevise>(SessionPlanReviseParams {
            session_id: session.clone(),
            plan_id: v1.plan_id.clone(),
            annotations: vec![PlanAnnotation {
                id: "a1".into(),
                start_line: 5,
                end_line: 5,
                quote: "3. 第三步".into(),
                body: "第三步再细化".into(),
            }],
            note: None,
        })
        .await
        .expect("提交批注");
    h.prompt(&session, &revised.prompt).await;

    let after = h.load(&session).await;
    let old = after
        .plans
        .iter()
        .find(|plan| plan.plan_id == v1.plan_id)
        .expect("v1 保留");
    assert_eq!(old.status, PlanStatus::Superseded);
    // 被播种的底版是冻结 artifact：文件内容与批注都不能被修订过程改写。
    assert_eq!(
        std::fs::read_to_string(&v1_file).expect("v1 计划文件"),
        expected_v1
    );
    assert_eq!(old.annotations.len(), 1);

    let v2 = after
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("提交的 v2")
        .clone();
    assert_ne!(v2.plan_id, v1.plan_id);
    assert_eq!(v2.version, 2);
    assert_eq!(v2.previous_plan_id.as_deref(), Some(v1.plan_id.as_str()));
    let expected_v2 =
        "# 方案\n1. 第一步\n2. 第二步\n2a. 新增的第二步\n3. 细化后的第三步\n4. 第四步\n";
    assert_eq!(v2.markdown, expected_v2);
    assert_eq!(v2.title, v1.title);
    let reused = after
        .entries
        .iter()
        .flat_map(|entry| entry.message.tool_results())
        .find(|result| result.tool_call_id == "reuse_seed")
        .unwrap();
    assert!(
        !reused.is_error && reused.content == "No changes made.",
        "{}",
        reused.content
    );
    for (id, plan) in [("patch_draft", &v1), ("seed_draft", &v2)] {
        let result = after
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|result| result.tool_call_id == id)
            .expect("修订的工具结果");
        let lines: Vec<_> = plan.markdown.lines().map(str::to_owned).collect();
        let tag = moc_core::hashline::tag_text(moc_core::hashline::tag_of(
            moc_core::hashline::content_hash(&lines),
        ));
        assert_eq!(
            result.content.lines().next().unwrap(),
            format!("[{}#{tag}]", plan.path)
        );
    }
    assert_eq!(
        std::fs::read_to_string(plans_dir(&after).join(format!("{}.md", v2.plan_id)))
            .expect("v2 计划文件"),
        expected_v2
    );

    // 没有遗留的 Draft：新草稿已被 exit_plan 提走，底版不是 Draft。
    assert!(
        after
            .plans
            .iter()
            .all(|plan| plan.status != PlanStatus::Draft)
    );
    h.close().await;
}

/// 条目只有变化时才注入：进出 plan 模式只改写模式条目，引擎与沙盒条目不重发。
#[tokio::test]
async fn changing_the_mode_injects_only_the_mode_entry() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "第一问").await;
    h.client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            session_id: id.clone(),
            active: true,
        })
        .await
        .expect("进入 plan 叠加态");
    for _ in 0..2 {
        h.client
            .call::<moc_protocol::SessionContext>(moc_protocol::SessionContextParams {
                session_id: id.clone(),
            })
            .await
            .expect("检查不投递或消费模式提醒");
    }
    h.prompt(&id, "第二问").await;
    h.client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            session_id: id.clone(),
            active: false,
        })
        .await
        .expect("退出 plan 叠加态");
    h.prompt(&id, "第三问").await;

    let requests = upstream.received_requests().await.expect("请求记录");
    assert_eq!(requests.len(), 3);
    let body: serde_json::Value =
        serde_json::from_slice(&requests[1].body).expect("第二个请求 JSON");
    let reminders: Vec<String> = body["messages"]
        .as_array()
        .expect("消息数组")
        .iter()
        .filter_map(|message| message["content"].as_str())
        .filter(|text| text.starts_with("<system-reminder>"))
        .map(str::to_owned)
        .collect();
    assert_eq!(reminders.len(), 2, "两次提示各留下一条提醒：{reminders:?}");

    let loaded = h.load(&id).await;
    let stamps: Vec<_> = loaded
        .entries
        .iter()
        .filter_map(|entry| entry.reminder.as_ref())
        .collect();
    assert_eq!(stamps.len(), 3);
    let first_keys: Vec<&str> = stamps[0]
        .items
        .iter()
        .map(|item| item.key.as_str())
        .collect();
    assert!(
        first_keys.contains(&"sandbox")
            && first_keys.contains(&"local-time")
            && first_keys.contains(&"engine"),
        "首次是全量注入，含引擎提醒：{first_keys:?}"
    );
    let entry_keys = |index: usize| -> Vec<&str> {
        stamps[index]
            .items
            .iter()
            .map(|item| item.key.as_str())
            .collect()
    };
    assert_eq!(
        entry_keys(1),
        vec!["mode"],
        "只有模式变了，引擎、沙盒与时间不该重发"
    );
    assert_eq!(entry_keys(2), vec!["mode"], "退出 plan 同样只更新模式条目");
    let third_body: serde_json::Value =
        serde_json::from_slice(&requests[2].body).expect("第三个请求 JSON");
    let visible: Vec<&str> = third_body["messages"]
        .as_array()
        .expect("消息数组")
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect();
    let last_reminder = visible
        .iter()
        .rev()
        .find(|text| text.starts_with("<system-reminder>"))
        .expect("第三个请求里要能看到最新提醒");
    assert!(
        last_reminder.contains("execution mode no longer applies"),
        "退出 plan 后必须更正旧的只读模式提醒：{last_reminder}"
    );
    h.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Text {
                text: "只读检查".into(),
            }],
            mode: Some(PromptMode::Ask),
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    let first: serde_json::Value = requests[0].body_json().unwrap();
    for request in &requests[1..] {
        let current: serde_json::Value = request.body_json().unwrap();
        assert_eq!(current["messages"][0], first["messages"][0]);
        assert_eq!(
            current["tools"], first["tools"],
            "临时模式不改动工具定义或顺序"
        );
    }
    let ask: serde_json::Value = requests[3].body_json().unwrap();
    assert_eq!(
        ask["messages"]
            .to_string()
            .matches("Ask mode applies")
            .count(),
        1
    );
    h.close().await;
}
