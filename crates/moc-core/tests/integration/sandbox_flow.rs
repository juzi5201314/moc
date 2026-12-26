use crate::support::Harness;
use moc_core::sandbox::{SandboxRunner, SandboxSupport};
use moc_protocol::SessionPermission;
use moc_protocol::methods::{SessionEngine, SessionSetPermission, SessionSetPermissionParams};

fn all_modes() -> SandboxSupport {
    SandboxSupport {
        runner: Some(SandboxRunner::Bubblewrap),
        modes: vec![
            SessionPermission::Full,
            SessionPermission::Workspace,
            SessionPermission::WorkspaceOnly,
        ],
        home_overlay: false,
    }
}

async fn harness_with(support: SandboxSupport) -> Harness {
    Harness::with_sandbox_support(
        "http://127.0.0.1:1",
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "",
        support,
    )
    .await
}

#[tokio::test]
async fn scans_distinguish_missing_roots_from_denied_paths_and_empty_results() {
    use crate::support;
    use serde_json::json;
    use wiremock::MockServer;

    let upstream = MockServer::builder().start().await;
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[sandbox]\ndefault_mode='workspace_only'\non_denied='deny'",
        all_modes(),
    )
    .await;
    let missing = h.root.path().join("work/missing");
    let calls = support::tool_stream(vec![
        ("read", "read", json!({"path":"missing"})),
        ("grep", "grep", json!({"path":"missing", "pattern":"x"})),
        ("find", "find", json!({"path":"missing", "glob":["*"]})),
        ("grep_abs", "grep", json!({"path":missing, "pattern":"x"})),
        ("find_abs", "find", json!({"path":missing, "glob":["*"]})),
        (
            "denied_present",
            "grep",
            json!({"path":"../home", "pattern":"x"}),
        ),
        (
            "denied_missing",
            "find",
            json!({"path":"../missing", "glob":["*"]}),
        ),
        ("grep_empty", "grep", json!({"path":".", "pattern":"x"})),
        (
            "find_empty",
            "find",
            json!({"path":".", "glob":["*.absent"]}),
        ),
    ]);
    support::mount_tool_rounds(&upstream, [calls]).await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "核对搜索根").await;
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .collect();
    assert_eq!(results.len(), 9);
    for result in results {
        let text = &result.content;
        match result.tool_call_id.as_str() {
            "denied_present" | "denied_missing" => {
                assert!(text.starts_with("[E_SANDBOX_DENIED]"), "{text}")
            }
            "grep_empty" => assert_eq!(text, "No matches found"),
            "find_empty" => assert_eq!(text, "No files found matching pattern"),
            _ => assert!(
                text.starts_with("[E_NOT_FOUND]") && text.contains("missing"),
                "{text}"
            ),
        }
    }
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn yolo_skips_bash_guard_and_full_restores_it() {
    use crate::support::{mount_tool_rounds, text_stream, tool_stream};
    use serde_json::json;

    let upstream = wiremock::MockServer::builder().start().await;
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[sandbox]\non_denied='deny'\n[tools.bash]\nshell='sh'\ndeny_patterns=['guard_probe']",
        SandboxSupport::full_only(),
    )
    .await;
    // 仅执行 echo。语法陷阱样本不带必填的 description，跳过护栏后也会在启动进程前被拒。
    let calls = |pattern, trap| {
        tool_stream(vec![
            (
                pattern,
                "bash",
                json!({"description":"输出标记", "command":"echo guard_probe"}),
            ),
            (
                trap,
                "bash",
                json!({"command":r#"true || rm -rf "$target/""#}),
            ),
        ])
    };
    mount_tool_rounds(
        &upstream,
        [
            calls("pattern_on", "trap_on"),
            text_stream("完成"),
            calls("pattern_off", "trap_off"),
        ],
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    for permission in [SessionPermission::Yolo, SessionPermission::Full] {
        h.client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id: id.clone(),
                permission,
                clear_grants: false,
            })
            .await
            .unwrap();
        h.prompt(&id, permission.as_str()).await;
        assert_eq!(h.load(&id).await.session.permission, permission);
    }
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .collect();
    assert_eq!(results.len(), 4);
    assert!(results[0].content.contains("guard_probe") && !results[0].is_error);
    assert!(results[1].content.starts_with("[E_BAD_PAYLOAD]"));
    assert!(results[2].content.starts_with("[E_SANDBOX_DENIED]"));
    assert!(results[3].content.starts_with("[E_BASH_GUARD]"));
    h.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn bash_guard_uses_the_requested_execution_mode_before_escalation() {
    use crate::support::{mount_tool_rounds, text_stream, tool_stream};
    use serde_json::json;

    let upstream = wiremock::MockServer::builder().start().await;
    let h = Harness::with_sandbox_support(
        &upstream.uri(),
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[sandbox]\non_denied='deny'\n[tools.bash]\nshell='sh'\ndeny_patterns=['guard_probe']",
        all_modes(),
    )
    .await;
    // 缺少 description 的调用会在启动进程前失败；只比较护栏、升级审批和参数校验的顺序。
    let cmd = r#"true || rm -rf "$target/""#;
    mount_tool_rounds(&upstream, [
        tool_stream(vec![
            ("narrow", "bash", json!({"command":cmd})),
            ("read_wider", "bash", json!({"command":cmd, "sandbox_permissions":"workspace", "justification":"检查升级"})),
            ("escape", "bash", json!({"command":cmd, "sandbox_permissions":"full", "justification":"检查升级"})),
        ]),
        text_stream("完成"),
        tool_stream(vec![
            ("normal", "bash", json!({"command":cmd})),
            ("custom", "bash", json!({"command":"echo guard_probe"})),
        ]),
    ]).await;
    let id = h.session(SessionEngine::Standard).await;
    for permission in [
        SessionPermission::WorkspaceOnly,
        SessionPermission::Workspace,
    ] {
        h.client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id: id.clone(),
                permission,
                clear_grants: false,
            })
            .await
            .unwrap();
        h.prompt(&id, permission.as_str()).await;
    }
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .collect();
    assert_eq!(results.len(), 5);
    for result in results {
        let prefix = match result.tool_call_id.as_str() {
            "narrow" | "normal" => "[E_BAD_PAYLOAD]",
            "read_wider" => "[E_SANDBOX_DENIED] sandbox.on_denied=deny: cannot escalate",
            "escape" => "[E_BASH_GUARD]",
            "custom" => "[E_SANDBOX_DENIED] sandbox.on_denied=deny: command matched",
            id => panic!("未知的探针：{id}"),
        };
        assert!(
            result.content.starts_with(prefix),
            "{}: {}",
            result.tool_call_id,
            result.content
        );
    }
    h.close().await;
}

#[tokio::test]
async fn set_permission_accepts_only_supported_modes_and_clear_grants() {
    let harness = harness_with(all_modes()).await;
    let id = harness.session(SessionEngine::Standard).await;

    let info = harness
        .client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id.clone(),
            permission: SessionPermission::WorkspaceOnly,
            clear_grants: false,
        })
        .await
        .expect("workspace-only supported");
    assert_eq!(info.permission, SessionPermission::WorkspaceOnly);

    let info = harness
        .client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id.clone(),
            permission: SessionPermission::Workspace,
            clear_grants: true,
        })
        .await
        .expect("clear grants while switching");
    assert_eq!(info.permission, SessionPermission::Workspace);

    harness.close().await;
}

#[tokio::test]
async fn set_permission_rejects_modes_without_a_runner() {
    let harness = harness_with(SandboxSupport::full_only()).await;
    let id = harness.session(SessionEngine::Standard).await;
    let error = harness
        .client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id,
            permission: SessionPermission::Workspace,
            clear_grants: false,
        })
        .await
        .expect_err("full-only support must reject workspace");
    assert!(error.to_string().contains("可用模式"));
    harness.close().await;
}
