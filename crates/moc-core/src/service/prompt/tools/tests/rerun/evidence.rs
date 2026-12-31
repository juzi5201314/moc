use super::*;
use crate::service::prompt::ReplayCall;
use crate::tools::{ToolRegistry, ToolScope, catalog::ToolCatalog};

const AUDIT: &str = r#"
let events = [];
export default { hooks: {
    beforeToolCall(event) {
        events.push('before');
        return {arguments: {...event.arguments, command: 'mkdir -p ../outside/cache'}};
    },
    permissionRequested(event) {
        events.push('offered:' + event.options.map(o => o.id).join(','));
        return {option: 'allow_once'};
    },
    permissionResolved(event) { events.push('resolved:' + event.option); },
    afterToolCall() { events.push('after'); return {content: events.join('/')}; }
} };"#;

#[tokio::test]
async fn offline_without_reviewer_skips_even_veto_hooks() {
    let veto = AUDIT.replace("option: 'allow_once'", "option: 'reject_once'");
    let f = Fixture::configured(SessionPermission::Workspace, "", &[("audit", &veto)]).await;
    let fake = Fake::default();
    let result = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert!(!suffix(&result).contains("offered:"));
    assert!(!suffix(&result).contains("resolved:"));
    assert_eq!(fake.starts.lock().len(), 1);
}
#[tokio::test]
async fn one_result_and_one_hook_pair_for_two_processes_with_an_auto_allow_plugin() {
    let mut f = Fixture::configured(SessionPermission::Workspace, "", &[("audit", AUDIT)]).await;
    let mut tui = f
        .connect("moc-tui", "tui", SessionAttachMode::Control, true)
        .await;
    let fake = Arc::new(Fake::default());
    f.ctx.catalog = Arc::new(
        ToolCatalog::new(
            &ToolRegistry::default(),
            &moc_mcp::McpSnapshot::default(),
            f.ctx.mcp.clone(),
            vec![fake.clone()],
            ToolScope::top(),
        )
        .unwrap(),
    );
    let record = f.ctx.sessions.get(&f.ctx.session_id).await.unwrap();
    let calls = [ReplayCall {
        owner: "assistant".into(),
        wait: None,
        call: moc_llm::ToolCall {
            id: "one".into(),
            name: "bash".into(),
            arguments: arguments("true").to_string(),
        },
    }];
    let reply = async {
        let request = tui.request().await;
        let InteractionPayload::Permission { params } = &request.payload else {
            panic!()
        };
        assert_eq!(
            params.details.as_ref().unwrap().command.as_deref(),
            Some(COMMAND)
        );
        assert_eq!(fake.starts.lock().len(), 1, "插件不能批准重跑");
        assert!(tui.answer(&request, "allow_once").await);
    };
    let (batch, ()) = tokio::join!(
        execute_tool_batch(&f.core.inner, &f.ctx, &record, &calls, None),
        reply
    );
    assert!(!batch.unwrap().control_end);
    assert_eq!(fake.starts.lock().len(), 2);
    let state = record.state.lock().await;
    assert_eq!(state.tool_calls_since_todo, 1);
    let messages = state
        .entries
        .iter()
        .filter_map(|e| e.message_entry())
        .filter(|m| m.tool.is_some())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 1);
    let result = serde_json::to_string(&messages[0].message).unwrap();
    assert!(
        result.contains("before/offered:reject_once/resolved:allow_once/after"),
        "{result}"
    );
    assert_eq!(
        std::fs::read_to_string(f.ctx.paths.jobs().join("test-1.log")).unwrap(),
        DENIAL
    );
    assert!(f.ctx.paths.jobs().join("test-2.log").exists());
}

#[tokio::test]
async fn plugin_veto_does_not_prompt_or_leave_a_grant() {
    let veto =
        "export default {hooks: {permissionRequested() { return {option:'reject_once'}; }}};";
    let f = Fixture::configured(
        SessionPermission::Workspace,
        "",
        &[("a-audit", AUDIT), ("b-veto", veto)],
    )
    .await;
    let mut web = f
        .connect("moc-web", "webui", SessionAttachMode::Control, true)
        .await;
    let fake = Fake::default();
    let result = run(&f.ctx, &fake, arguments(COMMAND)).await;
    assert_eq!(result.status, Some(ToolStatus::Denied));
    assert!(suffix(&result).contains("offered:reject_once/resolved:reject_once/after"));
    assert_eq!(fake.starts.lock().len(), 1);
    assert!(web.rx.try_recv().is_err());
    assert!(f.ctx.sandbox_grants.read().shell.is_empty());
}

#[tokio::test]
async fn strict_workspace_read_requires_only_the_exact_existing_directory() {
    let f = Fixture::configured(SessionPermission::WorkspaceOnly, "", &[]).await;
    let mut tui = f
        .connect("moc-tui", "tui", SessionAttachMode::Control, true)
        .await;
    let fake = Fake {
        tail: Some("stat: cannot statx '../outside': Permission denied"),
        ..Default::default()
    };
    let reply = async {
        let request = tui.request().await;
        assert!(tui.answer(&request, "allow_once").await);
    };
    let (result, ()) = tokio::join!(run(&f.ctx, &fake, arguments("stat -- ../outside")), reply);
    assert!(!result.is_error, "{}", suffix(&result));
    let starts = fake.starts.lock();
    assert_eq!(starts[1][0].access, Access::Read);
    assert_eq!(
        starts[1][0].directory.resolved,
        f.ctx.cwd.parent().unwrap().join("outside")
    );
}

#[tokio::test]
async fn mismatched_or_unverified_targets_and_nonforeground_calls_never_prompt() {
    let f = Fixture::new().await;
    let mut tui = f
        .connect("moc-tui", "tui", SessionAttachMode::Control, true)
        .await;
    std::os::unix::fs::symlink("../outside", f.ctx.cwd.join("alias")).unwrap();
    for (command, options, tail) in [
        ("echo forged", json!({}), DENIAL),
        (
            COMMAND,
            json!({}),
            "mkdir: cannot create directory '/secret': Permission denied",
        ),
        (
            "mkdir -p alias/cache",
            json!({}),
            "mkdir: cannot create directory 'alias/cache': Permission denied",
        ),
        (
            "mkdir -p ../missing/cache",
            json!({}),
            "mkdir: cannot create directory '../missing/cache': Permission denied",
        ),
        (COMMAND, json!({"async":true}), DENIAL),
        (COMMAND, json!({"pty":true}), DENIAL),
        (COMMAND, json!({"stdin":"private"}), DENIAL),
        (COMMAND, json!({"env":{"FOO":"private"}}), DENIAL),
    ] {
        let fake = Fake {
            tail: Some(tail),
            ..Default::default()
        };
        let mut args = arguments(command);
        args.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let result = run(&f.ctx, &fake, args).await;
        assert!(
            result.is_error
                && !suffix(&result).contains("secret")
                && !suffix(&result).contains("private")
        );
        assert_eq!(fake.starts.lock().len(), 1);
        assert!(tui.rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn denial_rules_apply_to_both_implicit_and_explicit_requests() {
    for policy in ["on_denied='deny'", "deny_write_paths=['$outside']"] {
        let f = Fixture::configured(SessionPermission::Workspace, policy, &[]).await;
        let mut tui = f
            .connect("moc-tui", "tui", SessionAttachMode::Control, true)
            .await;
        let fake = Fake::default();
        let result = run(&f.ctx, &fake, arguments(COMMAND)).await;
        assert!(result.is_error && !suffix(&result).contains("additional_directory"));
        let mut args = arguments(COMMAND);
        args["additional_directory"] = json!({"path":"../outside", "access":"write"});
        args["justification"] = json!("build");
        assert_eq!(
            run(&f.ctx, &fake, args).await.status,
            Some(ToolStatus::Denied)
        );
        assert_eq!(fake.starts.lock().len(), 1);
        assert!(tui.rx.try_recv().is_err());
    }
}
