use super::*;

#[tokio::test]
async fn plan_tools_write_then_exit_emit_review_only_on_exit() {
    moc_core::i18n::init("zh");
    use std::sync::atomic::{AtomicUsize, Ordering};

    use moc_protocol::methods::{
        PlanAction, PlanStatus, SessionPlanApprove, SessionPlanApproveParams,
    };
    use serde_json::json;

    let plan_arguments = json!({
        "title": "Build a small feature",
        "markdown": "# Approved plan\n\n1. Inspect the workspace.\n2. Implement the change.\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n",
    })
    .to_string();
    let plan_chunk = json!({
        "id": "chatcmpl-plan",
        "model": "model",
        "choices": [{
            "index": 0,
            "delta": {
                "role": "assistant",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_plan",
                    "type": "function",
                    "function": {"name": "plan", "arguments": plan_arguments},
                }, {
                    "index": 1,
                    "id": "call_exit",
                    "type": "function",
                    "function": {"name": "exit_plan", "arguments": r#"{"recommended_execution_strategy":"normal"}"#},
                }],
            },
            "finish_reason": null,
        }],
    });
    let plan_response = format!(
        "data: {plan_chunk}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    );
    let text_response = concat!(
        "data: {\"id\":\"chatcmpl-implementation\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Implementation started.\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let response_index = Arc::new(AtomicUsize::new(0));
    let response_counter = Arc::clone(&response_index);
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |request: &wiremock::Request| {
            let body = match response_counter.fetch_add(1, Ordering::SeqCst) {
                0 => plan_response.clone(),
                1 => {
                    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                    let uri = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|message| message["content"].as_str())
                        .find_map(|text| text.strip_prefix("Read the approved plan at "))
                        .and_then(|text| text.split_whitespace().next())
                        .expect("从新会话的执行指令取得计划 URI");
                    support::tool_stream(vec![("read-plan", "read", json!({"path":uri}))])
                }
                _ => text_response.to_owned(),
            };
            ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let root = tempfile::tempdir().expect("temporary project root");
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&cwd).expect("create workspace");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "language='zh'\n[models.roles]\ndefault='test/model:off'\nexplore='test/model:off'\nplan='test/model:off'\ntitle='local'\n\
             [providers.test]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             [providers.test.models.model]\ncontext_window=100000\nmax_output_tokens=4096\n\
             [session]\ndir={:?}\n\
             [context_files]\nenabled=false\n\
             [compaction]\nenabled=false\n",
            upstream.uri(),
            sessions.to_string_lossy(),
        ),
    ).expect("write config");

    let core = Core::new(CoreConfig {
        home,
        cwd,
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: Client::new(),
        ptc_worker: None,
    })
    .expect("construct core");
    let (core_side, frontend_side) = transport::duplex(64 * 1024);
    let server = core.server(ServerOptions::default());
    let connection = server.spawn(core_side);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = Arc::clone(&updates);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "moc-core-plan-test".into(),
        version: "0.1.0".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        update_sink.lock().push(params.update);
        std::future::ready(())
    })
    .connect(frontend_side)
    .await
    .expect("connect embedded protocol client");

    let session = client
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
    support::attach_control(&client, &session.id).await;
    let submitted = client
        .call::<SessionPrompt>(PromptParams {
            session_id: session.id.clone(),
            input: vec![InputPart::Text {
                text: "Design the change".into(),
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
        .expect("submit plan via model tool call");
    assert_eq!(submitted.finish_reason, moc_llm::FinishReason::Stop);
    assert!(
        submitted
            .message
            .tool_calls()
            .any(|call| call.name == "plan")
    );
    let notifications = updates.lock().clone();
    let exit_started = notifications
        .iter()
        .position(|update| {
            matches!(update,
                SessionUpdate::ToolStarted { name, .. } if name == "exit_plan"
            )
        })
        .expect("退出计划工具开始");
    let reviewed = notifications
        .iter()
        .position(|update| matches!(update, SessionUpdate::PlanSubmitted { .. }))
        .expect("计划审阅通知");
    assert!(reviewed > exit_started, "写入工具不得提前触发审阅");
    assert!(
        submitted
            .message
            .tool_calls()
            .any(|call| call.name == "exit_plan")
    );
    assert!(
        updates
            .lock()
            .iter()
            .any(|update| matches!(update, SessionUpdate::PlanSubmitted { .. }))
    );
    let parent = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: session.id.clone(),
            max_entries: None,
            read_only: false,
        })
        .await
        .expect("load submitted plan");
    let plan = parent
        .plans
        .iter()
        .find(|plan| plan.status == PlanStatus::Submitted)
        .expect("submitted plan projection");
    assert_eq!(plan.path, format!("local://{}.md", plan.plan_id));
    let paths = moc_core::session::store::SessionStore::new(&sessions).paths_for(
        std::path::Path::new(&parent.session.cwd),
        &session.id,
        parent.session.created_at_ms,
    );
    assert_eq!(
        std::fs::read_to_string(paths.plans().join(format!("{}.md", plan.plan_id)))
            .expect("实体计划文件"),
        plan.markdown
    );
    assert!(parent.session.plan_active);
    assert!(!plan.path.contains("/sessions/"));
    let approved = client
        .call::<SessionPlanApprove>(SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: Some(
                client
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
            session_id: session.id,
            plan_id: plan.plan_id.clone(),
            action: PlanAction::ExecuteNewSession,
            execution_engine: None,
            execution_model: None,
            auto_execute: false,
            accept_risk: None,
        })
        .await
        .expect("approve into new session");
    assert_eq!(approved.engine, SessionEngine::Standard);
    let prompt = format!(
        "Read the approved plan at {} in full, then implement it.",
        plan.path
    );
    assert_eq!(approved.auto_prompt.as_deref(), Some(prompt.as_str()));
    assert!(approved.plan_markdown.is_none());

    let child = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: approved.session_id.clone(),
            max_entries: None,
            read_only: false,
        })
        .await
        .expect("load child session");
    assert_eq!(child.session.engine, SessionEngine::Standard);
    assert!(child.entries.is_empty());
    assert_eq!(child.plans[0].markdown, plan.markdown);
    let implementation = client
        .call::<SessionPrompt>(PromptParams {
            session_id: approved.session_id,
            input: vec![InputPart::Text {
                text: approved.auto_prompt.unwrap(),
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
        .expect("start approved implementation");
    assert_eq!(implementation.message.text(), "Implementation started.");

    let requests = upstream
        .received_requests()
        .await
        .expect("capture upstream requests");
    assert_eq!(requests.len(), 3);
    let plan_request: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("plan request JSON");
    let plan_tools = plan_request["tools"].as_array().expect("plan tool list");
    assert!(
        plan_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "plan")
    );
    // 模式不裁剪声明面：写工具 schema 仍在表中，执行时才被 plan 模式拒绝。
    assert!(
        plan_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "edit")
    );
    assert!(
        plan_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "write")
    );
    let implementation_request: serde_json::Value =
        serde_json::from_slice(&requests[1].body).expect("implementation request JSON");
    let initial = implementation_request["messages"].to_string();
    assert_eq!(initial.matches(&prompt).count(), 1);
    assert!(!initial.contains("<active-plan"));
    assert!(!initial.contains("Inspect the workspace."));
    let after_read: serde_json::Value = serde_json::from_slice(&requests[2].body).unwrap();
    let messages = after_read["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| {
        message["role"] == "tool"
            && message["content"]
                .to_string()
                .contains("Inspect the workspace.")
    }));

    core.shutdown().await;
    drop(client);
    drop(connection);
    drop(server);
}

#[tokio::test]
async fn model_read_then_edit_updates_the_workspace_and_replays_tool_results() {
    moc_core::i18n::init("zh");
    use std::sync::atomic::{AtomicUsize, Ordering};

    use moc_core::hashline::{content_hash, tag_of, tag_text};
    use serde_json::{Value, json};

    let tag = tag_text(tag_of(content_hash(&[
        "old value".to_owned(),
        "second value".to_owned(),
    ])));
    let read_arguments = json!({"path": "target.txt"});
    let edit_arguments = json!({
        "path": "target.txt",
        "tag": tag,
        "edits": {"replace": [{"from": 1, "to": 2, "text": "new value"}]},
    });
    let tool_response = |call_id: &str, name: &str, arguments: &Value| {
        let first = json!({
            "id": format!("chatcmpl-{call_id}"),
            "model": "model",
            "choices": [{"index": 0, "delta": {
                "role": "assistant",
                "tool_calls": [{"index": 0, "id": call_id, "type": "function", "function": {
                    "name": name,
                    "arguments": arguments.to_string(),
                }}],
            }, "finish_reason": null}],
        });
        format!(
            "data: {first}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        )
    };
    let responses = [
        tool_response("call_read", "read", &read_arguments),
        tool_response("call_edit", "edit", &edit_arguments),
        concat!(
            "data: {\"id\":\"chatcmpl-done\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Updated target.txt.\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ).to_owned(),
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

    let root = tempfile::tempdir().expect("temporary project root");
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&cwd).expect("create workspace");
    std::fs::write(cwd.join("target.txt"), "old value\nsecond value\n")
        .expect("create edit target");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "language='zh'\n[models.roles]\ndefault='test/model:off'\nexplore='test/model:off'\nplan='test/model:off'\ntitle='local'\n\
             [providers.test]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             [providers.test.models.model]\ncontext_window=100000\nmax_output_tokens=4096\n\
             [session]\ndir={:?}\n\
             [context_files]\nenabled=false\n\
             [compaction]\nenabled=false\n",
            upstream.uri(),
            sessions.to_string_lossy(),
        ),
    ).expect("write config");

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: Client::new(),
        ptc_worker: None,
    })
    .expect("construct core");
    let (core_side, frontend_side) = transport::duplex(64 * 1024);
    let server = core.server(ServerOptions::default());
    let connection = server.spawn(core_side);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = Arc::clone(&updates);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "moc-core-tool-test".into(),
        version: "0.1.0".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        update_sink.lock().push(params.update);
        std::future::ready(())
    })
    .connect(frontend_side)
    .await
    .expect("connect embedded protocol client");

    let session = client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("create session");
    support::attach_control(&client, &session.id).await;
    let result = client
        .call::<SessionPrompt>(PromptParams {
            session_id: session.id.clone(),
            input: vec![InputPart::Text {
                text: "Read and update target.txt".into(),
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
        .expect("run read-edit-tool prompt");

    assert_eq!(result.message.text(), "Updated target.txt.");
    assert_eq!(
        std::fs::read_to_string(cwd.join("target.txt")).unwrap(),
        "new value\n"
    );
    let loaded = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: session.id,
            max_entries: None,
            read_only: false,
        })
        .await
        .expect("load persisted tool history");
    let results: Vec<_> = loaded
        .entries
        .iter()
        .filter(|entry| entry.message.role == moc_llm::Role::Tool)
        .collect();
    assert_eq!(results.len(), 2);
    let read_output = results[0]
        .message
        .content
        .iter()
        .find_map(|part| match part {
            moc_llm::ContentPart::ToolResult(result) => Some(result.content.as_str()),
            _ => None,
        })
        .expect("read tool result content");
    let edit_output = results[1]
        .message
        .content
        .iter()
        .find_map(|part| match part {
            moc_llm::ContentPart::ToolResult(result) => Some(result.content.as_str()),
            _ => None,
        })
        .expect("edit tool result content");
    assert!(read_output.contains("1│old value") && read_output.contains(&format!("#{tag}]")));
    assert!(edit_output.contains("+ ") && edit_output.contains("new value"));
    {
        let updates = updates.lock();
        assert_eq!(
            updates
                .iter()
                .filter(|update| matches!(update, SessionUpdate::ToolFinished { .. }))
                .count(),
            2
        );
        assert!(updates.iter().any(|update| matches!(
        update,
        SessionUpdate::ToolFinished { tool_call_id, status: moc_protocol::methods::ToolStatus::Completed, .. }

            if tool_call_id == "call_edit"
    )));
    }

    core.shutdown().await;
    drop(client);
    drop(connection);
    drop(server);
}

#[tokio::test]
async fn write_enforces_byte_limit_after_crlf_normalization() {
    use serde_json::json;

    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            support::tool_stream(vec![
                (
                    "overflow",
                    "write",
                    json!({"path":"overflow.txt", "content":"雪\nxy\n"}),
                ),
                (
                    "at_limit",
                    "write",
                    json!({"path":"at-limit.txt", "content":"雪\nx\n"}),
                ),
            ]),
            "text/event-stream",
        ))
        .up_to_n_times(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(text_stream("写入测试完成"), "text/event-stream"),
        )
        .mount(&upstream)
        .await;

    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.output]\nmax_file_bytes=8",
    )
    .await;
    let overflow = h.root.path().join("work/overflow.txt");
    let at_limit = h.root.path().join("work/at-limit.txt");
    for file in [&overflow, &at_limit] {
        std::fs::write(file, b"old\r\n").unwrap();
    }
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "替换两份使用 CRLF 的文件").await;
    let history = h.load(&id).await;
    let result = |id| {
        history
            .entries
            .iter()
            .flat_map(|entry| entry.message.tool_results())
            .find(|result| result.tool_call_id == id)
            .unwrap()
    };
    let rejected = result("overflow");
    let actual = std::fs::read(&overflow).unwrap();
    assert!(
        rejected.is_error && rejected.content.contains("E_TOO_LARGE"),
        "预期 E_TOO_LARGE（上限 8 字节），实际写入目标文件为 {} 字节，工具结果：{}",
        actual.len(),
        rejected.content
    );
    assert_eq!(actual, b"old\r\n");
    let accepted = result("at_limit");
    assert!(!accepted.is_error, "{}", accepted.content);
    assert_eq!(std::fs::read(&at_limit).unwrap(), "雪\r\nx\r\n".as_bytes());
    h.close().await;
}

#[tokio::test]
async fn prompt_keeps_arguments_when_tool_name_precedes_call_id() {
    moc_core::i18n::init("zh");
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    // 网关把工具名放进先到的 chunk、`id` 放到后续 chunk：参数增量必须归到真实
    // 调用 ID 上；若 `ToolCallStart` 带着空 ID 提前发射，前端会把参数落到空 ID
    // 上，工具块只剩动作没有命令。
    let mut named = json!({
        "id": "chatcmpl-name-first",
        "model": "model",
        "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{
            "index": 0,
            "type": "function",
            "function": {"name": "bash"},
        }]}, "finish_reason": null}],
    });
    named["choices"][0]["delta"]["tool_calls"][0]
        .as_object_mut()
        .expect("tool call 是对象")
        .remove("id");
    let with_id = json!({
        "choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0,
            "id": "call_name_first",
            "type": "function",
            "function": {"arguments": "{\"description\":\"Print the name-first marker\",\"command\":\"printf name-first\"}"},
        }]}, "finish_reason": null}],
    });
    let finalized = json!({
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
    });
    let follow_up = concat!(
        "data: {\"id\":\"chatcmpl-name-first-done\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"done\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let response =
        format!("data: {named}\n\ndata: {with_id}\n\ndata: {finalized}\n\ndata: [DONE]\n\n");
    let responses = [response, follow_up.to_owned()];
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

    let root = tempfile::tempdir().expect("temporary project root");
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&cwd).expect("create workspace");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "language='zh'\n[models.roles]\ndefault='test/model:off'\nexplore='test/model:off'\nplan='test/model:off'\ntitle='local'\n\
             [providers.test]\napi='openai_chat'\nbase_url='{}/v1'\napi_key=''\n\
             [providers.test.models.model]\ncontext_window=100000\nmax_output_tokens=4096\n\
             [session]\ndir={:?}\n\
             [context_files]\nenabled=false\n\
             [compaction]\nenabled=false\n",
            upstream.uri(),
            sessions.to_string_lossy(),
        ),
    )
    .expect("write config");

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: Client::new(),
        ptc_worker: None,
    })
    .expect("construct core");
    let (core_side, frontend_side) = transport::duplex(64 * 1024);
    let server = core.server(ServerOptions::default());
    let connection = server.spawn(core_side);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = Arc::clone(&updates);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "moc-core-name-first-test".into(),
        version: "0.1.0".into(),
        frontend: "test".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        update_sink.lock().push(params.update);
        std::future::ready(())
    })
    .connect(frontend_side)
    .await
    .expect("connect embedded protocol client");

    let session = client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("create session");
    support::attach_control(&client, &session.id).await;
    let result = client
        .call::<SessionPrompt>(PromptParams {
            session_id: session.id.clone(),
            input: vec![InputPart::Text {
                text: "运行 name-first".into(),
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
        .expect("run prompt");
    assert_eq!(result.message.text(), "done");

    let updates = updates.lock().clone();
    // 前端只从 `tool_started` 拿参数：名字与 ID 分片到达的网关下，
    // 这里必须是真实参数，而不是空 ID 上攒下来的半截增量。
    let (name, arguments) = updates
        .iter()
        .find_map(|update| match update {
            SessionUpdate::ToolStarted {
                name, arguments, ..
            } => Some((name.clone(), arguments.clone())),
            _ => None,
        })
        .expect("收到 tool_started");
    assert_eq!(name, "bash");
    let arguments: serde_json::Value =
        serde_json::from_str(&arguments).expect("启动更新里的参数是合法 JSON");
    assert_eq!(arguments["command"], "printf name-first");

    let loaded = client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: session.id,
            max_entries: None,
            read_only: false,
        })
        .await
        .expect("load session");
    let persisted = loaded
        .entries
        .iter()
        .find_map(|entry| {
            entry
                .message
                .tool_calls()
                .find(|call| call.id == "call_name_first")
                .cloned()
        })
        .expect("持久化的工具调用");
    assert_eq!(persisted.name, "bash");
    assert_eq!(
        persisted.arguments,
        "{\"description\":\"Print the name-first marker\",\"command\":\"printf name-first\"}"
    );

    core.shutdown().await;
    drop(client);
    drop(connection);
    drop(server);
}

#[tokio::test]
async fn plan_tools_reject_invalid_payloads_and_keep_round_open() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    Mock::given(method("POST"))
        .respond_with(move |_request: &wiremock::Request| {
            let tool = match seen.fetch_add(1, Ordering::SeqCst) {
                0 => ("missing", "exit_plan", json!({})),
                1 => (
                    "invalid_write",
                    "plan",
                    json!({"title":"方案", "markdown":"# 方案", "extra":true}),
                ),
                2 => ("save", "plan", json!({"title":"方案", "markdown":"# 方案\n## 验收\n- [ ] 核对结果 ⇒ 满足需求\n"})),
                3 => ("invalid_exit", "exit_plan", json!({"extra":true})),
                4 => ("exit", "exit_plan", json!({"recommended_execution_strategy":"normal",})),
                _ => panic!("成功退出计划后不得继续调用上游"),
            };
            ResponseTemplate::new(200)
                .set_body_raw(support::tool_stream(vec![tool]), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(&upstream.uri(), "openai_chat", "").await;
    let id = h.session_plan(SessionEngine::Standard).await;
    h.prompt(&id, "保存和审阅计划").await;
    let loaded = h.load(&id).await;
    assert!(loaded.session.plan_active);
    assert_eq!(loaded.plans.len(), 1);
    assert_eq!(loaded.plans[0].status, PlanStatus::Submitted);
    let errors: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|entry| &entry.message.content)
        .filter_map(|part| match part {
            moc_llm::ContentPart::ToolResult(result) if result.is_error => {
                Some((&*result.tool_call_id, &*result.content))
            }
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 3);
    assert_eq!(errors[0].0, "missing");
    assert!(errors[0].1.contains("E_PLAN_NOT_FOUND"));
    assert_eq!(errors[1].0, "invalid_write");
    assert!(errors[1].1.contains("E_BAD_PAYLOAD"));
    assert_eq!(errors[2].0, "invalid_exit");
    assert!(errors[2].1.contains("E_BAD_PAYLOAD"));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    h.close().await;
}

#[tokio::test]
async fn todo_reminders_back_off_across_prompts_until_the_list_changes() {
    use serde_json::json;

    let todo = |id, args| support::tool_stream(vec![(id, "todo", args)]);
    let search = |n| {
        support::tool_stream(vec![(
            &format!("find_{n}"),
            "find",
            json!({"glob": [format!("file-{n}")]}),
        )])
    };
    let mut replies = vec![
        todo("init", json!({"op":"init", "items":["甲", "乙"]})),
        search(1),
        search(2),
        text_stream("暂停"),
        // 第一次提醒后已累计一次调用；新提示、查看和重复启动都不应打断退避。
        todo("view", json!({"op":"view"})),
        todo("same", json!({"op":"start", "task":"甲"})),
    ];
    replies.extend((3..=12).map(search));
    replies.extend([
        todo("done_a", json!({"op":"done", "task":"甲"})),
        search(13),
        todo("done_b", json!({"op":"done", "task":"乙"})),
        search(14),
        text_stream("完成"),
    ]);
    let replies = Mutex::new(replies.into_iter());
    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(200)
                .set_body_raw(replies.lock().next().unwrap(), "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[tools.todo]\nreminders_after=1\nreminders_max_interval=3",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "开始").await.message.text(), "暂停");
    assert_eq!(h.prompt(&id, "继续").await.message.text(), "完成");

    let mut searches = 0;
    let mut reminders = Vec::new();
    for update in h.updates.lock().iter() {
        match update {
            SessionUpdate::ToolFinished { name, .. } if name == "find" => searches += 1,
            SessionUpdate::TodoReminder { open_items, .. } => {
                reminders.push((searches, *open_items));
            }
            _ => {}
        }
    }
    assert_eq!(searches, 14);
    assert_eq!(
        reminders,
        [(1, 2), (3, 2), (6, 2), (9, 2), (12, 2), (13, 1)]
    );
    h.close().await;
}

/// 多轮提示每轮都从当前会话状态重建请求投影，不得重复或丢失已提交的消息。
#[tokio::test]
async fn tool_rounds_rebuild_the_request_projection_from_current_state() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let response = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                support::tool_stream(vec![(
                    "todo_1",
                    "todo",
                    serde_json::json!({"op":"add","text":"第一轮任务"}),
                )])
            } else {
                text_stream("收尾完成")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "执行两轮").await.message.text(), "收尾完成");
    let requests = upstream.received_requests().await.expect("请求记录");
    assert_eq!(requests.len(), 2);
    let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    let rendered = second.to_string();
    assert_eq!(
        rendered.matches("执行两轮").count(),
        1,
        "用户消息必须恰好出现一次：{rendered}"
    );
    assert_eq!(
        rendered.matches("todo_1").count(),
        2,
        "工具调用与结果各出现一次"
    );
    assert_eq!(second["messages"][0]["role"], "system");
    h.close().await;
}

/// 同一批次里先完成的工具必须立即推送 `ToolFinished`，不能被后续工具（如慢 bash）阻塞。
#[tokio::test]
async fn batch_emits_tool_finished_before_subsequent_tools_start() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let upstream = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let response = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                support::tool_stream(vec![
                    (
                        "call_write",
                        "write",
                        json!({"path": "out.txt", "content": "hello\n"}),
                    ),
                    (
                        "call_bash",
                        "bash",
                        json!({"description": "Echo marker", "command": "printf ok"}),
                    ),
                ])
            } else {
                text_stream("done")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(
        h.prompt(&id, "write then bash").await.message.text(),
        "done"
    );

    let updates = h.updates.lock().clone();
    let pos = |pred: &dyn Fn(&SessionUpdate) -> bool| {
        updates
            .iter()
            .position(pred)
            .expect("expected update event")
    };
    let write_started = pos(
        &|u| matches!(u, SessionUpdate::ToolStarted { tool_call_id, .. } if tool_call_id == "call_write"),
    );
    let write_finished = pos(
        &|u| matches!(u, SessionUpdate::ToolFinished { tool_call_id, .. } if tool_call_id == "call_write"),
    );
    let bash_started = pos(
        &|u| matches!(u, SessionUpdate::ToolStarted { tool_call_id, .. } if tool_call_id == "call_bash"),
    );
    let bash_finished = pos(
        &|u| matches!(u, SessionUpdate::ToolFinished { tool_call_id, .. } if tool_call_id == "call_bash"),
    );
    assert!(write_started < write_finished);
    assert!(
        write_finished < bash_started,
        "write 的 ToolFinished 必须在 bash 开始前发出，实际事件序列：{updates:?}"
    );
    assert!(bash_started < bash_finished);
    h.close().await;
}

/// prefer_builtin 开启时纯只读 bash 直接透明转发到 read/grep/find 执行（带锚点与尾部提醒），
/// 写/改 bash 继续以 E_PREFER_BUILTIN 拒绝；关闭开关后完全跳过此类检查。
#[cfg(unix)]
#[tokio::test]
async fn prefer_builtin_forwards_reads_rejects_writes_and_can_be_disabled() {
    use moc_protocol::methods::ToolStatus;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. 默认开启：只读转发执行（带编辑锚点），写改拒绝且不改文件。
    let upstream = MockServer::builder().start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let response = if c.fetch_add(1, Ordering::SeqCst) == 0 {
                support::tool_stream(vec![
                    (
                        "call_cat",
                        "bash",
                        json!({"description": "Read sample file", "command": "cat sample.txt"}),
                    ),
                    (
                        "call_rg",
                        "bash",
                        json!({"description": "Search sample file", "command": "rg needle sample.txt"}),
                    ),
                    (
                        "call_sed",
                        "bash",
                        json!({"description": "Edit sample file", "command": "sed -i 's/needle/other/' sample.txt"}),
                    ),
                ])
            } else {
                text_stream("done")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream)
        .await;

    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[compaction]\nenabled=false",
    )
    .await;
    let work = h.root.path().join("work");
    std::fs::write(work.join("sample.txt"), "hello needle\n").unwrap();
    let id = h.session(SessionEngine::Standard).await;
    assert_eq!(h.prompt(&id, "run bash").await.message.text(), "done");

    let updates = h.updates.lock().clone();
    let find_finished = |call_id: &str| {
        updates
            .iter()
            .find_map(|update| match update {
                SessionUpdate::ToolFinished {
                    tool_call_id,
                    status,
                    result,
                    ..
                } if tool_call_id == call_id => Some((*status, result.clone())),
                _ => None,
            })
            .expect("expected ToolFinished")
    };
    let (cat_status, cat_res) = find_finished("call_cat");
    assert_eq!(cat_status, ToolStatus::Completed);
    assert!(!cat_res.is_error);
    assert!(cat_res.content.contains("hello needle"));
    assert!(
        cat_res.content.contains("[sample.txt#"),
        "转发 read 应带编辑锚点：{}",
        cat_res.content
    );
    assert!(
        cat_res
            .content
            .ends_with("[Forwarded to read; call read directly next time]")
    );

    let (rg_status, rg_res) = find_finished("call_rg");
    assert_eq!(rg_status, ToolStatus::Completed);
    assert!(!rg_res.is_error);
    assert!(rg_res.content.contains("hello needle"));
    assert!(
        rg_res
            .content
            .ends_with("[Forwarded to grep; call grep directly next time]")
    );

    let (sed_status, sed_res) = find_finished("call_sed");
    assert_eq!(sed_status, ToolStatus::Error);
    assert!(sed_res.is_error);
    assert!(
        sed_res
            .content
            .starts_with("[E_PREFER_BUILTIN] Command was NOT executed")
    );
    assert_eq!(
        std::fs::read_to_string(work.join("sample.txt")).unwrap(),
        "hello needle\n",
        "被拒绝的写操作不得改写文件"
    );
    h.close().await;

    // 2. 关闭开关：完全跳过检查，cat 与重定向写均直接由 bash 执行。
    let upstream_off = MockServer::builder().start().await;
    let counter_off = Arc::new(AtomicUsize::new(0));
    let c_off = Arc::clone(&counter_off);
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_request: &wiremock::Request| {
            let response = if c_off.fetch_add(1, Ordering::SeqCst) == 0 {
                support::tool_stream(vec![
                    (
                        "call_cat_off",
                        "bash",
                        json!({"description": "Read sample directly", "command": "cat sample.txt"}),
                    ),
                    (
                        "call_write_off",
                        "bash",
                        json!({"description": "Overwrite sample directly", "command": "printf updated > sample.txt"}),
                    ),
                ])
            } else {
                text_stream("done-off")
            };
            ResponseTemplate::new(200).set_body_raw(response, "text/event-stream")
        })
        .mount(&upstream_off)
        .await;

    let h_off = Harness::new(
        &upstream_off.uri(),
        "openai_chat",
        "[compaction]\nenabled=false\n[tools.bash]\nprefer_builtin=false",
    )
    .await;
    let work_off = h_off.root.path().join("work");
    std::fs::write(work_off.join("sample.txt"), "raw-shell\n").unwrap();
    let id_off = h_off.session(SessionEngine::Standard).await;
    assert_eq!(
        h_off.prompt(&id_off, "run bash off").await.message.text(),
        "done-off"
    );
    let updates_off = h_off.updates.lock().clone();
    let (cat_off_status, cat_off_res) = updates_off
        .iter()
        .find_map(|update| match update {
            SessionUpdate::ToolFinished {
                tool_call_id,
                status,
                result,
                ..
            } if tool_call_id == "call_cat_off" => Some((*status, result.clone())),
            _ => None,
        })
        .expect("expected call_cat_off");
    assert_eq!(cat_off_status, ToolStatus::Completed);
    assert!(cat_off_res.content.contains("raw-shell"));
    assert!(
        !cat_off_res.content.contains("[Forwarded to"),
        "关闭 prefer_builtin 后不应转发：{}",
        cat_off_res.content
    );
    assert_eq!(
        std::fs::read_to_string(work_off.join("sample.txt")).unwrap(),
        "updated",
        "关闭 prefer_builtin 后写重定向应直接由 bash 执行"
    );
    h_off.close().await;
}
