//! 受管 Git Worktree 端到端集成测试：创建、缓存复用、carry_dirty、setup 失败决策、
//! 分叉引用计数、清理保留会话与重建、脏/未合并确认拦截以及零风险 GC 边界。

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
    std::fs::write(repo.join("src/main.rs"), "fn main() { println!(\"dirty\"); }\n").unwrap();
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

    // 1. 创建干净的受管工作树会话并写入一条手动 bash 使其落盘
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

    // 2. 分叉会话共享同一工作树：删除 s1 时目录受引用计数保护不被删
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

    // 3. 清理工作树但保留 fork 会话历史，随后验证阻断执行并可重建
    attach_control(&h.client, &forked.session.id).await;
    let cleaned = h
        .client
        .call::<WorkspaceWorktreeClean>(WorkspaceWorktreeCleanParams {
            session_id: forked.session.id.clone(),
            force: false,
            delete_unmerged_branch: false,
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

    // 4. 在重建的工作树里产生未合并提交并写脏文件：默认删除触发 worktree_delete_confirm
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

    // 5. 选择 Keep 删除会话后，该脏/未合并工作树变为孤儿；零风险 GC 绝不能删它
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
        "零风险 GC 绝不可删除脏或未合并的工作树"
    );
    assert!(new_wt_dir.is_dir());

    // 6. 显式 force 移除目录但保留未合并分支
    let removed = h
        .client
        .call::<WorkspaceWorktreeRemove>(WorkspaceWorktreeRemoveParams {
            repo_root: rec_wt.repo_root.clone(),
            worktree_id: rec_wt.id.clone(),
            force: true,
            delete_unmerged_branch: false,
        })
        .await
        .expect("force remove 应成功");
    assert!(removed.removed_dir);
    assert!(!removed.removed_branch, "未勾选强制删分支时应保留未合并分支");
    assert!(!new_wt_dir.exists());
    let branches = git(&repo, &["branch", "--list", &rec_wt.branch]);
    assert!(
        branches.contains(&rec_wt.branch),
        "未合并分支应仍存在于仓库中"
    );
}
