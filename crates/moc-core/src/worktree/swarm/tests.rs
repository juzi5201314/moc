use super::*;
use crate::worktree::turbo::checked;

pub(super) async fn project() -> (tempfile::TempDir, ResolvedConfig) {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("source");
    fs::create_dir(&cwd).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.org"],
    ] {
        checked(&cwd, args).await.unwrap();
    }
    fs::write(cwd.join("a"), "one\ntwo\nthree\n").unwrap();
    fs::write(cwd.join(".gitignore"), "private\n").unwrap();
    checked(&cwd, &["add", "."]).await.unwrap();
    checked(&cwd, &["commit", "-qm", "initial"]).await.unwrap();
    let cfg = ResolvedConfig::load(&crate::CoreConfig {
        home: temp.path().join("home"),
        cwd,
        ..Default::default()
    })
    .unwrap();
    (temp, cfg)
}

pub(super) fn request(task: &str, branch: bool) -> Binding {
    Binding::new(
        "ses_root",
        "swarm_test",
        task,
        branch.then(|| "HEAD".into()),
    )
}

#[tokio::test]
async fn dirty_copy_ignores_secrets_and_releases_only_known_files() {
    let (_temp, cfg) = project().await;
    let main = &cfg.cwd;
    let before = checked(main, &["worktree", "list", "--porcelain"])
        .await
        .unwrap();
    fs::write(main.join("a"), "staged").unwrap();
    checked(main, &["add", "a"]).await.unwrap();
    let index = fs::read(main.join(".git/index")).unwrap();
    fs::write(main.join("a"), "unstaged").unwrap();
    fs::write(main.join("extra"), "mine").unwrap();
    fs::write(main.join(".env"), "secret").unwrap();
    let a = request("a", false);
    let b = request("b", false);
    let (a1, b1) = tokio::join!(prepare(&cfg, &a, None), prepare(&cfg, &b, None));
    let (first, other) = (a1.unwrap(), b1.unwrap());
    assert_eq!(prepare(&cfg, &a, None).await.unwrap().path, first.path);
    assert_ne!(first.path, other.path);
    assert_eq!(fs::read(first.path.join("a")).unwrap(), b"unstaged");
    assert_eq!(fs::read(first.path.join("extra")).unwrap(), b"mine");
    assert!(!first.path.join(".env").exists());
    fs::write(other.path.join("private"), "unrecognized").unwrap();
    close(&cfg.home, &a).await.unwrap();
    close(&cfg.home, &b).await.unwrap();
    assert!(!first.path.exists() && !data(&cfg.home, &a.id).exists());
    assert!(other.path.join("private").exists());
    let row = Registration::load(&cfg.home, &b.id).unwrap();
    assert_eq!(owner(&row).unwrap().phase, Phase::Leftover);
    let stamp = preview(&row).await.unwrap();
    fs::write(other.path.join("private"), "new edit").unwrap();
    assert!(discard(&cfg.home, &b, &stamp, || true).await.is_err());
    assert!(other.path.exists());
    let current = preview(&row).await.unwrap();
    assert!(discard(&cfg.home, &b, &current, || false).await.is_err());
    discard(&cfg.home, &b, &current, || true).await.unwrap();
    assert!(Registration::all(&cfg.home).unwrap().is_empty());
    assert_eq!(
        checked(main, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
        before
    );
    assert_eq!(fs::read(main.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(main.join("a")).unwrap(), b"unstaged");
    assert!(prepare(&cfg, &a, None).await.is_err());
}

#[tokio::test]
async fn branch_cleanup_never_discards_commits_or_runs_hooks() {
    let (_temp, cfg) = project().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = cfg.cwd.join(".git/hooks/post-checkout");
        fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}'\n", cfg.cwd.join("marker").display()),
        )
        .unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let before = checked(&cfg.cwd, &["branch", "--list"]).await.unwrap();
    let first = request("first", true);
    let tree = prepare(&cfg, &first, None).await.unwrap();
    close(&cfg.home, &first).await.unwrap();
    assert!(!tree.path.exists());
    assert_eq!(
        checked(&cfg.cwd, &["branch", "--list"]).await.unwrap(),
        before
    );
    let next = request("next", true);
    let tree = prepare(&cfg, &next, None).await.unwrap();
    fs::write(tree.path.join("a"), "committed").unwrap();
    checked(&tree.path, &["commit", "-qam", "work"])
        .await
        .unwrap();
    let head = checked(&tree.path, &["rev-parse", "HEAD"]).await.unwrap();
    close(&cfg.home, &next).await.unwrap();
    assert!(!tree.path.exists());
    assert_eq!(
        checked(&cfg.cwd, &["rev-parse", &tree.manifest.branch])
            .await
            .unwrap(),
        head
    );
    assert!(!cfg.cwd.join("marker").exists());
}

#[tokio::test]
async fn interrupted_removal_requires_the_original_directory_and_unchanged_subset() {
    let (_temp, cfg) = project().await;
    let before = checked(&cfg.cwd, &["worktree", "list", "--porcelain"])
        .await
        .unwrap();
    for missing_git in [false, true] {
        let task = request("partial", false);
        let mut row = prepare(&cfg, &task, None).await.unwrap();
        let dir = data(&cfg.home, &task.id);
        let gitdir = owner(&row).unwrap().gitdir.clone();
        let lock = RepoGuard::acquire(&cfg.home, row.repo()).await.unwrap();
        persist(
            &dir.join("remove.json"),
            &evidence::Manifest::read(&row).await.unwrap(),
        )
        .unwrap();
        row.removing = true;
        change(&mut row).unwrap().phase = Phase::Removing;
        row.save(&cfg.home, &lock).unwrap();
        drop(lock);
        if missing_git {
            fs::remove_dir_all(&gitdir).unwrap();
            fs::remove_file(row.path.join("a")).unwrap();
            let moved = row.path.with_extension("original");
            fs::rename(&row.path, &moved).unwrap();
            fs::create_dir(&row.path).unwrap();
            assert!(close(&cfg.home, &task).await.is_err());
            fs::remove_dir(&row.path).unwrap();
            fs::rename(moved, &row.path).unwrap();
            fs::write(row.path.join("unknown"), "added").unwrap();
            assert!(close(&cfg.home, &task).await.is_err());
            assert!(row.path.join(".gitignore").exists());
            fs::remove_file(row.path.join("unknown")).unwrap();
        } else {
            fs::remove_dir_all(&row.path).unwrap();
            fs::write(gitdir.join("locked"), "external").unwrap();
            assert!(close(&cfg.home, &task).await.is_err());
            fs::remove_file(gitdir.join("locked")).unwrap();
        }
        close(&cfg.home, &task).await.unwrap();
        close(&cfg.home, &task).await.unwrap();
        assert!(!dir.exists() && !gitdir.exists() && !row.path.exists());
        assert!(task.retired(&cfg.home).unwrap());
    }
    assert!(Registration::all(&cfg.home).unwrap().is_empty());
    assert_eq!(
        checked(&cfg.cwd, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn branch_creation_interrupted_before_symbolic_head_reuses_its_intent() {
    let (_temp, cfg) = project().await;
    for lost in [false, true] {
        let task = request("interrupted", true);
        let mut row = prepare(&cfg, &task, None).await.unwrap();
        let gitdir = owner(&row).unwrap().gitdir.clone();
        let guard = RepoGuard::acquire(&cfg.home, row.repo()).await.unwrap();
        change(&mut row).unwrap().phase = Phase::Creating;
        row.save(&cfg.home, &guard).unwrap();
        fs::write(gitdir.join("HEAD"), format!("{}\n", row.start_oid)).unwrap();
        if lost {
            fs::remove_dir_all(&row.path).unwrap();
        }
        drop(guard);
        close(&cfg.home, &task).await.unwrap();
        assert!(!gitdir.exists() && !row.path.exists());
        assert_eq!(
            git(
                &cfg.cwd,
                &[
                    "show-ref",
                    "--quiet",
                    "--verify",
                    &format!("refs/heads/{}", row.manifest.branch)
                ]
            )
            .await
            .unwrap()
            .code,
            Some(1)
        );
        assert!(prepare(&cfg, &task, None).await.is_err());
    }
}

#[tokio::test]
async fn scoped_tasks_protect_the_managed_source_and_reject_replaced_caches() {
    use crate::worktree::git_ops;
    let (_temp, cfg) = project().await;
    let spec = moc_protocol::SessionNewWorktreeSpec {
        base_branch: None,
        branch: None,
        remote: false,
        carry_dirty: false,
    };
    let guard = RepoGuard::acquire(&cfg.home, &cfg.cwd).await.unwrap();
    let base = git_ops::baseline(&cfg.cwd, &spec).await.unwrap();
    let parent = git_ops::create_at(&guard, &cfg, &spec, None, base)
        .await
        .unwrap();
    drop(guard);
    let before = checked(&cfg.cwd, &["worktree", "list", "--porcelain"])
        .await
        .unwrap();
    let sub = parent.path.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("local"), "from managed parent").unwrap();
    let scoped = ResolvedConfig::load(&crate::CoreConfig {
        home: cfg.home.clone(),
        cwd: sub.clone(),
        ..Default::default()
    })
    .unwrap();
    let a = request("a", false);
    let b = request("b", false);
    let (a1, b1) = tokio::join!(prepare(&scoped, &a, None), prepare(&scoped, &b, None));
    let (first, second) = (a1.unwrap(), b1.unwrap());
    assert_eq!(owner(&first).unwrap().repo.root, parent.path);
    assert_eq!(
        fs::read(first.path.join("sub/local")).unwrap(),
        b"from managed parent"
    );
    assert!(check_unowned(&cfg.home, &parent).is_err());
    assert!(check_unowned(&cfg.home, &second).is_err());
    close(&cfg.home, &a).await.unwrap();
    assert!(check_unowned(&cfg.home, &parent).is_err());
    let cache = &second.caches[0];
    let original = cache.with_extension("old");
    fs::rename(cache, &original).unwrap();
    fs::create_dir(cache).unwrap();
    fs::write(cache.join("new"), "replacement").unwrap();
    assert!(close(&cfg.home, &b).await.is_err());
    assert_eq!(fs::read(cache.join("new")).unwrap(), b"replacement");
    fs::remove_file(cache.join("new")).unwrap();
    fs::remove_dir(cache).unwrap();
    fs::rename(original, cache).unwrap();
    let guard = RepoGuard::acquire(&cfg.home, &cfg.cwd).await.unwrap();
    release::settle(&cfg.home, &guard, &mut b.load(&cfg.home).unwrap(), None)
        .await
        .unwrap();
    check_unowned(&cfg.home, &parent).unwrap();
    assert_eq!(
        checked(&cfg.cwd, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
        before
    );
    assert_eq!(fs::read(sub.join("local")).unwrap(), b"from managed parent");
    assert_eq!(Registration::all(&cfg.home).unwrap().len(), 1);
}
