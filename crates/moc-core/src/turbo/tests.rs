use super::delivery::Journal;
use super::snapshot::{Store, delta};
use crate::worktree::turbo::Repo;
use std::{fs, path::Path};

async fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
    let out =
        crate::worktree::git_ops::run_git_bytes(repo, args, std::time::Duration::from_secs(5))
            .await
            .unwrap();
    assert!(out.success, "{}", out.stderr);
    out.stdout
}

#[tokio::test]
async fn init_only_for_writes_and_never_commit() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("empty");
    fs::create_dir(&project).unwrap();
    assert!(Repo::open(&project, false).await.is_err());
    assert!(!project.join(".git").exists());
    let repo = Repo::open(&project, true).await.unwrap();
    assert!(repo.initialized && repo.oid.is_none());
    let (a, b) = tokio::join!(
        repo.create(root.path(), root.path(), "a"),
        repo.create(root.path(), root.path(), "b")
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.path, b.path);
    for tree in [a, b] {
        tree.remove(root.path(), &repo).await.unwrap();
    }
    assert!(!project.join(".git/index").exists());
    assert!(Repo::open(&project, false).await.unwrap().oid.is_none());
}

#[tokio::test]
async fn dirty_checkout_isolation_merge_and_crash_recovery() {
    let root = tempfile::tempdir().unwrap();
    let main = root.path().join("main");
    fs::create_dir(&main).unwrap();
    git(&main, &["init"]).await;
    fs::write(main.join("queue.rs"), "original").unwrap();
    git(&main, &["add", "."]).await;
    git(
        &main,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    )
    .await;
    let project = root.path().join("linked");
    git(
        &main,
        &["worktree", "add", "--detach", project.to_str().unwrap()],
    )
    .await;
    let repo = Repo::open(&project, true).await.unwrap();
    let file = project.join("queue.rs");
    fs::write(&file, "staged").unwrap();
    git(&project, &["add", "."]).await;
    let index = git(&project, &["ls-files", "-s"]).await;
    fs::write(&file, "before\n2\n3\n4\n5\n").unwrap();
    fs::write(project.join("extra"), "untracked").unwrap();
    let store = Store::new(root.path()).unwrap();
    let base = store.capture(&project, None).await.unwrap();
    let mut choices = Vec::new();
    for id in ["A", "B"] {
        let tree = repo.create(root.path(), root.path(), id).await.unwrap();
        store.materialize(&base, &tree.path).unwrap();
        assert_eq!(fs::read(tree.path.join("extra")).unwrap(), b"untracked");
        fs::write(tree.path.join("queue.rs"), format!("{id}\n2\n3\n4\n5\n")).unwrap();
        let image = store.capture(&tree.path, Some(&base)).await.unwrap();
        choices.push(delta(&base, &image));
        tree.remove(root.path(), &repo).await.unwrap();
    }
    fs::write(&file, "user\n2\n3\n4\n5\n").unwrap();
    let mut current = store.capture(&project, None).await.unwrap();
    assert!(store.apply(&mut current, &choices[0]).await.is_err());
    assert_eq!(fs::read(&file).unwrap(), b"user\n2\n3\n4\n5\n");
    fs::write(&file, "before\n2\n3\n4\nuser\n").unwrap();
    let current = store.capture(&project, None).await.unwrap();
    let mut final_image = current.clone();
    store.apply(&mut final_image, &choices[1]).await.unwrap();
    let mut journal = Journal::new(delta(&current, &final_image));
    // 已经验收完才收到进度询问；用户在恢复交付前修改了补丁之外的依赖。
    fs::write(project.join("extra"), "new dependency").unwrap();
    assert!(journal.prepare(&store, &repo, &current).await.is_err());
    assert!(!store.dir.join("delivery.json").exists());
    assert_eq!(fs::read(&file).unwrap(), b"before\n2\n3\n4\nuser\n");
    fs::write(project.join("extra"), "untracked").unwrap();
    journal.prepare(&store, &repo, &current).await.unwrap();
    journal.write(&store, &repo).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"B\n2\n3\n4\nuser\n");
    assert!(!Journal::recover(&store, &repo).unwrap());
    assert_eq!(fs::read(&file).unwrap(), b"before\n2\n3\n4\nuser\n");
    journal.prepare(&store, &repo, &current).await.unwrap();
    journal.write(&store, &repo).unwrap();
    journal.finish(&store).unwrap();
    assert!(Journal::recover(&store, &repo).unwrap());
    assert_eq!(fs::read(&file).unwrap(), b"B\n2\n3\n4\nuser\n");
    assert_eq!(index, git(&project, &["ls-files", "-s"]).await);
    assert_eq!(fs::read(main.join("queue.rs")).unwrap(), b"original");
}
