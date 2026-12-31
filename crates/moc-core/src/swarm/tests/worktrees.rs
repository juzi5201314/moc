use super::*;
use crate::worktree::{registry::Registration, swarm as trees, turbo::checked};
use std::fs;

#[tokio::test]
async fn committed_members_reuse_their_scoped_tree_after_cold_replay() {
    use super::workspace::{Assignment as Space, Stage};
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("project");
    let cwd = repo.join("sub");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    fs::write(home.join("config.toml"), "[models.roles]\ndefault='demo/main:off'\n[providers.demo]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.demo.models.main]\n[swarm]\nmax_worktrees=2\n").unwrap();
    fs::write(cwd.join("a"), "start").unwrap();
    fs::write(repo.join("outside"), "other").unwrap();
    for cmd in [
        &["init", "-q"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.org"],
        &["add", "."],
        &["commit", "-qm", "initial"],
    ] {
        checked(&repo, cmd).await.unwrap();
    }
    // 这里只测试调度和目录能力，不执行沙盒命令或调用模型。
    let mut support = crate::sandbox::SandboxSupport::full_only();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.join(".git/hooks/post-checkout");
        fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}'\n", repo.join("marker").display()),
        )
        .unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    support.modes.push(SessionPermission::WorkspaceOnly);
    support.offline_modes.push(SessionPermission::WorkspaceOnly);
    support
        .loopback_modes
        .push(SessionPermission::WorkspaceOnly);
    let core = crate::Core::new_with_sandbox_support(
        crate::CoreConfig {
            home,
            cwd: cwd.clone(),
            session_dir: Some(tmp.path().join("sessions")),
            ..Default::default()
        },
        support,
    )
    .unwrap();
    let inner = &core.inner;
    let cfg = inner.project_config(&cwd).unwrap();
    let root = inner
        .sessions
        .create(
            &cwd,
            "demo/main:off",
            SessionEngine::Standard,
            SessionPermission::Full,
            None,
            SessionOrigin::root(),
            false,
        )
        .await
        .unwrap()
        .id;
    let record = inner.sessions.get(&root).await.unwrap();
    inner
        .sessions
        .ensure_write_lease(&root, &record, "tui")
        .await
        .unwrap();
    let mut tx = Tx::lock(
        inner,
        &root,
        Some(State::new(&root, "Test".into(), "demo/main:off".into(), 4)),
    )
    .await
    .unwrap();
    let mut draft = assignment("author", None, "main");
    draft.workspace = Some(Space::New {
        id: "work".into(),
        base: None,
    });
    tx.state.add(COORDINATOR, draft, &cfg).unwrap();
    let mut review = assignment("reader", None, "main");
    review.kind = SwarmKind::Review;
    review.workspace = Some(Space::Join { id: "work".into() });
    tx.state.add(COORDINATOR, review, &cfg).unwrap();
    let mut branch = assignment("fix", None, "main");
    branch.workspace = Some(Space::New {
        id: "pr".into(),
        base: Some("HEAD".into()),
    });
    tx.state.add(COORDINATOR, branch, &cfg).unwrap();
    tx.state.view.summary.phase = SwarmPhase::Pending;
    tx.arm(ClientCapabilitySnapshot {
        frontend: "tui".into(),
        ..Default::default()
    });
    tx.launch(Some(false)).await.unwrap();
    assert!(Registration::all(&cfg.home).unwrap().is_empty());
    let main = tx.state.workspaces["work"].binding.clone();
    let pr = tx.state.workspaces["pr"].binding.clone();
    let (first, second) = tokio::join!(
        trees::prepare(&cfg, &main, None),
        trees::prepare(&cfg, &pr, None)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(!first.path.join("outside").exists());
    for task in tx.state.workspaces.values_mut() {
        task.stage = Stage::Active;
    }
    tx.launch(None).await.unwrap();
    tx.store.disarm();
    tx.commit().await.unwrap();
    let mut tx = Tx::open(inner, &root).await.unwrap();
    for (name, readonly) in [("author", false), ("reader", true)] {
        let m = tx.state.member(name).unwrap();
        let id = m.session_id.as_ref().unwrap();
        tx.attach_tree(m, id).await.unwrap();
        let boundary = inner
            .runtime(id)
            .await
            .turbo_boundary
            .read()
            .clone()
            .unwrap();
        assert_eq!(boundary.cwd, first.path.join("sub"));
        assert_eq!(boundary.readonly, readonly);
    }
    fs::write(first.path.join("sub/a"), "worker").unwrap();
    assert_eq!(
        fs::read_to_string(second.path.join("sub/a")).unwrap(),
        "start"
    );
    assert_eq!(fs::read_to_string(cwd.join("a")).unwrap(), "start");
    tx.state.kill_exact(COORDINATOR, "author").unwrap();
    tx.state.view.summary.paused = true;
    tx.commit().await.unwrap();
    inner.runtimes.lock().await.remove(&root);
    super::reconcile::maintain(inner).await;
    assert!(trees::transfer::guard_history(inner, &root).await.is_err());
    let mut tx = Tx::open(inner, &root).await.unwrap();
    let reader = tx.state.member("reader").unwrap();
    tx.attach_tree(reader, reader.session_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(main.load(&cfg.home).unwrap().path, first.path);
    assert_eq!(
        fs::read_to_string(first.path.join("sub/a")).unwrap(),
        "worker"
    );
    let ctx = test_tool_ctx(&core, &root, &cfg, "tui", "commit-test", false).await;
    let mut batch = trees::batch::Batch::compose(&cfg, vec![main.clone()])
        .await
        .unwrap();
    let baseline = checked(&repo, &["worktree", "list", "--porcelain"])
        .await
        .unwrap();
    let error = batch.verify(&ctx, &["true".into()]).await.unwrap_err();
    assert!(error.to_string().contains("退出状态"), "{error}");
    assert!(batch.commit(&ctx).await.is_err());
    assert_eq!(
        checked(&repo, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
        baseline
    );
    assert_eq!(Registration::all(&cfg.home).unwrap().len(), 2);
    assert!(!repo.join("marker").exists());
    fs::write(second.path.join("sub/a"), "fix").unwrap();
    let proposed = trees::branch::Commit::preview(&cfg, &pr, &["a".into()], "fix".into())
        .await
        .unwrap();
    fs::write(second.path.join("sub/a"), "changed").unwrap();
    assert!(proposed.apply(&ctx).await.is_err());
    let confirmed = trees::branch::Commit::preview(&cfg, &pr, &["a".into()], "fix".into())
        .await
        .unwrap();
    let (name, oid) = confirmed.apply(&ctx).await.unwrap();
    tx.state.view.summary.phase = SwarmPhase::Off;
    tx.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if Tx::open(inner, &root)
                .await
                .unwrap()
                .state
                .workspaces
                .values()
                .all(|t| t.stage == Stage::Closed)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!second.path.exists());
    assert_eq!(checked(&repo, &["rev-parse", &name]).await.unwrap(), oid);
    assert!(trees::leftover::available(&cfg.home, &root));
    assert_eq!(
        trees::owner(&main.load(&cfg.home).unwrap()).unwrap().phase,
        trees::Phase::Leftover
    );
    assert_eq!(fs::read_to_string(cwd.join("a")).unwrap(), "start");
    trees::transfer::guard_history(inner, &root).await.unwrap();
}
