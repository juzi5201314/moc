//! 受管 Git 工作树的创建、恢复、共享与回收。

use std::path::{Path, PathBuf};
use std::process::Command;

use moc_protocol::{RpcCallError, methods::*};
use wiremock::MockServer;

use crate::support::{Harness, attach_control};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "moc-test")
        .env("GIT_AUTHOR_EMAIL", "test@moc.local")
        .env("GIT_COMMITTER_NAME", "moc-test")
        .env("GIT_COMMITTER_EMAIL", "test@moc.local")
        .output()
        .expect("执行 git 失败");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_rust_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join(".gitignore"), ".env\n/target\nshared-data/\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "init"]);

    // 本地忽略文件、主仓库 target/、自定义共享目录
    std::fs::write(dir.join(".env"), "API_KEY=local-secret\n").unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::create_dir_all(dir.join("shared-data")).unwrap();
    std::fs::write(dir.join("shared-data/blob.txt"), "cached-blob").unwrap();
}

#[tokio::test]
async fn worktree_create_hydrate_carry_dirty_and_env() {
    let server = MockServer::builder().start().await;
    let h = Harness::new(
        &server.uri(),
        "openai_chat",
        "[worktree]\nsymlink = [\"shared-data\"]\n[worktree.env]\nCUSTOM_ROOT = \"${REPO_ROOT}\"\n",
    )
    .await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);

    // 在主仓库制造未提交改动（已跟踪修改 + 未跟踪文件）
    std::fs::write(
        repo.join("src/main.rs"),
        "fn main() { println!(\"dirty\"); }\n",
    )
    .unwrap();
    std::fs::write(repo.join("notes.txt"), "untracked-note").unwrap();

    let info = h
        .client
        .call::<SessionNew>(SessionNewParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            permission: None,
            policy_version: None,
            worktree: Some(SessionNewWorktreeSpec {
                base_branch: Some("main".into()),
                remote: false,
                branch: None,
                carry_dirty: true,
            }),
        })
        .await
        .expect("创建 worktree 会话应成功");

    let wt = info.worktree.as_ref().expect("应携带 worktree 元数据");
    assert_eq!(wt.status, SessionWorktreeStatus::Active);
    assert!(wt.managed);
    assert!(wt.branch.starts_with("moc/"));
    let wt_path = PathBuf::from(&info.cwd);
    assert_ne!(wt_path, repo);
    assert!(wt_path.is_dir());

    // carry_dirty：改动已复制到新工作树，且主目录保持原样未被清空
    assert_eq!(
        std::fs::read_to_string(wt_path.join("src/main.rs")).unwrap(),
        "fn main() { println!(\"dirty\"); }\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt_path.join("notes.txt")).unwrap(),
        "untracked-note"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("src/main.rs")).unwrap(),
        "fn main() { println!(\"dirty\"); }\n"
    );
    assert!(repo.join("notes.txt").is_file());

    // copy_ignored 与 symlink 生效
    assert_eq!(
        std::fs::read_to_string(wt_path.join(".env")).unwrap(),
        "API_KEY=local-secret\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt_path.join("shared-data/blob.txt")).unwrap(),
        "cached-blob"
    );

    // 手动 bash 注入了 CARGO_TARGET_DIR=<主仓库>/target 与自定义 worktree.env
    attach_control(&h.client, &info.id).await;
    let bash = h
        .client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "printf '%s|%s' \"$CARGO_TARGET_DIR\" \"$CUSTOM_ROOT\"".into(),
                exclude_from_context: true,
            },
        })
        .await
        .expect("手动 bash 应成功");
    let canonical_repo = std::fs::canonicalize(&repo).unwrap();
    let expected_target = canonical_repo.join("target");
    assert!(
        bash.result
            .content
            .contains(&expected_target.to_string_lossy().into_owned()),
        "CARGO_TARGET_DIR 应指向主仓库 target/，实际输出：{}",
        bash.result.content
    );
    assert!(
        bash.result
            .content
            .contains(&canonical_repo.to_string_lossy().into_owned()),
        "CUSTOM_ROOT 应展开为 REPO_ROOT，实际输出：{}",
        bash.result.content
    );
}

#[tokio::test]
async fn open_worktree_confirms_only_selected_changes_and_keeps_session_history() {
    use crate::support::{mount_tool_rounds, tool_stream};
    use moc_protocol::methods::WorkspaceWorktreeOpenResult::*;

    let server = MockServer::start().await;
    let h = Harness::new(&server.uri(), "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    git(&repo, &["branch", "base"]);
    std::fs::write(repo.join("main-only.txt"), "源分支独有").unwrap();
    git(&repo, &["add", "main-only.txt"]);
    git(&repo, &["commit", "-m", "仅添加到主分支"]);
    let path = "notes/本次 修改.txt";
    mount_tool_rounds(
        &server,
        [tool_stream(vec![(
            "write_note",
            "write",
            serde_json::json!({"path": path, "content": "初稿"}),
        )])],
    )
    .await;
    let id = h.session(SessionEngine::Standard).await;
    h.prompt(&id, "写笔记").await;
    let history = h.load(&id).await.entries;
    std::fs::write(repo.join("other.txt"), "另一个会话").unwrap();
    std::fs::write(repo.join("main-only.txt"), "源分支上的改动").unwrap();
    std::fs::remove_file(repo.join("src/main.rs")).unwrap();
    let mut request = WorkspaceWorktreeOpenParams {
        session_id: id.clone(),
        base_branch: "base".into(),
        remote: false,
        branch: Some("topic/session".into()),
        confirmation: None,
    };
    let preview = |result| {
        let NeedsConfirmation { revision, files } = result else {
            panic!("未确认前不应切换")
        };
        assert_eq!(files.len(), 4);
        let conflict = files.iter().find(|f| f.path == "main-only.txt").unwrap();
        assert!(conflict.copy_id.is_none());
        assert_eq!(
            files
                .iter()
                .filter(|f| f.recorded)
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            [path]
        );
        WorktreeOpenConfirmation {
            revision,
            copy_ids: files
                .into_iter()
                .filter(|f| f.path == path || f.path == "src/main.rs")
                .map(|f| f.copy_id.unwrap())
                .collect(),
        }
    };
    request.confirmation = Some(preview(
        h.client
            .call::<WorkspaceWorktreeOpen>(request.clone())
            .await
            .unwrap(),
    ));
    assert!(h.load(&id).await.session.worktree.is_none());
    // 选中文件已变化，不能沿用旧确认；未选文件随后变化不影响切换。
    std::fs::write(repo.join(path), "校订后的笔记").unwrap();
    request.confirmation = Some(preview(
        h.client
            .call::<WorkspaceWorktreeOpen>(request.clone())
            .await
            .unwrap(),
    ));
    assert_eq!(git(&repo, &["branch", "--list", "topic/session"]), "");
    std::fs::write(repo.join("other.txt"), "继续编辑其他内容").unwrap();
    git(&repo, &["add", "other.txt"]);
    let before = git(&repo, &["status", "--porcelain"]);
    let Opened { session } = h
        .client
        .call::<WorkspaceWorktreeOpen>(request)
        .await
        .unwrap()
    else {
        panic!("已确认的文件应可复制")
    };
    assert_eq!(session.id, id);
    let dest = Path::new(&session.cwd);
    assert_eq!(git(dest, &["branch", "--show-current"]), "topic/session");
    assert_eq!(
        std::fs::read_to_string(dest.join(path)).unwrap(),
        "校订后的笔记"
    );
    assert!(!dest.join("other.txt").exists());
    assert!(!dest.join("main-only.txt").exists());
    assert!(!dest.join("src/main.rs").exists());
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(git(&repo, &["status", "--porcelain"]), before);
    assert_eq!(
        std::fs::read_to_string(repo.join(path)).unwrap(),
        "校订后的笔记"
    );
    let loaded = h.load(&id).await;
    assert_eq!(loaded.session.cwd, session.cwd);
    assert_eq!(loaded.entries, history);
}

#[tokio::test]
async fn open_worktree_only_blocks_the_running_session() {
    use std::time::Duration;
    use wiremock::{Mock, ResponseTemplate, matchers::method};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let h = Harness::new(&server.uri(), "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    git(&repo, &["update-ref", "refs/remotes/origin/base", "HEAD"]);
    let running = h.session(SessionEngine::Standard).await;
    let idle = h.session(SessionEngine::Standard).await;
    let mut events = h.events.subscribe();
    let open = async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionUpdate::PromptStarted { .. }
        ) {}
        let mut params = WorkspaceWorktreeOpenParams {
            session_id: running.clone(),
            base_branch: "origin/base".into(),
            remote: true,
            branch: None,
            confirmation: None,
        };
        let err = h
            .client
            .call::<WorkspaceWorktreeOpen>(params.clone())
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            Some(moc_protocol::RpcErrorCode::SessionBusy.code())
        );
        params.session_id = idle.clone();
        let result = h
            .client
            .call::<WorkspaceWorktreeOpen>(params)
            .await
            .unwrap();
        let WorkspaceWorktreeOpenResult::Opened { session } = result else {
            panic!("干净工作区无需确认")
        };
        assert_eq!(session.id, idle);
        assert_eq!(session.worktree.unwrap().base_branch, "origin/base");
        h.client
            .call::<SessionCancel>(SessionCancelParams {
                session_id: running.clone(),
                operation_id: None,
            })
            .await
            .unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(h.prompt(&running, "并行任务"), open);
    })
    .await
    .unwrap();
    assert_eq!(
        Path::new(&h.load(&running).await.session.cwd),
        repo.canonicalize().unwrap()
    );
}

#[tokio::test]
async fn worktree_prepare_failed_blocks_until_retry_or_rollback() {
    let server = MockServer::builder().start().await;
    let marker = tempfile::tempdir().unwrap();
    let gate_file = marker.path().join("allow.ok");
    let setup_cmd = format!("test -f '{}'", gate_file.display());
    let extra = format!("[worktree]\nsetup = [\"{setup_cmd}\"]\n");
    let h = Harness::new(&server.uri(), "openai_chat", &extra).await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);

    // 1. setup 失败 → 保留工作树与会话，状态为 PrepareFailed
    let info = h
        .client
        .call::<SessionNew>(SessionNewParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            permission: None,
            policy_version: None,
            worktree: Some(SessionNewWorktreeSpec {
                base_branch: Some("main".into()),
                remote: false,
                branch: Some("feat/setup-check".into()),
                carry_dirty: false,
            }),
        })
        .await
        .expect("setup 失败不应丢弃会话");
    let wt = info.worktree.as_ref().expect("应有 worktree");
    assert_eq!(wt.status, SessionWorktreeStatus::PrepareFailed);
    assert!(wt.prepare_error.is_some());
    assert!(Path::new(&info.cwd).is_dir());

    // 2. PrepareFailed 期间阻断手动 bash
    attach_control(&h.client, &info.id).await;
    let blocked = h
        .client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "echo hi".into(),
                exclude_from_context: true,
            },
        })
        .await;
    assert!(blocked.is_err(), "PrepareFailed 状态必须阻断执行");

    // 3. 修复条件后选择 Retry → 转 Active，之后 bash 恢复可用
    std::fs::write(&gate_file, "ok").unwrap();
    let retried = h
        .client
        .call::<WorkspaceWorktreePrepareAction>(WorkspaceWorktreePrepareActionParams {
            session_id: info.id.clone(),
            action: WorktreePrepareDecision::Retry,
        })
        .await
        .expect("Retry 应成功");
    assert!(!retried.deleted);
    assert_eq!(
        retried
            .session
            .as_ref()
            .and_then(|s| s.worktree.as_ref())
            .map(|w| w.status),
        Some(SessionWorktreeStatus::Active)
    );

    let ok_bash = h
        .client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "echo ready".into(),
                exclude_from_context: true,
            },
        })
        .await
        .expect("Active 后 bash 应恢复");
    assert!(ok_bash.result.content.contains("ready"));

    // 4. 再建一个失败工作树并测试 RollbackDelete（目录与会话均被清理）
    std::fs::remove_file(&gate_file).unwrap();
    let info2 = h
        .client
        .call::<SessionNew>(SessionNewParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            permission: None,
            policy_version: None,
            worktree: Some(SessionNewWorktreeSpec {
                base_branch: Some("main".into()),
                remote: false,
                branch: Some("feat/rollback-me".into()),
                carry_dirty: false,
            }),
        })
        .await
        .unwrap();
    let wt2_dir = PathBuf::from(&info2.cwd);
    assert!(wt2_dir.is_dir());
    let rolled = h
        .client
        .call::<WorkspaceWorktreePrepareAction>(WorkspaceWorktreePrepareActionParams {
            session_id: info2.id.clone(),
            action: WorktreePrepareDecision::RollbackDelete,
        })
        .await
        .expect("RollbackDelete 应成功");
    assert!(rolled.deleted);
    assert!(!wt2_dir.exists(), "RollbackDelete 必须删除工作树目录");
}

#[tokio::test]
async fn worktree_fork_refcount_clean_recreate_and_zero_risk_gc() {
    let server = MockServer::builder().start().await;
    let h = Harness::new(&server.uri(), "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);

    // 先执行一条命令，确保分叉前已有会话日志。
    let s1 = h
        .client
        .call::<SessionNew>(SessionNewParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            permission: None,
            policy_version: None,
            worktree: Some(SessionNewWorktreeSpec {
                base_branch: Some("main".into()),
                remote: false,
                branch: Some("feat/shared".into()),
                carry_dirty: false,
            }),
        })
        .await
        .unwrap();
    let wt_dir = PathBuf::from(&s1.cwd);
    attach_control(&h.client, &s1.id).await;
    h.client
        .call::<SessionBash>(BashParams {
            session_id: s1.id.clone(),
            command: BashCommand {
                command: "echo hello".into(),
                exclude_from_context: true,
            },
        })
        .await
        .unwrap();

    // 分叉会话仍引用工作树，删除原会话应保留目录。
    let forked = h
        .client
        .call::<SessionFork>(SessionForkParams {
            session_id: s1.id.clone(),
            entry_id: None,
            title: None,
        })
        .await
        .expect("分叉工作树会话应成功");
    assert_eq!(forked.session.cwd, s1.cwd);
    assert_eq!(
        forked.session.worktree.as_ref().map(|w| &w.id),
        s1.worktree.as_ref().map(|w| &w.id)
    );

    h.client
        .call::<SessionDelete>(SessionDeleteParams {
            session_id: s1.id.clone(),
            worktree_action: WorktreeDeleteAction::Default,
        })
        .await
        .expect("删除 s1 应成功");
    assert!(wt_dir.is_dir(), "fork 会话仍引用该工作树，目录绝不可被删除");

    // 清理目录后，历史只读，重建工作树后可继续执行。
    attach_control(&h.client, &forked.session.id).await;
    let cleaned = h
        .client
        .call::<WorkspaceWorktreeClean>(WorkspaceWorktreeCleanParams {
            session_id: forked.session.id.clone(),
            force: false,
            delete_unmerged_branch: false,
            preserve_branch: false,
        })
        .await
        .expect("clean 应成功");
    assert!(cleaned.removed_dir);
    assert!(!wt_dir.exists(), "clean 后目录应被移除");
    assert_eq!(
        cleaned.session.worktree.as_ref().map(|w| w.status),
        Some(SessionWorktreeStatus::Cleaned)
    );
    let blocked = h
        .client
        .call::<SessionBash>(BashParams {
            session_id: forked.session.id.clone(),
            command: BashCommand {
                command: "echo nope".into(),
                exclude_from_context: true,
            },
        })
        .await;
    assert!(blocked.is_err(), "Cleaned 态必须阻断执行");

    let recreated = h
        .client
        .call::<WorkspaceWorktreeRecreate>(WorkspaceWorktreeRecreateParams {
            session_id: forked.session.id.clone(),
            switch_to_main: false,
        })
        .await
        .expect("重建工作树应成功");
    let rec_wt = recreated
        .session
        .worktree
        .as_ref()
        .expect("重建后应有 worktree");
    assert_eq!(rec_wt.status, SessionWorktreeStatus::Active);
    let new_wt_dir = PathBuf::from(&recreated.session.cwd);
    assert!(new_wt_dir.is_dir());

    // 未合并提交和未提交改动都需要删除确认。
    std::fs::write(new_wt_dir.join("feature.txt"), "unmerged work\n").unwrap();
    git(&new_wt_dir, &["add", "feature.txt"]);
    git(&new_wt_dir, &["commit", "-m", "unmerged feature"]);
    std::fs::write(new_wt_dir.join("wip.txt"), "dirty wip").unwrap();

    let confirm_err = h
        .client
        .call::<SessionDelete>(SessionDeleteParams {
            session_id: forked.session.id.clone(),
            worktree_action: WorktreeDeleteAction::Default,
        })
        .await
        .expect_err("存在脏改动/未合并提交时默认删除应要求确认");
    let RpcCallError::Rpc(rpc_err) = confirm_err else {
        panic!("应返回远端 RpcError，实际：{confirm_err:?}");
    };
    let err_data = rpc_err.data.expect("应携带结构化确认载荷");
    assert_eq!(
        err_data.get("kind").and_then(|v| v.as_str()),
        Some("worktree_delete_confirm")
    );
    assert!(
        err_data
            .get("status")
            .and_then(|s| s.get("untracked"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            >= 1
    );
    assert_eq!(err_data.get("ahead").and_then(|v| v.as_u64()), Some(1));

    // 选择 Keep 后，即使没有关联会话，回收也应跳过该工作树。
    h.client
        .call::<SessionDelete>(SessionDeleteParams {
            session_id: forked.session.id.clone(),
            worktree_action: WorktreeDeleteAction::Keep,
        })
        .await
        .expect("Keep 应仅删会话");
    assert!(new_wt_dir.is_dir());

    let listed = h
        .client
        .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            all_repos: false,
        })
        .await
        .expect("list 应成功");
    let entry = listed
        .worktrees
        .iter()
        .find(|e| e.id == rec_wt.id)
        .expect("孤儿工作树应出现在列表中");
    assert!(entry.orphan);
    assert!(
        entry.status.staged + entry.status.unstaged + entry.status.untracked > 0,
        "应检测到脏改动"
    );
    assert_eq!(entry.ahead, 1);

    let gc = h
        .client
        .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            all_repos: false,
            dry_run: false,
            include_unexpired_clean: true,
        })
        .await
        .expect("gc 应成功");
    assert!(
        !gc.removed_ids.contains(&rec_wt.id),
        "回收应保留含未提交改动或未合并提交的工作树"
    );
    assert!(new_wt_dir.is_dir());

    // 强制移除目录与删除未合并分支是两个独立选项。
    let removed = h
        .client
        .call::<WorkspaceWorktreeRemove>(WorkspaceWorktreeRemoveParams {
            repo_root: rec_wt.repo_root.clone(),
            worktree_id: rec_wt.id.clone(),
            force: true,
            delete_unmerged_branch: false,
            preserve_branch: false,
            keep: None,
        })
        .await
        .expect("force remove 应成功");
    assert!(removed.removed_dir);
    assert!(
        !removed.removed_branch,
        "未勾选强制删分支时应保留未合并分支"
    );
    assert!(!new_wt_dir.exists());
    let branches = git(&repo, &["branch", "--list", &rec_wt.branch]);
    assert!(
        branches.contains(&rec_wt.branch),
        "未合并分支应仍存在于仓库中"
    );
}

async fn managed_session(h: &Harness, repo: &Path) -> SessionInfo {
    let info = h
        .client
        .call::<SessionNew>(SessionNewParams {
            cwd: Some(repo.to_string_lossy().into_owned()),
            worktree: Some(SessionNewWorktreeSpec::default()),
            ..Default::default()
        })
        .await
        .unwrap();
    attach_control(&h.client, &info.id).await;
    info
}

#[tokio::test]
async fn recovery_never_overwrites_live_or_shared_work() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let file = Path::new(&info.cwd).join("unfinished.txt");
    std::fs::write(&file, "不可覆盖").unwrap();
    let recreate = WorkspaceWorktreeRecreateParams {
        session_id: info.id.clone(),
        switch_to_main: false,
    };
    assert!(
        h.client
            .call::<WorkspaceWorktreeRecreate>(recreate.clone())
            .await
            .is_err()
    );
    for action in [
        WorktreePrepareDecision::RollbackDelete,
        WorktreePrepareDecision::Retry,
        WorktreePrepareDecision::IgnoreAndContinue,
    ] {
        assert!(
            h.client
                .call::<WorkspaceWorktreePrepareAction>(WorkspaceWorktreePrepareActionParams {
                    session_id: info.id.clone(),
                    action,
                })
                .await
                .is_err()
        );
    }
    h.client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "echo ready".into(),
                exclude_from_context: true,
            },
        })
        .await
        .unwrap();
    let fork = h
        .client
        .call::<SessionFork>(SessionForkParams {
            session_id: info.id.clone(),
            entry_id: None,
            title: None,
        })
        .await
        .unwrap();
    let clean = h
        .client
        .call::<WorkspaceWorktreeClean>(WorkspaceWorktreeCleanParams {
            session_id: info.id.clone(),
            force: false,
            delete_unmerged_branch: false,
            preserve_branch: false,
        })
        .await
        .unwrap();
    assert_eq!(clean.shared_remaining, 1);
    let restored = h
        .client
        .call::<WorkspaceWorktreeRecreate>(recreate)
        .await
        .unwrap();
    assert_eq!(restored.session.cwd, fork.session.cwd);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "不可覆盖");
}

#[tokio::test]
async fn cleanup_requires_proven_clean_state_and_correct_scope() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let wt = Path::new(&info.cwd);
    let clean = WorkspaceWorktreeCleanParams {
        session_id: info.id.clone(),
        force: false,
        delete_unmerged_branch: false,
        preserve_branch: false,
    };
    let foreign = tempfile::tempdir().unwrap();
    let list = h
        .client
        .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
            cwd: Some(foreign.path().to_string_lossy().into_owned()),
            all_repos: false,
        })
        .await;
    assert!(list.is_err() || list.unwrap().worktrees.is_empty());
    git(&repo, &["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(wt.join("new.txt"), "未跟踪").unwrap();
    assert!(
        h.client
            .call::<WorkspaceWorktreeClean>(clean.clone())
            .await
            .is_err()
    );
    std::fs::remove_file(wt.join("new.txt")).unwrap();
    git(&repo, &["worktree", "lock", &info.cwd]);
    assert!(
        h.client
            .call::<WorkspaceWorktreeClean>(clean.clone())
            .await
            .is_err()
    );
    git(&repo, &["worktree", "unlock", &info.cwd]);
    std::fs::write(wt.join(".env"), "只存在于此工作树的配置").unwrap();
    assert!(
        h.client
            .call::<WorkspaceWorktreeClean>(clean.clone())
            .await
            .is_err()
    );
    std::fs::rename(&repo, h.root.path().join("moved")).unwrap();
    assert!(
        h.client
            .call::<WorkspaceWorktreeClean>(clean)
            .await
            .is_err()
    );
    assert!(wt.join(".env").exists());
}

#[tokio::test]
async fn merged_worktree_is_reclaimed_without_waiting_for_age_or_history_deletion() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let wt = Path::new(&info.cwd);
    let meta = info.worktree.as_ref().unwrap();
    h.client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "echo saved".into(),
                exclude_from_context: true,
            },
        })
        .await
        .unwrap();
    std::fs::write(wt.join("feature.rs"), "// 已完工").unwrap();
    git(wt, &["add", "feature.rs"]);
    git(wt, &["commit", "-m", "新增功能"]);
    git(&repo, &["merge", "--ff-only", &meta.branch]);
    let params = WorkspaceWorktreeGcParams {
        cwd: Some(meta.repo_root.clone()),
        ..Default::default()
    };
    assert!(
        h.client
            .call::<WorkspaceWorktreeGc>(params.clone())
            .await
            .unwrap()
            .removed_ids
            .is_empty()
    );
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: info.id.clone(),
        })
        .await
        .unwrap();
    h.client.call::<WorkspaceWorktreeGc>(params).await.unwrap();
    if wt.exists() {
        let state = h
            .client
            .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
                cwd: None,
                all_repos: true,
            })
            .await
            .unwrap();
        panic!("合并后未回收：{:?}", state.worktrees);
    }
    assert!(repo.join("target").is_dir());
    let history = h
        .client
        .call::<SessionLoad>(SessionLoadParams {
            session_id: info.id,
            max_entries: None,
            omit_auxiliary: false,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        history.session.worktree.unwrap().status,
        SessionWorktreeStatus::Cleaned
    );
    assert!(!history.entries.is_empty());
}

#[tokio::test]
async fn keep_preview_and_preserve_branch_are_distinct() {
    let h = Harness::new(
        "http://127.0.0.1:9",
        "openai_chat",
        "[worktree]\nauto_gc_enabled=false\nwarn_max_disk_mib=1",
    )
    .await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let meta = info.worktree.as_ref().unwrap();
    let wt = Path::new(&info.cwd);
    h.client
        .call::<SessionDelete>(SessionDeleteParams {
            session_id: info.id,
            worktree_action: WorktreeDeleteAction::Keep,
        })
        .await
        .unwrap();
    let gc = WorkspaceWorktreeGcParams {
        all_repos: true,
        include_unexpired_clean: true,
        ..Default::default()
    };
    assert!(
        h.client
            .call::<WorkspaceWorktreeGc>(gc.clone())
            .await
            .unwrap()
            .removed_ids
            .is_empty()
    );
    let action = WorkspaceWorktreeRemoveParams {
        repo_root: meta.repo_root.clone(),
        worktree_id: meta.id.clone(),
        force: false,
        delete_unmerged_branch: false,
        preserve_branch: false,
        keep: Some(false),
    };
    h.client
        .call::<WorkspaceWorktreeRemove>(action.clone())
        .await
        .unwrap();
    let preview = h
        .client
        .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
            dry_run: true,
            ..gc.clone()
        })
        .await
        .unwrap();
    assert_eq!(preview.removed_ids, [meta.id.clone()]);
    assert!(wt.exists());
    std::fs::write(wt.join("data"), vec![1u8; 1_048_576]).unwrap();
    let release = WorkspaceWorktreeRemoveParams {
        keep: None,
        preserve_branch: true,
        ..action
    };
    assert!(
        h.client
            .call::<WorkspaceWorktreeRemove>(release.clone())
            .await
            .is_err()
    );
    let list = h
        .client
        .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
            all_repos: true,
            cwd: None,
        })
        .await
        .unwrap();
    assert!(list.warnings.disk_exceeded);
    assert_eq!(list.warnings.cleanable_count, 0);
    git(wt, &["add", "data"]);
    git(wt, &["commit", "-m", "本地成果"]);
    let sha = git(wt, &["rev-parse", "HEAD"]);
    assert!(
        h.client
            .call::<WorkspaceWorktreeGc>(gc)
            .await
            .unwrap()
            .removed_ids
            .is_empty()
    );
    let outcome = h
        .client
        .call::<WorkspaceWorktreeRemove>(release)
        .await
        .unwrap();
    assert!(outcome.removed_dir && !outcome.removed_branch);
    assert_eq!(git(&repo, &["rev-parse", &meta.branch]), sha);
}

#[tokio::test]
async fn failed_cleanup_is_tracked_and_retried_without_session_or_marker() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let wt = Path::new(&info.cwd);
    git(&repo, &["worktree", "lock", &info.cwd]);
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: info.id,
        })
        .await
        .unwrap();
    let list = h
        .client
        .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
            cwd: None,
            all_repos: true,
        })
        .await
        .unwrap();
    assert!(list.worktrees[0].cleanup_error.is_some());
    assert!(!list.worktrees[0].auto_clean_eligible);
    git(&repo, &["worktree", "unlock", &info.cwd]);
    let result = h
        .client
        .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
            all_repos: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(result.removed_ids, [info.worktree.unwrap().id]);
    assert!(!wt.exists());
}

#[tokio::test]
async fn empty_session_shutdown_respects_policy_and_keeps_main_target() {
    for enabled in [false, true] {
        let h = Harness::new(
            "http://127.0.0.1:9",
            "openai_chat",
            &format!("[worktree]\nauto_gc_enabled={enabled}"),
        )
        .await;
        let repo = h.root.path().join("work");
        init_rust_repo(&repo);
        let info = managed_session(&h, &repo).await;
        h.core.shutdown().await;
        assert_eq!(Path::new(&info.cwd).exists(), !enabled);
        assert!(repo.join("target").exists());
    }
}

async fn peer(h: &Harness) -> Harness {
    let root = h.root.path();
    let core = moc_core::Core::new(moc_core::CoreConfig {
        home: root.join("home"),
        cwd: root.join("work"),
        user_home: Some(root.join("userhome")),
        overlays: vec![],
        session_dir: Some(root.join("sessions")),
        client: moc_llm::Client::new(),
        ptc_worker: None,
    })
    .unwrap();
    Harness::build_for(tempfile::tempdir().unwrap(), core, "test-peer").await
}

#[tokio::test]
async fn foreign_lease_protects_empty_and_persisted_sessions() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let other = peer(&h).await;
    let gc = WorkspaceWorktreeGcParams {
        all_repos: true,
        include_unexpired_clean: true,
        ..Default::default()
    };
    assert!(
        other
            .client
            .call::<WorkspaceWorktreeGc>(gc.clone())
            .await
            .unwrap()
            .removed_ids
            .is_empty()
    );
    assert!(Path::new(&info.cwd).exists());
    h.client
        .call::<SessionBash>(BashParams {
            session_id: info.id.clone(),
            command: BashCommand {
                command: "echo persisted".into(),
                exclude_from_context: true,
            },
        })
        .await
        .unwrap();
    let error = other
        .client
        .call::<SessionLoad>(SessionLoadParams {
            session_id: info.id.clone(),
            max_entries: None,
            omit_auxiliary: false,
            read_only: true,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.code(),
        Some(moc_protocol::RpcErrorCode::SessionLocked.code())
    );
    let list = other
        .client
        .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
            cwd: None,
            all_repos: true,
        })
        .await
        .unwrap();
    assert!(list.worktrees[0].sessions[0].locked);
    assert!(
        other
            .client
            .call::<WorkspaceWorktreeGc>(gc.clone())
            .await
            .unwrap()
            .removed_ids
            .is_empty()
    );
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: info.id,
        })
        .await
        .unwrap();
    assert_eq!(
        other
            .client
            .call::<WorkspaceWorktreeGc>(gc)
            .await
            .unwrap()
            .removed_ids,
        [info.worktree.unwrap().id]
    );
    assert!(!Path::new(&info.cwd).exists());
}

#[tokio::test]
async fn recovery_and_cache_collection_survive_crash_and_root_change() {
    let h = Harness::new(
        "http://127.0.0.1:9",
        "openai_chat",
        "[worktree]\ncargo_target='shared_pool'\nauto_gc_grace_hours=0",
    )
    .await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let tree = Path::new(&info.cwd);
    let pool = tree.parent().unwrap().join(".shared-target");
    std::fs::write(pool.join("cache"), "temporary").unwrap();
    git(&repo, &["worktree", "lock", &info.cwd]);
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: info.id,
        })
        .await
        .unwrap();
    assert!(pool.exists());
    let config = h.root.path().join("home/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let root = h.root.path().join("elsewhere");
    std::fs::write(&config, format!("{text}\nbase_dir='{}'\n", root.display())).unwrap();
    git(&repo, &["worktree", "unlock", &info.cwd]);
    let _other = peer(&h).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while tree.exists() || pool.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("重启后应继续回收旧根目录的工作树和独立池");
    assert!(repo.join("target").exists());
}

#[tokio::test]
async fn patch_equivalent_merge_releases_only_the_directory() {
    let h = Harness::new("http://127.0.0.1:9", "openai_chat", "").await;
    let repo = h.root.path().join("work");
    init_rust_repo(&repo);
    let info = managed_session(&h, &repo).await;
    let tree = Path::new(&info.cwd);
    std::fs::write(tree.join("feature"), "feature").unwrap();
    git(tree, &["add", "feature"]);
    git(tree, &["commit", "-m", "功能"]);
    let sha = git(tree, &["rev-parse", "HEAD"]);
    git(&repo, &["commit", "--allow-empty", "-m", "独立提交"]);
    git(&repo, &["cherry-pick", &sha]);
    h.client
        .call::<SessionUnload>(SessionUnloadParams {
            session_id: info.id,
        })
        .await
        .unwrap();
    assert!(!tree.exists());
    assert_eq!(
        git(&repo, &["rev-parse", &info.worktree.unwrap().branch]),
        sha
    );
}
