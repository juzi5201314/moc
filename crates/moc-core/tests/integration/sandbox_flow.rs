use crate::support::Harness;
use moc_core::sandbox::{SandboxRunner, SandboxSupport};
use moc_protocol::SessionPermission;
use moc_protocol::methods::{SessionEngine, SessionSetPermission, SessionSetPermissionParams};

fn all_modes() -> SandboxSupport {
    SandboxSupport {
        workspace_runner: Some(SandboxRunner::Bubblewrap),
        offline_modes: vec![
            SessionPermission::Workspace,
            SessionPermission::WorkspaceOnly,
        ],
        modes: vec![
            SessionPermission::Full,
            SessionPermission::Workspace,
            SessionPermission::WorkspaceOnly,
        ],
        ..SandboxSupport::full_only()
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

async fn full_session(harness: &Harness) -> String {
    use moc_protocol::{SessionNew, SessionNewParams};
    let session = harness
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: Some(SessionPermission::Full),
            ..Default::default()
        })
        .await
        .unwrap();
    crate::support::attach_control(&harness.client, &session.id).await;
    session.id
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
        "[sandbox]\ndefault_mode='workspace_only'\non_denied='deny'\nshare_host_tmp=false",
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

#[cfg(target_os = "linux")]
#[tokio::test]
async fn switching_during_a_prompt_keeps_running_bash_and_sandboxes_the_next_call() {
    use crate::support::{mount_tool_rounds, tool_stream};
    use moc_protocol::{BashCommand, BashParams, SessionBash, SessionUpdate};
    use serde_json::json;
    use std::io::Write;

    if !moc_core::sandbox::detect().supports(SessionPermission::Workspace) {
        return;
    }
    let upstream = wiremock::MockServer::builder().start().await;
    let h = Harness::new(
        &upstream.uri(),
        "openai_chat",
        "[sandbox]\nshare_host_tmp=false\n[tools.bash]\nshell='sh'",
    )
    .await;
    let gate = h.root.path().join("work/gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let mut signal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    // 显式关闭共享后，旧进程在切换完成时仍应看到宿主 /tmp。
    let marker = tempfile::tempdir_in("/tmp").unwrap();
    let probe = format!(
        "if [ -d '{}' ]; then echo host; else echo isolated; fi",
        marker.path().display()
    );
    mount_tool_rounds(&upstream, [tool_stream(vec![
        ("old", "bash", json!({"command":format!("read line < gate; {probe}"), "description":"等待切换", "async":true})),
        ("wait", "job", json!({"op":"wait", "job_id":"job_1", "terminal_only":true})),
        ("new", "bash", json!({"command":probe, "description":"检查普通进程隔离"})),
        ("pty", "bash", json!({"command":probe, "description":"检查伪终端隔离", "pty":true})),
    ])]).await;
    let id = full_session(&h).await;
    let mut events = h.events.subscribe();
    let switch = async {
        loop {
            if let SessionUpdate::ToolStarted { tool_call_id, .. } = events.recv().await.unwrap()
                && tool_call_id == "wait"
            {
                h.client
                    .call::<SessionSetPermission>(SessionSetPermissionParams {
                        session_id: id.clone(),
                        permission: SessionPermission::Workspace,
                        clear_grants: false,
                        policy_version: None,
                    })
                    .await
                    .unwrap();
                signal.write_all(b"go\n").unwrap();
                break;
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(h.prompt(&id, "切换沙盒"), switch);
    })
    .await
    .unwrap();
    let loaded = h.load(&id).await;
    let results: Vec<_> = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .collect();
    assert_eq!(results.len(), 4);
    for (result, expected) in results[1..].iter().zip(["host", "isolated", "isolated"]) {
        assert!(
            !result.is_error && result.content.lines().any(|line| line == expected),
            "{}: {}",
            result.tool_call_id,
            result.content
        );
    }
    let requests = upstream.received_requests().await.unwrap();
    assert!(
        String::from_utf8_lossy(&requests.last().unwrap().body)
            .contains("Sandbox mode: workspace.")
    );
    for prefix in ["!", "!!"] {
        let result = h
            .client
            .call::<SessionBash>(BashParams {
                session_id: id.clone(),
                command: BashCommand::parse(&format!("{prefix}{probe}")).unwrap(),
            })
            .await
            .unwrap();
        assert_eq!(result.result.content.trim(), "host");
    }
    h.close().await;
}

#[tokio::test]
async fn switching_to_yolo_cancels_pending_approval_without_running_the_command() {
    use crate::support::{mount_tool_rounds, tool_stream};
    use moc_protocol::{InteractionResolution, SessionUpdate};
    use serde_json::json;

    let upstream = wiremock::MockServer::builder().start().await;
    let h = Harness::with_ask_support(
        &upstream.uri(),
        "openai_chat",
        "[sandbox]\ndefault_mode='full'\n[tools.bash]\ndeny_patterns=['guard_probe']",
    )
    .await;
    mount_tool_rounds(
        &upstream,
        [tool_stream(vec![(
            "ask",
            "bash",
            json!({"command":"echo guard_probe", "description":"输出标记"}),
        )])],
    )
    .await;
    let id = full_session(&h).await;
    let mut events = h.events.subscribe();
    let switch = async {
        loop {
            match events.recv().await.unwrap() {
                SessionUpdate::InteractionRequested { .. } => {
                    h.client
                        .call::<SessionSetPermission>(SessionSetPermissionParams {
                            session_id: id.clone(),
                            permission: SessionPermission::Yolo,
                            clear_grants: false,
                            policy_version: None,
                        })
                        .await
                        .unwrap();
                }
                SessionUpdate::InteractionResolved { resolution, .. } => {
                    assert_eq!(resolution, InteractionResolution::Cancelled);
                    break;
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(h.prompt(&id, "等待授权"), switch);
    })
    .await
    .unwrap();
    let loaded = h.load(&id).await;
    let result = loaded
        .entries
        .iter()
        .flat_map(|e| e.message.tool_results())
        .next()
        .unwrap();
    assert!(
        result.is_error && result.content.contains("E_PERMISSION_CHANGED"),
        "{}",
        result.content
    );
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
    let id = full_session(&h).await;
    for permission in [SessionPermission::Yolo, SessionPermission::Full] {
        h.client
            .call::<SessionSetPermission>(SessionSetPermissionParams {
                session_id: id.clone(),
                permission,
                clear_grants: false,
                policy_version: None,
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
async fn workspace_guard_checks_escalation_before_payload_and_skips_full_only_rules() {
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
                policy_version: None,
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
            "narrow" | "normal" | "custom" => "[E_BAD_PAYLOAD]",
            "read_wider" | "escape" => "[E_SANDBOX_DENIED] sandbox.on_denied=deny: cannot escalate",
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
            policy_version: None,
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
            policy_version: None,
        })
        .await
        .expect("clear grants while switching");
    assert_eq!(info.permission, SessionPermission::Workspace);

    harness.close().await;
}

#[tokio::test]
async fn set_permission_rejects_modes_without_a_runner() {
    let harness = harness_with(SandboxSupport::full_only()).await;
    let id = full_session(&harness).await;
    let error = harness
        .client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: id,
            permission: SessionPermission::Workspace,
            clear_grants: false,
            policy_version: None,
        })
        .await
        .expect_err("full-only support must reject workspace");
    assert!(error.to_string().contains("可用模式"));
    harness.close().await;
}

#[tokio::test]
async fn unavailable_initial_permission_never_creates_a_host_session() {
    use moc_protocol::methods::{SessionNew, SessionNewParams};
    let harness = harness_with(SandboxSupport::full_only()).await;
    let options = harness
        .client
        .call::<moc_protocol::SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    assert_eq!(options.opening_mode(), SessionPermission::Full);
    assert!(!options.available(options.default_mode));
    assert!(
        options
            .modes
            .iter()
            .any(|item| item.mode == options.default_mode && item.reason.is_some())
    );
    let error = harness
        .client
        .call::<SessionNew>(SessionNewParams::default())
        .await
        .expect_err("默认工作区模式不可用时不能自动切到 Full");
    assert!(error.to_string().contains("workspace"));
    for permission in [
        SessionPermission::Workspace,
        SessionPermission::WorkspaceOnly,
    ] {
        let error = harness
            .client
            .call::<SessionNew>(SessionNewParams {
                permission: Some(permission),
                ..Default::default()
            })
            .await
            .expect_err("不能用 Full 代替不可用的权限模式");
        assert!(error.to_string().contains(permission.as_str()));
    }
    harness.close().await;
}

#[tokio::test]
async fn web_must_commit_initial_mode_and_version_together() {
    use moc_protocol::{SessionNew, SessionNewParams, SessionPermissionOptions};
    let h = Harness::for_frontend("webui", "http://127.0.0.1:1", "").await;
    let options = h
        .client
        .call::<SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    let sessions = h.root.path().join("sessions");
    let count = || std::fs::read_dir(&sessions).unwrap().count();
    let before = count();
    for (permission, policy_version) in [
        (None, None),
        (Some(SessionPermission::Full), None),
        (None, Some(options.version.clone())),
        (Some(SessionPermission::Full), Some("stale".to_owned())),
    ] {
        h.client
            .call::<SessionNew>(SessionNewParams {
                permission,
                policy_version,
                ..Default::default()
            })
            .await
            .expect_err("过期页面不得创建会话");
        assert_eq!(count(), before);
    }
    let session = h
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: Some(SessionPermission::Full),
            policy_version: Some(options.version),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(session.permission, SessionPermission::Full);
    crate::support::attach_control(&h.client, &session.id).await;
    h.client
        .call::<SessionSetPermission>(SessionSetPermissionParams {
            session_id: session.id,
            permission: SessionPermission::Yolo,
            policy_version: None,
            clear_grants: false,
        })
        .await
        .expect_err("Web 切换权限也必须提交版本");
    let workspace = h.root.path().join("userhome/MocProject");
    let params = moc_protocol::SessionPermissionOptionsParams {
        cwd: Some(workspace.display().to_string()),
        session_id: None,
    };
    let options = h
        .client
        .call::<SessionPermissionOptions>(params.clone())
        .await
        .unwrap();
    assert!(!workspace.exists());
    h.client
        .call::<SessionNew>(SessionNewParams {
            cwd: params.cwd.clone(),
            permission: Some(options.default_mode),
            policy_version: Some(options.version),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(workspace.is_dir());
    #[cfg(unix)]
    {
        std::fs::rename(&workspace, workspace.with_file_name("old")).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        h.client
            .call::<SessionPermissionOptions>(params)
            .await
            .expect_err("替换的工作区不沿用旧授权");
    }
    h.close().await;
}

#[tokio::test]
async fn loopback_probe_reason_survives_shared_core_and_session_start() {
    use moc_protocol::{SessionNew, SessionNewParams, SessionPermissionOptions};
    let mut support = all_modes();
    let reason = "sandbox_apply: Operation not permitted";
    support
        .failures
        .push(("workspace-loopback".into(), reason.into()));
    let shared: SandboxSupport =
        serde_json::from_value(serde_json::to_value(&support).unwrap()).unwrap();
    assert_eq!(shared.failure("workspace-loopback"), Some(reason));
    assert!(
        shared
            .diagnostics()
            .iter()
            .any(|line| line.contains(reason))
    );
    let h = Harness::with_sandbox_support(
        "http://127.0.0.1:1",
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[sandbox]\ndefault_mode='workspace'\nexternal_network=false",
        shared,
    )
    .await;
    let options = h
        .client
        .call::<SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    let selected = options
        .modes
        .iter()
        .find(|m| m.mode == options.current)
        .unwrap();
    assert_eq!(selected.reason.as_deref(), Some(reason));
    let error = h
        .client
        .call::<SessionNew>(SessionNewParams::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains(reason), "{error}");
    h.close().await;
}
#[tokio::test]
async fn legacy_write_filter_requires_a_working_workspace() {
    use moc_protocol::{SessionNew, SessionNewParams, SessionPermissionOptions};
    let h = Harness::with_sandbox_support(
        "http://127.0.0.1:1",
        "openai_chat",
        "test/gpt-test:off",
        "test/gpt-test:off",
        "[sandbox]\ndefault_mode='landlock'",
        SandboxSupport::full_only(),
    )
    .await;
    let options = h
        .client
        .call::<SessionPermissionOptions>(Default::default())
        .await
        .unwrap();
    assert_eq!(options.current, SessionPermission::Workspace);
    assert!(!options.available(options.current));
    for permission in [None, Some(options.current)] {
        h.client
            .call::<SessionNew>(SessionNewParams {
                permission,
                ..Default::default()
            })
            .await
            .expect_err("旧配置不能在工作区不可用时隐式放行");
    }
    full_session(&h).await;
    h.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn policy_query_is_read_only_and_cached_sessions_detect_disk_changes() {
    use moc_protocol::{
        SessionNew, SessionNewParams, SessionPermissionOptions, SessionPermissionOptionsParams,
    };
    let h = harness_with(all_modes()).await;
    let cwd = h.root.path().join("cold");
    let config = cwd.join(".moc/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let marker = cwd.join("credential");
    let policy = "[sandbox]\ndefault_mode='landlock'\nnetwork=true\n";
    std::fs::write(
        &config,
        format!(
            "{policy}[providers.test]\napi_key='!touch {}'\n",
            marker.display()
        ),
    )
    .unwrap();
    let params = SessionPermissionOptionsParams {
        cwd: Some(cwd.display().to_string()),
        session_id: None,
    };
    let options = h
        .client
        .call::<SessionPermissionOptions>(params.clone())
        .await
        .unwrap();
    assert_eq!(options.default_mode, SessionPermission::Workspace);
    assert!(!marker.exists());
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 1);
    std::fs::write(&config, policy).unwrap();
    let create = SessionNewParams {
        cwd: params.cwd.clone(),
        ..Default::default()
    };
    let created = h.client.call::<SessionNew>(create.clone()).await.unwrap();
    assert_eq!(created.permission, SessionPermission::Workspace);
    let mtime = config.metadata().unwrap().modified().unwrap();
    std::fs::write(&config, policy.replace("true", "false")).unwrap();
    std::fs::File::open(&config)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    h.client
        .call::<SessionPermissionOptions>(params.clone())
        .await
        .expect_err("不能发布未重新加载的项目配置");
    h.client
        .call::<SessionNew>(create.clone())
        .await
        .expect_err("旧客户端也不能使用旧缓存");
    std::fs::write(&config, policy).unwrap();
    let global = h.root.path().join("home/config.toml");
    let text = std::fs::read_to_string(&global).unwrap();
    std::fs::write(&global, format!("{text}\n[sandbox]\nnetwork=false\n")).unwrap();
    h.client
        .call::<SessionPermissionOptions>(params)
        .await
        .expect_err("被项目覆盖的全局配置也必须复核");
    h.client
        .call::<SessionNew>(create)
        .await
        .expect_err("不能按已过期的全局配置执行");
    h.close().await;
}
