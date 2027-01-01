use super::*;
use crate::service::prompt::tools::authorization::write_preview;
use crate::service::prompt::tools::authorization::write_targets;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod rerun;

fn workspace(directory: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let root = directory.path().join("work");
    let outside = directory.path().join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    (
        root.canonicalize().unwrap(),
        outside.canonicalize().unwrap(),
    )
}

fn outside_workspace_targets(
    cwd: &std::path::Path,
    tool_name: &str,
    arguments: &Value,
) -> Result<Vec<std::path::PathBuf>, crate::tools::ToolError> {
    Ok(write_targets(cwd, tool_name, arguments)?
        .into_iter()
        .filter(|path| crate::tools::workspace_escape(cwd, path).is_some())
        .collect())
}

#[test]
fn grep_checks_every_root_before_requesting_access() {
    use authorization::read_approvals;
    let dir = tempfile::tempdir().unwrap();
    let (root, outside) = workspace(&dir);
    let mut policy = crate::sandbox::SandboxPolicy::full(root.clone());
    policy.mode = moc_protocol::SessionPermission::WorkspaceOnly;
    let args = serde_json::json!({"paths":[".", outside, "restricted"]});
    assert_eq!(
        read_approvals(&root, "grep", &args, &policy).unwrap(),
        [outside]
    );
    policy.deny_read.push(root.join("restricted"));
    assert_eq!(
        read_approvals(&root, "grep", &args, &policy).unwrap_err(),
        root.join("restricted")
    );
}

#[test]
fn writes_inside_the_workspace_need_no_approval() {
    let directory = tempfile::tempdir().unwrap();
    let (root, _) = workspace(&directory);
    for arguments in [
        serde_json::json!({"path":"src/main.rs","content":"x"}),
        serde_json::json!({"path":root.join("nested/new.txt").display().to_string(),"content":"x"}),
    ] {
        assert!(
            outside_workspace_targets(&root, "write", &arguments)
                .unwrap()
                .is_empty(),
            "{arguments}"
        );
    }
    let edit = serde_json::json!({
        "path":"src/main.rs",
        "tag":"0000",
        "edits":{"replace":[{"from":1,"to":1,"text":"change"}]}
    });
    assert!(
        outside_workspace_targets(&root, "edit", &edit)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn write_and_move_targets_outside_the_workspace_require_approval() {
    let directory = tempfile::tempdir().unwrap();
    let (root, outside) = workspace(&directory);
    let write = serde_json::json!({
        "path": outside.join("result.txt").display().to_string(),
        "content": "x"
    });
    assert_eq!(
        outside_workspace_targets(&root, "write", &write).unwrap(),
        vec![outside.join("result.txt")]
    );
    // move 的 target_path 与源文件一起授权，越出工作区的目标也必须检查出来。
    let edit = serde_json::json!({
        "path": "src/main.rs",
        "tag": "0000",
        "edits": {"replace":[{"from":1,"to":1,"text":"change"}]},
        "move": {"from":2,"to":2,"target_path": outside.join("moved.txt").display().to_string(),"target_tag":"0000"}
    });
    assert_eq!(
        outside_workspace_targets(&root, "edit", &edit).unwrap(),
        vec![outside.join("moved.txt")]
    );
}

#[test]
fn write_preview_carries_content_and_marks_truncation() {
    let body = write_preview("first\nsecond");
    assert!(body.contains("first\nsecond"));
    let long = (0..WRITE_PREVIEW_LINES + 5)
        .map(|index| format!("line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let preview = write_preview(&long);
    assert!(preview.contains("line 0") && !preview.contains("line 44"));
    assert!(preview.ends_with("[...]"));
    let wide = "x".repeat(WRITE_PREVIEW_BYTES + 1);
    assert!(write_preview(&wide).ends_with("[...]"));
}

#[test]
fn malformed_write_arguments_surface_the_tool_error() {
    let directory = tempfile::tempdir().unwrap();
    let (root, _) = workspace(&directory);
    let error =
        outside_workspace_targets(&root, "edit", &serde_json::json!({"files":[]})).unwrap_err();
    assert_eq!(error.code, "E_BAD_PAYLOAD");
}

struct ParallelTestTool {
    name: &'static str,
    b_entered: std::sync::Arc<tokio::sync::Notify>,
    start_b_lock: std::sync::Arc<tokio::sync::Notify>,
    contend: bool,
}

impl crate::tools::Tool for ParallelTestTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "parallel test tool"
    }

    fn tier(&self) -> crate::tools::Tier {
        crate::tools::Tier::Read
    }

    fn origin(&self) -> crate::tools::ToolOrigin {
        crate::tools::ToolOrigin::Plugin
    }

    fn permitted_in(
        &self,
        _engine: moc_protocol::SessionEngine,
        _mode: crate::service::mode::Mode,
    ) -> bool {
        true
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> moc_llm::ToolDef {
        moc_llm::ToolDef {
            name: self.name.to_owned(),
            description: Some("parallel test tool".into()),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
            strict: Some(false),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        _args: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<ToolOutcome, crate::tools::ToolError>> {
        Box::pin(async move {
            if self.contend {
                self.b_entered.notify_one();
                self.start_b_lock.notified().await;
                let _guard = ctx.state.lock().await;
                Ok(ToolOutcome::success("contended"))
            } else {
                self.b_entered.notified().await;
                Ok(ToolOutcome::success("fast"))
            }
        })
    }
}

#[tokio::test]
async fn parallel_batch_does_not_deadlock_on_fifo_state_mutex() {
    use crate::service::{Core, CoreConfig};
    use crate::session::{SessionCommitEvent, entries::SessionOrigin};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!("[session]\ndir = {:?}\n", sessions.to_string_lossy()),
    )
    .unwrap();

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: moc_llm::Client::new(),
        ptc_worker: None,
    })
    .unwrap();
    let info = core
        .inner
        .sessions
        .create(
            &cwd,
            "local",
            moc_protocol::SessionEngine::Standard,
            moc_protocol::SessionPermission::Full,
            None,
            SessionOrigin::default(),
            false,
        )
        .await
        .unwrap();
    let record = core.inner.sessions.get(&info.id).await.unwrap();
    core.inner
        .sessions
        .ensure_write_lease(&info.id, &record, "test")
        .await
        .unwrap();

    // 复现单任务 FuturesUnordered + tokio FIFO Mutex 许可饥饿死锁：
    // fast_commit 写入触发 commit_hook 时，先唤醒 contend_state 再由外部任务短暂持锁，
    // 让 contend_state 排在 finish_committed_tool 之前等待 record.state。
    let b_entered = Arc::new(tokio::sync::Notify::new());
    let start_b_lock = Arc::new(tokio::sync::Notify::new());
    let hooked = Arc::new(AtomicBool::new(false));
    {
        let start_b_lock = Arc::clone(&start_b_lock);
        let state = Arc::clone(&record.state);
        let hooked = Arc::clone(&hooked);
        core.inner
            .sessions
            .set_commit_hook(Arc::new(move |_sid, _state, event| {
                if matches!(event, SessionCommitEvent::Appended(_))
                    && !hooked.swap(true, Ordering::AcqRel)
                {
                    start_b_lock.notify_one();
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let guard = state.lock().await;
                        for _ in 0..8 {
                            tokio::task::yield_now().await;
                        }
                        drop(guard);
                    });
                }
            }));
    }

    let tool_b: Arc<dyn crate::tools::Tool> = Arc::new(ParallelTestTool {
        name: "test_contend_state",
        b_entered: Arc::clone(&b_entered),
        start_b_lock: Arc::clone(&start_b_lock),
        contend: true,
    });
    let tool_a: Arc<dyn crate::tools::Tool> = Arc::new(ParallelTestTool {
        name: "test_fast_commit",
        b_entered: Arc::clone(&b_entered),
        start_b_lock: Arc::clone(&start_b_lock),
        contend: false,
    });
    let tool_ctx = tool_context(&core, &info.id, vec![tool_b, tool_a]).await;
    let calls = vec![
        super::super::ReplayCall {
            owner: "assistant".into(),
            call: moc_llm::ToolCall {
                id: "call_b".into(),
                name: "test_contend_state".into(),
                arguments: "{}".into(),
            },
            wait: None,
        },
        super::super::ReplayCall {
            owner: "assistant".into(),
            call: moc_llm::ToolCall {
                id: "call_a".into(),
                name: "test_fast_commit".into(),
                arguments: "{}".into(),
            },
            wait: None,
        },
    ];

    let batch = tokio::time::timeout(
        Duration::from_secs(2),
        execute_tool_batch(&core.inner, &tool_ctx, &record, &calls, None),
    )
    .await
    .expect("并行工具批次不得在 tokio FIFO Mutex 上自锁")
    .unwrap();
    assert!(!batch.control_end);
    assert_eq!(record.state.lock().await.tool_calls_since_todo, 2);
}

async fn tool_context(
    core: &crate::Core,
    id: &str,
    tools: Vec<std::sync::Arc<dyn crate::tools::Tool>>,
) -> ToolCtx {
    use crate::service::{
        operation::{ClientCapabilitySnapshot, OperationContext},
        prompt::guard::PromptGuard,
    };
    use crate::tools::{ToolScope, catalog::ToolCatalog};
    use std::sync::Arc;
    let record = core.inner.sessions.get(id).await.unwrap();
    let cwd = std::path::PathBuf::from(&record.state.lock().await.session.cwd);
    let cancel = tokio_util::sync::CancellationToken::new();
    let mcp = moc_mcp::McpManager::new(Vec::new(), cancel.child_token());
    let catalog = Arc::new(
        ToolCatalog::new(
            &core.inner.tools,
            &moc_mcp::McpSnapshot::default(),
            Arc::clone(&mcp),
            tools,
            ToolScope::top(),
        )
        .unwrap(),
    );
    let runtime = core.inner.runtime(id).await;
    let guard = PromptGuard::new(cancel.child_token(), None);
    let op = OperationContext::new(
        "op_test".into(),
        id.into(),
        cancel.clone(),
        ClientCapabilitySnapshot::default(),
        core.inner.session_hub(id),
    );
    let plugins = core.inner.project_plugins(&cwd).await.unwrap();
    let epoch = core.inner.sessions.permission(id).await.unwrap();
    ToolCtx {
        session_id: id.into(),
        prompt_id: "p_1".into(),
        cwd,
        paths: record.paths.clone(),
        config: core.config_snapshot(),
        state: Arc::clone(&record.state),
        anchors: Arc::clone(&runtime.anchors),
        op,
        cancel,
        guard,
        sessions: Arc::clone(&core.inner.sessions),
        core: Arc::clone(&core.inner),
        catalog,
        engine: moc_protocol::SessionEngine::Standard,
        mode: crate::service::mode::Mode::Default,
        permission: epoch.mode,
        allow_agents: false,
        subagent: false,
        user_initiated: true,
        goal_round: None,
        nested: false,
        delivery: None,
        jobs: Arc::clone(&runtime.jobs),
        execution_started: Arc::default(),
        replay_dispatch: None,
        mcp,
        skills: Arc::new(crate::skills::SkillIndex::default()),
        plugins,
        model: "local".into(),
        accepts_image: false,
        tool_call_id: String::new(),
        tool_owner: None,
        resume_wait: None,
        bash_attempt: Default::default(),
        loaded_skills: Arc::clone(&runtime.loaded_skills),
        sandbox_support: core.inner.sandbox_support.clone(),
        sandbox_grants: runtime.sandbox_grants(&epoch),
        permission_epoch: epoch,
        call_grants: crate::sandbox::SandboxGrants::default(),
        authorized_paths: Vec::new(),
        approval: None,
        sandbox_scratch: runtime.sandbox_scratch.clone(),
        turbo: None,
    }
}

#[tokio::test]
async fn sanitize_tool_images_strips_corrupted_images_before_persisting() {
    use base64::Engine as _;

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let valid = moc_llm::ImageSource::Base64 {
        media_type: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(TINY_PNG),
    };
    let broken = moc_llm::ImageSource::Base64 {
        media_type: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(b"not-an-image"),
    };
    let client = moc_llm::Client::new();
    let mut content = "[shot.png]".to_owned();
    let mut display = "[shot.png]".to_owned();
    let mut images = vec![valid.clone(), broken];

    super::sanitize_tool_images(&client, &mut content, Some(&mut display), &mut images).await;

    assert_eq!(images, vec![valid], "仅合法图片应被保留写入历史");
    assert!(
        content.contains("Image #2 skipped"),
        "结果正文应向模型说明被跳过图片原因：{content}"
    );
    assert!(display.contains("Image #2 skipped"));
}

#[tokio::test]
async fn direct_write_bypasses_authorize_still_blocks_outside_and_recheck_blocks_symlink_escape() {
    use crate::service::{Core, CoreConfig};
    use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
    use crate::service::prompt::guard::PromptGuard;
    use crate::session::entries::SessionOrigin;
    use crate::tools::{Tool, ToolScope, catalog::ToolCatalog, write::WriteTool};
    use std::sync::Arc;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("work");
    let outside = root.path().join("outside");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            "[sandbox]\nshare_host_tmp = false\n[session]\ndir = {:?}\n",
            sessions.to_string_lossy()
        ),
    )
    .unwrap();

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: moc_llm::Client::new(),
        ptc_worker: None,
    })
    .unwrap();
    let info = core
        .inner
        .sessions
        .create(
            &cwd,
            "local",
            moc_protocol::SessionEngine::Standard,
            moc_protocol::SessionPermission::WorkspaceOnly,
            None,
            SessionOrigin::default(),
            false,
        )
        .await
        .unwrap();
    let record = core.inner.sessions.get(&info.id).await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mcp = moc_mcp::McpManager::new(Vec::new(), cancel.child_token());
    let catalog = Arc::new(
        ToolCatalog::new(
            &core.inner.tools,
            &moc_mcp::McpSnapshot::default(),
            Arc::clone(&mcp),
            Vec::new(),
            ToolScope::top(),
        )
        .unwrap(),
    );
    let runtime = core.inner.runtime(&info.id).await;
    let guard = PromptGuard::new(cancel.child_token(), None);
    let op = OperationContext::new(
        "op_sec".into(),
        info.id.clone(),
        cancel.clone(),
        ClientCapabilitySnapshot::default(),
        core.inner.session_hub(&info.id),
    );
    let plugins = core.inner.project_plugins(&cwd).await.unwrap();
    let epoch = core.inner.sessions.permission(&info.id).await.unwrap();
    let base_ctx = ToolCtx {
        session_id: info.id.clone(),
        prompt_id: "p_sec".into(),
        cwd: cwd.clone(),
        paths: record.paths.clone(),
        config: core.config_snapshot(),
        state: Arc::clone(&record.state),
        anchors: Arc::clone(&runtime.anchors),
        op,
        cancel,
        guard,
        sessions: Arc::clone(&core.inner.sessions),
        core: Arc::clone(&core.inner),
        catalog,
        engine: moc_protocol::SessionEngine::Standard,
        mode: crate::service::mode::Mode::Default,
        permission: moc_protocol::SessionPermission::WorkspaceOnly,
        allow_agents: false,
        subagent: false,
        user_initiated: true,
        goal_round: None,
        nested: false,
        delivery: None,
        jobs: Arc::clone(&runtime.jobs),
        execution_started: Arc::default(),
        replay_dispatch: None,
        mcp,
        skills: Arc::new(crate::skills::SkillIndex::default()),
        plugins,
        model: "local".into(),
        accepts_image: false,
        tool_call_id: String::new(),
        tool_owner: None,
        resume_wait: None,
        bash_attempt: Default::default(),
        loaded_skills: Arc::clone(&runtime.loaded_skills),
        sandbox_support: core.inner.sandbox_support.clone(),
        sandbox_grants: runtime.sandbox_grants(&epoch),
        permission_epoch: epoch,
        call_grants: crate::sandbox::SandboxGrants::default(),
        authorized_paths: Vec::new(),
        approval: None,
        sandbox_scratch: runtime.sandbox_scratch.clone(),
        turbo: None,
    };

    // 1. 直接调用 Tool::run 绕过 authorize 时，越界写入必须被拦截。
    let outside_file = outside.join("blocked.txt");
    let err = WriteTool
        .run(
            &base_ctx,
            serde_json::json!({ "path": outside_file.to_string_lossy(), "content": "nope" }),
        )
        .await
        .expect_err("绕过 authorize 的越界写入必须失败");
    assert_eq!(err.code, "E_SANDBOX_DENIED");
    assert!(!outside_file.exists());

    // 2. 正常 authorize 路径会填充单次调用的 authorized_paths，且不污染会话级 sandbox_grants。
    let inside_args = serde_json::json!({ "path": "nested/ok.txt", "content": "hello" });
    let auth = super::authorization::authorize(&base_ctx, "c_ok", "write", &inside_args)
        .await
        .unwrap();
    let super::Authorization::Allowed(execution) = auth else {
        panic!("工作区内写入应被授权");
    };
    assert_eq!(execution.authorized_paths.len(), 1);
    assert!(base_ctx.sandbox_grants.read().write_paths.is_empty());

    let mut exec_ctx = base_ctx.clone();
    exec_ctx.authorized_paths = execution.authorized_paths;
    WriteTool.run(&exec_ctx, inside_args).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(cwd.join("nested/ok.txt")).unwrap(),
        "hello"
    );

    // 3. 即使 authorized_paths 包含某个请求路径，若磁盘上在写入前被替换成指向工作区外的符号链接，
    // write 在 ensure_parent_for_write 之后的强制二次校验仍必须拦下逃逸写入。
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let link_dir = cwd.join("escaped_dir");
        let target_in_link = link_dir.join("pwn.txt");
        let mut stale_ctx = base_ctx.clone();
        stale_ctx.authorized_paths.push(crate::sandbox::AuthorizedPath {
            requested: target_in_link.clone(),
            resolved: target_in_link.clone(),
            access: crate::sandbox::Access::Write,
        });
        symlink(&outside, &link_dir).unwrap();
        let err = WriteTool
            .run(
                &stale_ctx,
                serde_json::json!({ "path": "escaped_dir/pwn.txt", "content": "escape" }),
            )
            .await
            .expect_err("create_dir_all 后的二次边界校验必须拦截符号链接逃逸");
        assert_eq!(err.code, "E_SANDBOX_DENIED");
        assert!(!outside.join("pwn.txt").exists());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn check_bash_guard_and_authorize_do_not_starve_current_thread_runtime() {
    use crate::service::{Core, CoreConfig};
    use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
    use crate::service::prompt::guard::PromptGuard;
    use crate::session::entries::SessionOrigin;
    use crate::tools::{ToolScope, catalog::ToolCatalog};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("work");
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!("[session]\ndir = {:?}\n", sessions.to_string_lossy()),
    )
    .unwrap();
    for i in 0..16 {
        std::fs::write(cwd.join(format!("file_{i}.txt")), "hello").unwrap();
    }

    let core = Core::new(CoreConfig {
        home,
        cwd: cwd.clone(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: moc_llm::Client::new(),
        ptc_worker: None,
    })
    .unwrap();
    let info = core
        .inner
        .sessions
        .create(
            &cwd,
            "local",
            moc_protocol::SessionEngine::Standard,
            moc_protocol::SessionPermission::WorkspaceOnly,
            None,
            SessionOrigin::default(),
            false,
        )
        .await
        .unwrap();
    let record = core.inner.sessions.get(&info.id).await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mcp = moc_mcp::McpManager::new(Vec::new(), cancel.child_token());
    let catalog = Arc::new(
        ToolCatalog::new(
            &core.inner.tools,
            &moc_mcp::McpSnapshot::default(),
            Arc::clone(&mcp),
            Vec::new(),
            ToolScope::top(),
        )
        .unwrap(),
    );
    let runtime = core.inner.runtime(&info.id).await;
    let guard = PromptGuard::new(cancel.child_token(), None);
    let op = OperationContext::new(
        "op_sched".into(),
        info.id.clone(),
        cancel.clone(),
        ClientCapabilitySnapshot::default(),
        core.inner.session_hub(&info.id),
    );
    let plugins = core.inner.project_plugins(&cwd).await.unwrap();
    let epoch = core.inner.sessions.permission(&info.id).await.unwrap();
    let tool_ctx = Arc::new(ToolCtx {
        session_id: info.id.clone(),
        prompt_id: "p_sched".into(),
        cwd: cwd.clone(),
        paths: record.paths.clone(),
        config: core.config_snapshot(),
        state: Arc::clone(&record.state),
        anchors: Arc::clone(&runtime.anchors),
        op,
        cancel,
        guard,
        sessions: Arc::clone(&core.inner.sessions),
        core: Arc::clone(&core.inner),
        catalog,
        engine: moc_protocol::SessionEngine::Standard,
        mode: crate::service::mode::Mode::Default,
        permission: moc_protocol::SessionPermission::WorkspaceOnly,
        allow_agents: false,
        subagent: false,
        user_initiated: true,
        goal_round: None,
        nested: false,
        delivery: None,
        jobs: Arc::clone(&runtime.jobs),
        execution_started: Arc::default(),
        replay_dispatch: None,
        mcp,
        skills: Arc::new(crate::skills::SkillIndex::default()),
        plugins,
        model: "local".into(),
        accepts_image: false,
        tool_call_id: String::new(),
        tool_owner: None,
        resume_wait: None,
        bash_attempt: Default::default(),
        loaded_skills: Arc::clone(&runtime.loaded_skills),
        sandbox_support: core.inner.sandbox_support.clone(),
        sandbox_grants: runtime.sandbox_grants(&epoch),
        permission_epoch: epoch,
        call_grants: crate::sandbox::SandboxGrants::default(),
        authorized_paths: Vec::new(),
        approval: None,
        sandbox_scratch: runtime.sandbox_scratch.clone(),
        turbo: None,
    });

    // 构造 weight > 64 的复杂内联 Python 脚本，触发 32 MiB 独立栈线程分析。
    let mut py_lines = String::from("x = 0\n");
    for i in 0..80 {
        py_lines.push_str(&format!("if x >= {i}:\n    x += 1\n"));
    }
    let heavy_bash = format!("python3 -c '{}'", py_lines);

    let done = Arc::new(AtomicBool::new(false));
    let done_hb = Arc::clone(&done);
    let hb = tokio::spawn(async move {
        let mut ticks = 0usize;
        while !done_hb.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(2)).await;
            ticks += 1;
        }
        ticks
    });

    let mut set = tokio::task::JoinSet::new();
    for i in 0..16 {
        let ctx = Arc::clone(&tool_ctx);
        let target = format!("file_{i}.txt");
        set.spawn(async move {
            let args = serde_json::json!({ "path": target, "content": "hi" });
            for _ in 0..4 {
                let auth = super::authorization::authorize(&ctx, "c", "write", &args)
                    .await
                    .unwrap();
                assert!(matches!(auth, super::Authorization::Allowed(_)));
            }
        });
    }
    for _ in 0..4 {
        let ctx = Arc::clone(&tool_ctx);
        let cmd = heavy_bash.clone();
        set.spawn(async move {
            let empty_args = serde_json::json!({});
            let outcome = super::authorization::check_bash_guard(
                &ctx,
                Some("c_bash"),
                &cmd,
                Some(crate::shell::ShellKind::Bash),
                &ctx.cwd,
                &empty_args,
            )
            .await
            .unwrap();
            assert!(outcome.is_none());
        });
    }
    while let Some(res) = set.join_next().await {
        res.unwrap();
    }
    done.store(true, Ordering::Relaxed);
    let ticks = hb.await.unwrap();
    assert!(
        ticks >= 3,
        "卸载至 blocking 池后，单线程 Tokio 心跳定时器在并发检查期间应持续推进（实际 ticks={ticks}）"
    );
}
