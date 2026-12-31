use super::*;

/// `plan = "none"`：进入与退出计划模式都不切换模型，也不推送模型变化。
#[tokio::test]
async fn plan_role_none_keeps_the_session_model_across_mode_changes() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(text_stream("plain response"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let harness = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "none",
        "",
    )
    .await;
    let session = harness.session(SessionEngine::Standard).await;
    harness.prompt(&session, "first").await;
    let planned = harness
        .client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: session.clone(),
            active: true,
        })
        .await
        .expect("enter plan mode");
    assert_eq!(planned.model, "test/gpt-test:off");
    harness.prompt(&session, "plan").await;
    let exited = harness
        .client
        .call::<SessionPlanMode>(SessionPlanModeParams {
            planning_strategy: None,
            session_id: session,
            active: false,
        })
        .await
        .expect("leave plan mode");
    assert_eq!(exited.model, "test/gpt-test:off");
    assert!(
        !harness
            .updates
            .lock()
            .iter()
            .any(|update| matches!(update, SessionUpdate::ModelChanged { .. })),
        "none 不应产生模型变化通知"
    );
    let models: Vec<String> = upstream
        .received_requests()
        .await
        .expect("capture requests")
        .iter()
        .map(|request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .expect("请求体 JSON")["model"]
                .as_str()
                .expect("请求模型")
                .to_owned()
        })
        .collect();
    assert_eq!(models, ["gpt-test", "gpt-test"]);
    harness.close().await;
}

/// 未选择执行模型时使用审批时的会话模型，不恢复进入计划前的模型。
#[tokio::test]
async fn plan_approval_defaults_to_current_session_model() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    let plan_arguments = json!({
        "title": "Build a small feature",
        "markdown": "# Approved plan\n\n1. Inspect the workspace.\n2. Implement the change.\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n",
    });
    let responses = [
        support::tool_stream(vec![
            ("call_plan", "plan", plan_arguments),
            (
                "call_exit",
                "exit_plan",
                json!({"recommended_execution_strategy":"normal",}),
            ),
        ]),
        text_stream("Implementation started."),
    ];
    let response_index = Arc::new(AtomicUsize::new(0));
    let response_counter = Arc::clone(&response_index);
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let index = response_counter.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_raw(responses[index].clone(), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let harness = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/glm:off",
        "test/ds:off",
        "[providers.test.models.glm]\ncontext_window=100000\nmax_output_tokens=4096\n\
         [providers.test.models.ds]\ncontext_window=100000\nmax_output_tokens=4096\n",
    )
    .await;

    let session = harness
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: true,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("create plan session");
    assert_eq!(session.model, "test/glm:off");
    support::attach_control(&harness.client, &session.id).await;
    harness.prompt(&session.id, "Design the change").await;

    let loaded = harness.load(&session.id).await;
    let plan = loaded
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("提交的计划");
    let approved = harness
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                harness
                    .client
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: session.id.clone(),
                            plan_ids: vec![],
                        },
                    )
                    .await
                    .unwrap()
                    .approvals
                    .pop()
                    .unwrap()
                    .snapshot,
            ),
            session_id: session.id.clone(),
            plan_id: plan.plan_id.clone(),
            action: PlanAction::Execute,
            execution_engine: None,
            execution_model: None,
            auto_execute: false,
            accept_risk: None,
        })
        .await
        .expect("approve plan in place");
    assert_eq!(approved.engine, SessionEngine::Standard);
    let prompt = approved.auto_prompt.as_deref().expect("计划执行指令");
    assert_eq!(
        prompt,
        format!(
            "Read the approved plan at {} in full, then implement it.",
            plan.path
        )
    );
    let reloaded = harness.load(&session.id).await;
    assert_eq!(reloaded.session.engine, SessionEngine::Standard);
    assert_eq!(reloaded.session.model, "test/glm:off");
    harness.prompt(&session.id, prompt).await;
    let committed: Vec<_> = harness
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::UserMessageCommitted { entry } => Some(entry.message.text()),
            _ => None,
        })
        .collect();
    assert_eq!(committed, ["Design the change"]);
    let history = harness.load(&session.id).await;
    let execution: Vec<_> = history
        .entries
        .iter()
        .filter(|entry| entry.plan_execution)
        .map(|entry| entry.context_message().expect("执行上下文"))
        .collect();
    assert_eq!(execution, [moc_llm::Message::user_text(prompt)]);
    assert!(
        history
            .entries
            .iter()
            .all(|entry| !entry.plan_execution_start)
    );
    let models: Vec<String> = upstream
        .received_requests()
        .await
        .expect("capture requests")
        .iter()
        .map(|request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .expect("请求体 JSON")["model"]
                .as_str()
                .expect("请求模型")
                .to_owned()
        })
        .collect();
    assert_eq!(models, ["glm", "glm"]);
    harness.close().await;
}

#[tokio::test]
async fn plan_new_session_inherits_current_model() {
    use serde_json::json;
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("请求 JSON");
            assert_eq!(body["model"], "planner");
            let response = if body
                .to_string()
                .contains("Read the approved plan at local://")
            {
                text_stream("子会话执行")
            } else {
                support::tool_stream(vec![
                    (
                        "save",
                        "plan",
                        json!({"title":"子会话方案", "markdown":"# 方案\n实现接口\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
                    ),
                    ("exit", "exit_plan", json!({"recommended_execution_strategy":"normal",})),
                ])
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/planner:off",
        "test/gpt-test:off",
        "[providers.test.models.planner]\ncontext_window=100000\nmax_output_tokens=4096\n\
         [providers.test.models.executor]\ncontext_window=200000\nmax_output_tokens=4096\n",
    )
    .await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "设计子会话方案").await;
    let plan = h.load(&id).await.plans.pop().expect("待审计划");
    let approved = h
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                h.client
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: id.clone(),
                            plan_ids: vec![],
                        },
                    )
                    .await
                    .unwrap()
                    .approvals
                    .pop()
                    .unwrap()
                    .snapshot,
            ),
            session_id: id.clone(),
            plan_id: plan.plan_id.clone(),
            action: PlanAction::ExecuteNewSession,
            execution_engine: None,
            execution_model: None,
            auto_execute: false,
            accept_risk: None,
        })
        .await
        .expect("新会话审批");
    assert_ne!(approved.session_id, id);
    let child = h.load(&approved.session_id).await;
    assert_eq!(child.session.engine, SessionEngine::Standard);
    assert_eq!(child.session.model, "test/planner:off");
    assert_eq!(child.session.title, "执行计划 - 子会话方案");
    assert_eq!(child.plans[0].status, PlanStatus::Approved);
    assert_eq!(child.plans[0].path, format!("local://{}.md", plan.plan_id));
    assert!(child.entries.is_empty(), "补发指令前不应写入计划正文");
    let parent = h.load(&id).await;
    assert!(parent.session.plan_active);
    assert_eq!(parent.session.model, "test/planner:off");
    support::attach_control(&h.client, &approved.session_id).await;
    assert_eq!(
        h.prompt(
            &approved.session_id,
            approved.auto_prompt.as_deref().expect("执行提示")
        )
        .await
        .message
        .text(),
        "子会话执行"
    );
    let child = h.load(&approved.session_id).await;
    let trigger = &child.entries[0];
    assert!(trigger.plan_execution && trigger.plan_execution_start);
    assert_eq!(trigger.message.text(), approved.auto_prompt.unwrap());
    assert!(!trigger.is_plain_user(), "执行指令不是手动输入");
    let committed: Vec<_> = h
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::UserMessageCommitted { entry } if entry.plan_execution => {
                Some(entry.as_ref().clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(committed, [trigger.clone()]);
    assert!(h.updates.lock().iter().any(|update| matches!(
        update, SessionUpdate::PromptStarted { user_entry_id: Some(id), .. } if id == &trigger.id
    )));
    assert_eq!(parent.plans[0].status, PlanStatus::Approved);
    assert_eq!(h.load(&id).await.entries, parent.entries);
    let h = h.restart().await;
    let restored = h.load(&approved.session_id).await;
    assert_eq!(restored.entries[0], *trigger);
    assert_eq!(restored.session.title, child.session.title);
    h.client
        .call::<moc_protocol::SessionRegenerateTitle>(moc_protocol::SessionRegenerateTitleParams {
            session_id: approved.session_id.clone(),
        })
        .await
        .expect("没有手动输入时也可以从计划重新生成标题");
    assert_eq!(
        h.load(&approved.session_id).await.session.title,
        child.session.title
    );
    h.close().await;
}

/// `execution_model` 单独指定新会话模型；无效 selector 解析失败、零副作用。
#[tokio::test]
async fn plan_new_session_uses_selected_execution_model() {
    use serde_json::json;
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("请求 JSON");
            if body["model"] == "titler" {
                let text = body["messages"][1]["content"].as_str().unwrap();
                assert!(text.contains("子会话方案") && text.contains("实现接口"));
                assert!(!text.contains("local://"));
                return ResponseTemplate::new(200)
                    .set_body_raw(text_stream("实现子会话接口"), "text/event-stream");
            }
            if body
                .to_string()
                .contains("Read the approved plan at local://")
            {
                assert_eq!(body["model"], "executor");
                ResponseTemplate::new(200)
                    .set_body_raw(text_stream("子会话执行"), "text/event-stream")
            } else {
                assert_eq!(body["model"], "planner");
                ResponseTemplate::new(200).set_body_raw(
                    support::tool_stream(vec![
                        (
                            "save",
                            "plan",
                            json!({"title":"子会话方案", "markdown":"# 方案\n实现接口\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"}),
                        ),
                        ("exit", "exit_plan", json!({"recommended_execution_strategy":"normal",})),
                    ]),
                    "text/event-stream",
                )
            }
        })
        .mount(&upstream)
        .await;
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/planner:off",
        "test/gpt-test:off",
        "[providers.test.models.planner]\ncontext_window=100000\nmax_output_tokens=4096\n\
         [providers.test.models.executor]\ncontext_window=200000\nmax_output_tokens=4096\n\
         [providers.test.models.titler]\ncontext_window=100000\nmax_output_tokens=4096\n",
    )
    .await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "设计子会话方案").await;
    let plan = h.load(&id).await.plans.pop().expect("待审计划");
    set_title_role(&h, "test/titler:off").await;

    // 无效 selector：审批报错，不建会话、源会话计划仍待审。
    let rejected = h
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                h.client
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: id.clone(),
                            plan_ids: vec![],
                        },
                    )
                    .await
                    .unwrap()
                    .approvals
                    .pop()
                    .unwrap()
                    .snapshot,
            ),
            session_id: id.clone(),
            plan_id: plan.plan_id.clone(),
            action: PlanAction::ExecuteNewSession,
            execution_engine: None,
            execution_model: Some("test/missing:off".into()),
            auto_execute: false,
            accept_risk: None,
        })
        .await;
    assert!(rejected.is_err());
    assert_eq!(h.load(&id).await.plans[0].status, PlanStatus::Submitted);
    let sessions = h
        .client
        .call::<SessionList>(SessionListParams {})
        .await
        .expect("会话列表");
    assert_eq!(sessions.sessions.len(), 1);

    let approved = h
        .client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                h.client
                    .call::<moc_protocol::SessionPlanContract>(
                        moc_protocol::SessionPlanContractParams {
                            session_id: id.clone(),
                            plan_ids: vec![],
                        },
                    )
                    .await
                    .unwrap()
                    .approvals
                    .pop()
                    .unwrap()
                    .snapshot,
            ),
            session_id: id.clone(),
            plan_id: plan.plan_id.clone(),
            action: PlanAction::ExecuteNewSession,
            execution_engine: None,
            execution_model: Some("test/executor:off".into()),
            auto_execute: false,
            accept_risk: None,
        })
        .await
        .expect("新会话审批");
    let child = h.load(&approved.session_id).await;
    assert_eq!(child.session.model, "test/executor:off");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while h.load(&approved.session_id).await.session.title != "执行计划 - 实现子会话接口"
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("后台标题模型应根据获批计划生成带前缀的短标题");
    let parent = h.load(&id).await;
    assert_eq!(parent.session.model, "test/planner:off");
    assert!(parent.session.plan_active);
    assert_eq!(
        h.prompt(
            &approved.session_id,
            approved.auto_prompt.as_deref().expect("执行提示")
        )
        .await
        .message
        .text(),
        "子会话执行"
    );
    h.close().await;
}

/// 保存配置后既有会话必须重新读取指令文件，而不是复用首次提示的缓存。
#[tokio::test]
async fn config_save_invalidates_the_session_instruction_cache() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|_: &wiremock::Request| {
            ResponseTemplate::new(200).set_body_raw(text_stream("好的"), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    std::fs::write(
        h.root.path().join("work/AGENTS.md"),
        "配置后指令：始终使用中文回答\n",
    )
    .expect("写指令文件");
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "第一次").await;
    let cwd = h.root.path().join("work").to_string_lossy().into_owned();
    let reply = h
        .client
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .expect("读取配置");
    let ConfigReply::Settings(document) = reply else {
        panic!("设置文档");
    };
    let mut edited = document.document.clone();
    edited["context_files"] = serde_json::json!({"enabled": true});
    h.client
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd,
            document: edited,
            revision: document.revision,
        })
        .await
        .expect("保存配置");
    h.prompt(&id, "第二次").await;
    let requests = upstream.received_requests().await.expect("请求记录");
    let first: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(
        !first.to_string().contains("配置后指令"),
        "指令文件未启用时不得进入系统提示"
    );
    let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert!(
        second.to_string().contains("配置后指令"),
        "保存配置后既有会话必须重新读取指令文件"
    );
    h.close().await;
}

#[tokio::test]
async fn truncated_context_files_emit_guard_notice_once_per_load() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("ok"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    std::fs::write(
        h.root.path().join("work/AGENTS.md"),
        "配置后指令：".to_string() + &"始终使用中文回答 ".repeat(80),
    )
    .expect("写超大指令文件");
    let cwd = h.root.path().join("work").to_string_lossy().into_owned();
    let reply = h
        .client
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .expect("读取配置");
    let ConfigReply::Settings(document) = reply else {
        panic!("设置文档");
    };
    let mut edited = document.document.clone();
    edited["context_files"] = serde_json::json!({"enabled": true, "max_tokens": 20});
    h.client
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd,
            document: edited,
            revision: document.revision,
        })
        .await
        .expect("保存配置");
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "第一轮").await;
    h.prompt(&id, "第二轮").await;
    let notices: Vec<String> = h
        .updates
        .lock()
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::GuardNotice {
                message,
                terminal: false,
                ..
            } => Some(message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "同一会话缓存周期只应在 UI 提示一次：{notices:?}"
    );
    assert!(
        notices[0].contains("20 token"),
        "提示应包含预算上限：{notices:?}"
    );
    h.close().await;
}

async fn set_title_role(h: &Harness, role: &str) {
    let cwd = h.root.path().join("work").display().to_string();
    let ConfigReply::Settings(document) = h
        .client
        .call::<ConfigManage>(ConfigAction::Read {
            scope: ConfigScope::Global,
            cwd: cwd.clone(),
        })
        .await
        .expect("读取配置")
    else {
        panic!("预期配置文档");
    };
    let mut edited = document.document;
    edited["models"]["roles"]["title"] = serde_json::json!(role);
    h.client
        .call::<ConfigManage>(ConfigAction::Save {
            scope: ConfigScope::Global,
            cwd,
            document: edited,
            revision: document.revision,
        })
        .await
        .expect("保存 title 角色配置");
}

/// 两阶段会话标题生成：首条含图片（含纯图片与先图后换行正文）、指定语言注入模型提示词、
/// 非多模态标题模型收到 `[image]` 占位、弱首轮补命名与用户手动 `/rename` 竞态保护。
#[tokio::test]
async fn auto_title_supports_image_prompts_model_language_and_rename_guard() {
    use serde_json::Value;
    let upstream = MockServer::builder().start().await;
    let title_requests = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&title_requests);
    let title_delay_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let delay_ref = Arc::clone(&title_delay_ms);
    let live_prompt = Arc::new(tokio::sync::Notify::new());
    let live_started = Arc::clone(&live_prompt);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let is_title = body["messages"]
                .as_array()
                .and_then(|msgs| msgs.first())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|s| s.contains("Generate a concise, descriptive title"));
            if is_title {
                captured.lock().push(body.clone());
                let reply = if body["messages"][0]["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("KEEP_TITLE"))
                {
                    let recent = body["messages"][1]["content"].as_str().unwrap();
                    if recent.contains("实现远程连接") {
                        "开发远程连接"
                    } else {
                        "KEEP_TITLE"
                    }
                } else if body["model"] == "titler-vision" {
                    "\"截图布局错位排查\"."
                } else if body["messages"][1]["content"] == "[image]" {
                    "[image]"
                } else if body["messages"][1]["content"]
                    .as_str()
                    .is_some_and(|text| text.contains(r#""source_message":"写一句问候语""#))
                {
                    "问候"
                } else {
                    "Fix Image Title"
                };
                let delay = delay_ref.load(std::sync::atomic::Ordering::Acquire);
                let mut template = ResponseTemplate::new(200)
                    .set_body_raw(text_stream(reply), "text/event-stream");
                if delay > 0 {
                    template = template.set_delay(std::time::Duration::from_millis(delay));
                }
                return template;
            }
            if body["messages"]
                .as_array()
                .and_then(|messages| messages.last())
                .is_some_and(|message| message["content"] == "核对侧栏交互")
            {
                live_started.notify_one();
                return ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(2))
                    .set_body_raw(text_stream("主回复完成"), "text/event-stream");
            }
            ResponseTemplate::new(200).set_body_raw(text_stream("主回复完成"), "text/event-stream")
        })
        .mount(&upstream)
        .await;

    // 场景 1：指定多模态标题模型 + 自定义语言 + 纯图片首条消息（即时 `[image]`，随后异步升级）。
    let extra = "\
[session]\n\
title_language='Japanese'\n\
[providers.test.models.vision-main]\n\
context_window=100000\n\
max_output_tokens=4096\n\
input=['text','image']\n\
[providers.test.models.titler-vision]\n\
context_window=100000\n\
max_output_tokens=4096\n\
reasoning=true\n\
thinking_levels=['low','high']\n\
input=['text','image']\n\
[providers.test.models.titler-text]\n\
context_window=100000\n\
max_output_tokens=4096\n\
input=['text']\n";
    let h = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/vision-main:off",
        "test/vision-main:off",
        extra,
    )
    .await;
    // 通过配置保存接口设置 models.roles.title，同时验证热更新生效。
    set_title_role(&h, "test/titler-vision").await;
    let id = h.session(SessionEngine::Standard).await;
    h.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id.clone(),
            input: vec![InputPart::Image {
                number: None,
                source: moc_llm::ImageSource::Url("https://example.invalid/shot.png".into()),
                detail: None,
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
        .expect("纯图首轮提示成功");

    // 等待后台标题升级完成。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let loaded = h.load(&id).await;
        if loaded.session.title == "截图布局错位排查" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "期望异步标题升级为 AI 标题，实际仍为：{:?}",
            loaded.session.title
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 先收到 `[image]` 占位，再收到模型标题；标题请求使用指定语言和模型默认思考等级。
    let title_events: Vec<String> = h
        .updates
        .lock()
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::TitleChanged { title } => Some(title.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(title_events, vec!["[image]", "截图布局错位排查"]);
    let reqs = title_requests.lock().clone();
    assert_eq!(reqs.len(), 1);
    assert!(
        reqs[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Write the title in Japanese."),
        "标题提示词应注入语言配置：{:?}",
        reqs[0]["messages"][0]
    );
    assert_eq!(
        reqs[0].get("reasoning_effort").and_then(Value::as_str),
        Some("low"),
        "标题模型不支持 off 时应使用默认思考等级：{:?}",
        reqs[0]
    );
    h.close().await;

    // 场景 2：纯文本标题模型遇纯图只接收占位，不暴露 URL 或图像数据。
    title_requests.lock().clear();
    let h2 = Harness::with_roles(
        &upstream.uri(),
        "openai_chat",
        "test/vision-main:off",
        "test/vision-main:off",
        extra,
    )
    .await;
    set_title_role(&h2, "test/titler-text").await;
    let id2 = h2.session(SessionEngine::Standard).await;
    h2.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id2.clone(),
            input: vec![InputPart::Image {
                number: None,
                source: moc_llm::ImageSource::Url("https://example.invalid/shot.png".into()),
                detail: None,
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
        .expect("纯图提示成功");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while title_requests.lock().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("纯图应向文本标题模型发送占位");
    assert_eq!(h2.load(&id2).await.session.title, "[image]");
    let reqs = std::mem::take(&mut *title_requests.lock());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["messages"][1]["content"], "[image]");

    // 场景 3：文本模型收到正文和图片占位；换成视觉模型后从历史恢复预览。
    let id3 = h2.session(SessionEngine::Standard).await;
    h2.client
        .call::<SessionPrompt>(PromptParams {
            session_id: id3.clone(),
            input: vec![
                InputPart::Image {
                    number: None,
                    source: moc_llm::ImageSource::Url("https://example.invalid/shot.png".into()),
                    detail: None,
                },
                InputPart::Text {
                    text: "\n帮我修复标题截断问题".into(),
                },
            ],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .expect("图文提示成功");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if h2.load(&id3).await.session.title == "Fix Image Title" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "期望图文消息异步生成标题，实际：{:?}",
            h2.load(&id3).await.session.title
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let reqs = title_requests.lock().clone();
    assert_eq!(reqs.len(), 1);
    let text = reqs[0]["messages"][1]["content"].as_str().unwrap();
    assert!(text.contains("帮我修复标题截断问题") && text.contains("[image]"));
    assert!(!text.contains("shot.png"));
    set_title_role(&h2, "test/titler-vision").await;
    h2.client
        .call::<moc_protocol::SessionRegenerateTitle>(moc_protocol::SessionRegenerateTitleParams {
            session_id: id3.clone(),
        })
        .await
        .unwrap();
    let reqs = title_requests.lock().clone();
    let parts = reqs.last().unwrap()["messages"][1]["content"]
        .as_array()
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert!(
        parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("帮我修复标题截断问题")
    );
    assert_eq!(
        parts[1]["image_url"]["url"],
        "https://example.invalid/shot.png"
    );
    assert_eq!(parts[1]["image_url"]["detail"], "low");
    set_title_role(&h2, "test/titler-text").await;

    // 场景 4：后台标题慢返回期间用户手动 /rename，异步返回不得覆盖用户标题。
    title_delay_ms.store(250, std::sync::atomic::Ordering::Release);
    let id4 = h2.session(SessionEngine::Standard).await;
    h2.prompt(&id4, "帮我排查性能问题").await;
    h2.client
        .call::<moc_protocol::SessionRename>(moc_protocol::SessionRenameParams {
            session_id: id4.clone(),
            title: "用户手动标题".into(),
        })
        .await
        .expect("手动重命名");
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    assert_eq!(h2.load(&id4).await.session.title, "用户手动标题");

    // 场景 5：title = inherit 时继承当前会话主模型，支持 off 时关闭思考。
    title_delay_ms.store(0, std::sync::atomic::Ordering::Release);
    title_requests.lock().clear();
    set_title_role(&h2, "inherit").await;
    let id5 = h2.session(SessionEngine::Standard).await;
    h2.prompt(&id5, "重构工作区配置加载流程").await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if h2.load(&id5).await.session.title == "Fix Image Title" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "inherit 应触发主模型生成标题，实际：{:?}",
            h2.load(&id5).await.session.title
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(title_requests.lock()[0]["model"], "vision-main");
    assert_eq!(title_requests.lock()[0]["reasoning_effort"], "none");

    // 第三轮仍是同一任务，第六轮换题。只发送最近五条用户请求和当前标题。
    h2.prompt(&id5, "补上测试").await;
    assert_eq!(title_requests.lock().len(), 1);
    h2.prompt(&id5, "覆盖配置缺失的情况").await;
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while title_requests.lock().len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("第三轮应评估标题");
    h2.prompt(&id5, "运行测试").await;
    h2.prompt(&id5, "提交改动").await;
    assert_eq!(h2.load(&id5).await.session.title, "Fix Image Title");
    assert_eq!(title_requests.lock().len(), 2);
    h2.prompt(&id5, "接下来实现远程连接").await;
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while h2.load(&id5).await.session.title != "开发远程连接" {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("第六轮应改为新任务的标题");
    {
        let requests = title_requests.lock();
        assert_eq!(requests.len(), 3);
        let recent = requests[2]["messages"][1]["content"].as_str().unwrap();
        assert!(recent.contains("Fix Image Title"));
        assert!(recent.contains("补上测试"));
        assert!(!recent.contains("重构工作区配置加载流程"));
        assert!(!recent.contains("主回复完成"));
    }

    // 弱首轮只显示临时标题，下一次明确输入补生成一次。
    title_requests.lock().clear();
    let id6 = h2.session(SessionEngine::Standard).await;
    let initial_title = h2.load(&id6).await.session.title;
    h2.prompt(&id6, "hi").await;
    h2.prompt(&id6, "继续").await;
    assert_eq!(h2.load(&id6).await.session.title, "hi");
    assert!(title_requests.lock().is_empty());
    h2.prompt(&id6, "写一句问候语").await;
    let original = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let loaded = h2.load(&id6).await;
            if loaded.session.title == "问候" {
                break loaded;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("首条消息的模型标题应已写入");
    h2.prompt(&id6, "改成日语").await;
    assert_eq!(title_requests.lock().len(), 1);
    assert_eq!(h2.load(&id6).await.session.title, "问候");

    // 回退首条消息后，改写后的输入应重新触发命名。
    let rewound = h2
        .client
        .call::<moc_protocol::SessionRewind>(moc_protocol::SessionRewindParams {
            session_id: id6.clone(),
            entry_id: original.entries[0].id.clone(),
            max_entries: None,
            omit_auxiliary: false,
        })
        .await
        .expect("回退首条用户消息");
    assert_eq!(rewound.session.id, id6);
    assert!(rewound.entries.is_empty());
    assert_eq!(rewound.session.title, initial_title);
    h2.prompt(&id6, "修复会话标题生成").await;
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while h2.load(&id6).await.session.title != "Fix Image Title" {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("改写后的首条消息应生成新标题");

    let locked = h2.session(SessionEngine::Standard).await;
    h2.prompt(&locked, "看看这个").await;
    h2.client
        .call::<moc_protocol::SessionRename>(moc_protocol::SessionRenameParams {
            session_id: locked.clone(),
            title: initial_title.clone(),
        })
        .await
        .unwrap();
    let before = title_requests.lock().len();
    h2.prompt(&locked, "对比两套缓存实现").await;
    h2.prompt(&locked, "实现远程连接").await;
    assert_eq!(h2.load(&locked).await.session.title, initial_title);
    assert_eq!(title_requests.lock().len(), before);

    // 场景 6：主请求仍在等待，标题请求使用完整历史内的两次手动输入，避开助手回复。
    let id7 = h2.session(SessionEngine::Standard).await;
    let rename = |title: &str| moc_protocol::SessionRenameParams {
        session_id: id7.clone(),
        title: title.to_owned(),
    };
    h2.client
        .call::<moc_protocol::SessionRename>(rename("原会话标题"))
        .await
        .unwrap();
    h2.prompt(&id7, &format!("核对工作区布局\n{}", "附录".repeat(2_500)))
        .await;
    let client = h2.client.clone();
    let session_id = id7.clone();
    let running = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id,
                input: vec![InputPart::Text {
                    text: "核对侧栏交互".into(),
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
    tokio::time::timeout(std::time::Duration::from_secs(1), live_prompt.notified())
        .await
        .unwrap();
    h2.client
        .call::<moc_protocol::SessionRegenerateTitle>(moc_protocol::SessionRegenerateTitleParams {
            session_id: id7.clone(),
        })
        .await
        .unwrap();
    assert!(!running.is_finished(), "标题应在主请求完成前写回");
    assert_eq!(h2.load(&id7).await.session.title, "Fix Image Title");
    {
        let requests = title_requests.lock();
        let material = requests.last().unwrap()["messages"][1]["content"]
            .as_str()
            .unwrap();
        assert!(material.contains("核对工作区布局"));
        assert!(material.contains("核对侧栏交互"));
        assert!(!material.contains("主回复完成"));
    }
    h2.client
        .call::<moc_protocol::SessionRename>(rename("运行中手动改名"))
        .await
        .unwrap();
    running.await.unwrap().unwrap();
    assert_eq!(h2.load(&id7).await.session.title, "运行中手动改名");
    h2.close().await;
}

/// `/swarm` 与 `/goal` 起手都应自动生成标题，纯 `/goal` 会话支持从目标重生成，
/// 且计划会话处于默认标题时不会拿自动生成的执行指令覆盖标题。
#[tokio::test]
async fn auto_title_covers_swarm_goal_and_skips_generated_plan_prompt() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(support::tool_stream(vec![(
                "call_plan",
                "plan",
                serde_json::json!({"title":"子会话方案","markdown":"# 方案\n实现接口"}),
            )])),
        )
        .up_to_n_times(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text_stream("ok")))
        .mount(&upstream)
        .await;

    let h = Harness::for_frontend("tui", &upstream.uri(), "").await;

    // 1. 含计划的会话若标题回到默认占位，自动生成的执行提示不应作为标题来源。
    let plan_sid = h.session(SessionEngine::Standard).await;
    h.client
        .call::<moc_protocol::SessionPrompt>(moc_protocol::PromptParams {
            session_id: plan_sid.clone(),
            input: vec![InputPart::Text {
                text: "设计一个方案".into(),
            }],
            mode: None,
            enter_plan: true,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();
    h.client
        .call::<moc_protocol::SessionRename>(moc_protocol::SessionRenameParams {
            session_id: plan_sid.clone(),
            title: "New session".into(),
        })
        .await
        .unwrap();
    h.prompt(&plan_sid, "Execute the approved plan.").await;
    let loaded = h.load(&plan_sid).await;
    assert_eq!(loaded.session.title, "New session");
    assert!(
        loaded.entries.iter().any(|entry| {
            entry.is_plain_user() && entry.message.text() == "Execute the approved plan."
        }),
        "没有批准操作时，手动发送的同文应正常显示"
    );

    // 2. `/swarm <task>` 起手应生成会话标题。
    let swarm_sid = h.session(SessionEngine::Standard).await;
    h.client
        .call::<moc_protocol::methods::SwarmStart>(moc_protocol::methods::SwarmStartParams {
            session_id: swarm_sid.clone(),
            input: vec![InputPart::Text {
                text: "修复解析器并独立验收".into(),
            }],
        })
        .await
        .unwrap();
    assert_eq!(
        h.load(&swarm_sid).await.session.title,
        "修复解析器并独立验收"
    );

    // 3. `/goal <objective>` 起手应生成会话标题，且支持从 `GoalChange` 重生成。
    let goal_sid = h.session(SessionEngine::Standard).await;
    h.client
        .call::<moc_protocol::methods::SessionGoal>(moc_protocol::methods::SessionGoalParams {
            session_id: goal_sid.clone(),
            action: moc_protocol::methods::GoalAction::Create {
                objective: "补全发布脚本校验".into(),
            },
        })
        .await
        .unwrap();
    assert_eq!(h.load(&goal_sid).await.session.title, "补全发布脚本校验");
    h.client
        .call::<moc_protocol::methods::SessionGoal>(moc_protocol::methods::SessionGoalParams {
            session_id: goal_sid.clone(),
            action: moc_protocol::methods::GoalAction::Pause,
        })
        .await
        .unwrap();
    h.client
        .call::<moc_protocol::SessionRename>(moc_protocol::SessionRenameParams {
            session_id: goal_sid.clone(),
            title: "临时标题".into(),
        })
        .await
        .unwrap();
    h.client
        .call::<moc_protocol::SessionRegenerateTitle>(moc_protocol::SessionRegenerateTitleParams {
            session_id: goal_sid.clone(),
        })
        .await
        .unwrap();
    assert_eq!(h.load(&goal_sid).await.session.title, "补全发布脚本校验");

    h.close().await;
}

#[tokio::test]
async fn session_fork_rpc_handles_title_cut_and_busy_guard() {
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_string_contains("阻塞这一轮"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_millis(400))
                .set_body_raw(text_stream("慢回复"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(text_stream("标准回复"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let sid = h.session(SessionEngine::Standard).await;
    h.client
        .call::<moc_protocol::SessionRename>(moc_protocol::SessionRenameParams {
            session_id: sid.clone(),
            title: "主分支".into(),
        })
        .await
        .unwrap();
    h.prompt(&sid, "第一轮问题").await;
    let loaded = h.load(&sid).await;
    let user_entry = loaded
        .entries
        .iter()
        .find(|entry| entry.message.role == moc_protocol::Role::User && entry.reminder.is_none())
        .expect("应存在用户消息条目");
    assert!(loaded.entries.len() >= 2);

    // 1. 整会话分叉：得到新会话，保留历史，历史用量归零。
    let forked = h
        .client
        .call::<moc_protocol::SessionFork>(moc_protocol::SessionForkParams {
            session_id: sid.clone(),
            entry_id: None,
            title: None,
        })
        .await
        .expect("整会话分叉应成功");
    assert_eq!(forked.session.forked_from.as_deref(), Some(sid.as_str()));
    assert_eq!(forked.session.title, "主分支 (fork)");
    assert!(forked.restored_user.is_none());
    let fork_usage = h
        .client
        .call::<moc_protocol::SessionUsage>(moc_protocol::SessionUsageParams {
            session_id: forked.session.id.clone(),
        })
        .await
        .expect("用量查询");
    assert_eq!(fork_usage.total.calls, 0, "分叉会话历史用量应归零");

    // 2. 用户消息处分叉：返回 restored_user，新会话可独立发送新提问。
    let fork_edit = h
        .client
        .call::<moc_protocol::SessionFork>(moc_protocol::SessionForkParams {
            session_id: sid.clone(),
            entry_id: Some(user_entry.id.clone()),
            title: Some("改写分支".into()),
        })
        .await
        .expect("用户消息处分叉");
    assert_eq!(fork_edit.session.title, "改写分支");
    assert_eq!(
        fork_edit.restored_user.as_ref().map(|e| e.message.text()),
        Some("第一轮问题".to_owned())
    );

    // 3. 运行中拒绝分叉。
    let client = h.client.clone();
    let sid_clone = sid.clone();
    let running = tokio::spawn(async move {
        client
            .call::<SessionPrompt>(PromptParams {
                session_id: sid_clone,
                input: vec![InputPart::Text {
                    text: "阻塞这一轮".into(),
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
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let busy = h
        .client
        .call::<moc_protocol::SessionFork>(moc_protocol::SessionForkParams {
            session_id: sid.clone(),
            entry_id: None,
            title: None,
        })
        .await;
    assert!(busy.is_err(), "本端运行中的会话必须拒绝分叉");
    running.await.unwrap().unwrap();
    h.close().await;
}
