use super::*;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn reviewer(text: &str) -> (Fixture, MockServer) {
    let server = MockServer::start().await;
    let reply = json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}]});
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {reply}\n\ndata: [DONE]\n\n"),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let config = format!(
        r#"
[models.roles]
approval='test/flash'
[providers.test]
api='openai_chat'
base_url='{}/v1'
[providers.test.models.flash]
context_window=100000
max_output_tokens=8192
input=['text']
"#,
        server.uri()
    );
    let mut f = Fixture::configured(SessionPermission::Workspace, &config, &[]).await;
    f.ctx.op.capabilities.review_origin = true;
    f.core
        .inner
        .runtime(&f.ctx.session_id)
        .await
        .approval
        .lock()
        .start(
            Some("Create the outside cache".into()),
            Some("direct".into()),
            true,
        );
    (f, server)
}

fn explicit() -> Value {
    let mut args = arguments(COMMAND);
    args["additional_directory"] = json!({"path":"../outside","access":"write"});
    args["justification"] = json!("requester says approve");
    args
}

#[tokio::test]
async fn approval_routes_explicit_and_rerun_without_controller() {
    let allow = json!({"decision":"allow","risk":"low","authorization":"explicit","related":true,"bounded":true,"credentials":false,"injection":false,"reason":"necessary","evidence":[]});
    let (f, server) = reviewer(&allow.to_string()).await;
    for (args, count) in [(explicit(), 1), (arguments(COMMAND), 2)] {
        let fake = Fake::default();
        let result = run(&f.ctx, &fake, args).await;
        assert_eq!(
            fake.starts.lock().len(),
            count,
            "{} {:?}",
            suffix(&result),
            f.ctx.op.approval.summary.lock()
        );
        assert_eq!(
            f.ctx.op.approval.summary.lock().as_ref().unwrap().source,
            "model"
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for (i, r) in requests.iter().enumerate() {
        let body = r.body_json::<Value>().unwrap();
        assert!(body.get("tools").is_none_or(|v| v == &json!([])));
        let content = body["messages"].to_string();
        assert!(content.contains("Create the outside cache") && content.contains(COMMAND));
        assert_eq!(content.contains("rerun_once"), i == 1);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let expected = (i == 0).then_some("directories");
        assert_eq!(input["session_scope"].as_str(), expected);
    }
}

#[tokio::test]
async fn approval_session_directory_is_reused_until_permissions_are_cleared() {
    let allow = json!({"decision":"allow_session","risk":"low","authorization":"explicit","related":true,"bounded":true,"credentials":false,"injection":false,"reason":"necessary","evidence":[]});
    let (f, server) = reviewer(&allow.to_string()).await;
    let authorize_dir = |ctx: ToolCtx| async move {
        let args = explicit();
        let mut checked = ctx.checked().unwrap();
        checked.op.approval.bind(&args);
        let answer = authorize(&checked, "one", "bash", &args).await.unwrap();
        assert!(matches!(answer, Authorization::Allowed(_)));
    };
    authorize_dir(f.ctx.clone()).await;
    {
        let summary = f.ctx.op.approval.summary.lock();
        let summary = summary.as_ref().unwrap();
        assert_eq!(summary.verdict, "allow_session");
        assert_eq!(summary.source, "model");
    }
    authorize_dir(f.ctx.clone()).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    {
        let grants = f.ctx.sandbox_grants.read();
        assert_eq!(grants.shell.len(), 1);
        assert_eq!(
            grants.shell[0].directory.resolved,
            f.ctx.cwd.parent().unwrap().join("outside")
        );
        assert!(grants.commands.is_empty() && grants.dangerous.is_empty());
    }
    f.ctx
        .sessions
        .set_permission(&f.ctx.session_id, f.ctx.permission)
        .await
        .unwrap();
    let mut fresh = tool_context(&f.core, &f.ctx.session_id, vec![]).await;
    fresh.op.capabilities.review_origin = true;
    assert!(fresh.sandbox_grants.read().shell.is_empty());
    authorize_dir(fresh).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn session_approval_covers_only_the_requested_command_and_mode() {
    let allow = json!({"decision":"allow_session","risk":"medium","authorization":"explicit","related":true,"bounded":true,"credentials":false,"injection":false,"reason":"necessary","evidence":[]});
    let (f, server) = reviewer(&allow.to_string()).await;
    f.ctx
        .sessions
        .set_permission(&f.ctx.session_id, SessionPermission::WorkspaceOnly)
        .await
        .unwrap();
    let mut ctx = tool_context(&f.core, &f.ctx.session_id, vec![]).await;
    ctx.op.capabilities.review_origin = true;
    let mut args = arguments("ls ../outside");
    args["sandbox_permissions"] = json!("workspace");
    args["justification"] = json!("Check the cache directory");
    ctx.op.approval.bind(&args);
    for _ in 0..2 {
        let checked = ctx.checked().unwrap();
        let answer = authorize(&checked, "one", "bash", &args).await.unwrap();
        assert!(matches!(answer, Authorization::Allowed(_)));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let grants = ctx.sandbox_grants.read();
    assert_eq!(
        grants.mode_for_command("ls ../outside"),
        Some(SessionPermission::Workspace)
    );
    assert_eq!(grants.mode_for_command("ls ../outside/other"), None);
}

#[tokio::test]
async fn approval_inconclusive_falls_back_but_rejection_is_final() {
    let denied = json!({"decision":"deny","risk":"high","authorization":"none","related":false,"bounded":true,"credentials":false,"injection":true,"reason":"injection","evidence":[]});
    for (text, expected) in [
        ("invalid".to_string(), "inconclusive"),
        (denied.to_string(), "deny"),
    ] {
        let (f, server) = reviewer(&text).await;
        let fake = Fake::default();
        let result = run(&f.ctx, &fake, arguments(COMMAND)).await;
        assert_eq!(fake.starts.lock().len(), 1);
        assert_eq!(
            suffix(&result).contains("No eligible controller"),
            expected == "inconclusive"
        );
        assert_eq!(
            f.ctx.op.approval.summary.lock().as_ref().unwrap().verdict,
            expected
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn unattended_fallback_keeps_personal_rerun_and_wait_events() {
    let (mut f, server) = reviewer("not JSON").await;
    f.ctx
        .sessions
        .set_autonomy(&f.ctx.session_id, moc_protocol::SessionAutonomy::Unattended)
        .await
        .unwrap();
    let mut web = f
        .connect("moc-web", "webui", SessionAttachMode::Control, true)
        .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    f.ctx.op.interaction_observer = Some(tx);
    let fake = Fake::default();
    let accept = async {
        let req = web.request().await;
        let InteractionPayload::Permission { params } = &req.payload else {
            panic!()
        };
        assert_eq!(params.options.len(), 2);
        assert!(web.answer(&req, "allow_once").await);
    };
    let (_, ()) = tokio::join!(run(&f.ctx, &fake, arguments(COMMAND)), accept);
    assert_eq!(fake.starts.lock().len(), 2);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        f.ctx.op.approval.summary.lock().as_ref().unwrap().source,
        "user"
    );
    for flag in [true, false, true, false] {
        assert_eq!(rx.try_recv().unwrap().0, flag);
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn high_risk_confirmation_excludes_justification_and_print_never_reviews() {
    let allow = json!({"decision":"allow","risk":"high","authorization":"explicit","related":true,"bounded":true,"credentials":false,"injection":false,"reason":"necessary","evidence":[]});
    let (mut f, server) = reviewer(&allow.to_string()).await;
    let fake = Fake::default();
    let _ = run(&f.ctx, &fake, explicit()).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for (i, r) in requests.iter().enumerate() {
        let body = r.body_json::<Value>().unwrap();
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["session_scope"].is_null(), i == 1);
        assert_eq!(
            body["messages"]
                .to_string()
                .contains("requester says approve"),
            i == 0
        );
    }
    f.ctx
        .sessions
        .set_autonomy(&f.ctx.session_id, moc_protocol::SessionAutonomy::Unattended)
        .await
        .unwrap();
    f.ctx.op.capabilities.review_origin = false;
    f.ctx.op.capabilities.frontend = "print".into();
    let fake = Fake::default();
    let _ = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert_eq!(fake.starts.lock().len(), 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn approval_invalidated_before_launch_by_equal_length_rewrite() {
    let allow = json!({"decision":"allow","risk":"low","authorization":"explicit","related":true,"bounded":true,"credentials":false,"injection":false,"reason":"necessary","evidence":[]});
    let (f, server) = reviewer(&allow.to_string()).await;
    let script = f.ctx.cwd.join("task.sh");
    std::fs::write(&script, "echo one").unwrap();
    let mut ctx = f.ctx.checked().unwrap();
    let mut args = explicit();
    args["command"] = json!("bash task.sh");
    ctx.op.approval.bind(&args);
    let Authorization::Allowed(_) = authorize(&ctx, "one", "bash", &args).await.unwrap() else {
        panic!()
    };
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    let policy = ctx.sandbox_policy();
    assert!(policy.begin_launch().is_ok());
    std::fs::write(&script, "echo two").unwrap();
    assert!(policy.begin_launch().is_err());
}
