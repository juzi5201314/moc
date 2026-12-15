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
