//! 按已提交的任务预留创建检出。先登记，再创建 Git 对象；只有 Ready 可以绑定。
use super::*;
use crate::turbo::snapshot::Blob;
use crate::worktree::{WorktreeManifest, git_ops, turbo, worktree_path_for};

pub(crate) async fn prepare(
    cfg: &ResolvedConfig,
    task: &Binding,
    merged: Option<(&Store, &Image)>,
) -> Result<Registration> {
    let repo = Repo::open(&cfg.cwd, false).await?;
    let guard = RepoGuard::acquire(&cfg.home, &repo.main).await?;
    if task.retired(&cfg.home)? || task.verification != merged.is_some() || repo.oid.is_none() {
        return Err(invalid());
    }
    match task.load(&cfg.home) {
        Ok(row) if matches!(owner(&row)?.phase, Phase::Ready | Phase::Active) => {
            boundary(cfg, &row, true)?;
            return Ok(row);
        }
        Err(CoreError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => (),
        _ => return Err(invalid()),
    }
    if task.verification
        && Registration::all(&cfg.home)?.iter().any(|r| {
            r.swarm.as_ref().is_some_and(|o| {
                o.binding.root == task.root
                    && o.binding.swarm == task.swarm
                    && o.binding.verification
                    && o.phase != Phase::Leftover
            })
        })
    {
        return Err(CoreError::Session(
            "上一次验收树尚未回收，请先在工作树面板重新核对".into(),
        ));
    }
    repo.recheck().await?;
    if repo.main.join(".git").canonicalize()? != repo.main.join(".git") {
        return Err(invalid());
    }
    let spec = moc_protocol::SessionNewWorktreeSpec {
        base_branch: task.base.clone(),
        remote: false,
        branch: None,
        carry_dirty: false,
    };
    let (base_branch, base_ref, start_oid) = git_ops::baseline(&repo.root, &spec).await?;
    let branch = if task.base.is_some() {
        format!("moc/swarm-{}", &task.id[3..])
    } else {
        String::new()
    };
    let dest = worktree_path_for(&cfg.worktree_dir, &repo.main, &task.id);
    let parent = dest.parent().ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    let path = parent.canonicalize()?.join(&task.id);
    let gitdir = repo.main.join(".git/worktrees").join(&task.id);
    let dir = data(&cfg.home, &task.id);
    if path.starts_with(&repo.root) || dir.starts_with(&repo.root) || parent.is_symlink()
        || [&path, &gitdir, &dir].iter().any(|p| !matches!(fs::symlink_metadata(p), Err(e) if e.kind()==std::io::ErrorKind::NotFound)) {
        return Err(invalid());
    }
    let scope = cfg
        .cwd
        .strip_prefix(&repo.root)
        .map_err(|_| invalid())?
        .to_owned();
    let mut row = Registration {
        manifest: WorktreeManifest {
            id: task.id.clone(),
            repo_root: repo.main.to_str().ok_or_else(invalid)?.into(),
            branch,
            base_branch,
            created_at_ms: crate::session::store::now_ms(),
            auto_branch: task.base.is_some(),
        },
        path,
        base_ref,
        start_oid,
        creator_lock: None,
        keep: false,
        removing: false,
        error: None,
        merged_pr_head: None,
        caches: vec![dir.join("cache")],
        swarm: Some(Ownership {
            binding: task.clone(),
            phase: Phase::Creating,
            scope,
            gitdir,
            batch_key: None,
            identity: None,
            index: String::new(),
            source_index: index(&repo.root).await?,
            repo,
            storage: None,
            checks: Vec::new(),
            evidence: None,
            ref_intent: false,
            delivery: None,
            transferred: false,
            transferring: false,
            transfer_log: None,
            sessions: Vec::new(),
        }),
    };
    row.save(&cfg.home, &guard)?;
    if let Err(e) = populate(cfg, &mut row, &guard, merged).await {
        row.error = Some(e.to_string());
        row.save(&cfg.home, &guard)?;
        release::settle(&cfg.home, &guard, &mut row, None).await?;
        return Err(e);
    }
    Ok(row)
}

async fn populate(
    cfg: &ResolvedConfig,
    row: &mut Registration,
    guard: &RepoGuard,
    merged: Option<(&Store, &Image)>,
) -> Result<()> {
    let dir = data(&cfg.home, &row.manifest.id);
    Store::new(&dir)?;
    fs::create_dir(dir.join("cache"))?;
    change(row)?.storage = Some(evidence::Storage::read(&dir)?);
    row.save(&cfg.home, guard)?;
    let objects = store(cfg, row)?;
    let o = owner(row)?;
    let image = if let Some((src, image)) = merged {
        let src = src.clone();
        let dest = objects.clone();
        let image = image.clone();
        tokio::task::spawn_blocking(move || {
            copy_blobs(&src, &dest, &image)?;
            Ok::<_, CoreError>(image)
        })
        .await
        .map_err(|_| invalid())??
    } else if o.binding.base.is_some() {
        committed(&o.repo.root, &row.start_oid, &objects).await?
    } else {
        objects.capture(&o.repo.root, None).await?
    };
    persist(&dir.join("start.json"), &image)?;
    o.repo.recheck().await?;
    if index(&o.repo.root).await? != o.source_index {
        return Err(invalid());
    }
    turbo::detached(&o.repo.root, &row.path, &row.start_oid).await?;
    if row.verify()? != o.gitdir {
        return Err(invalid());
    }
    change(row)?.identity = Some(evidence::Identity::read(row)?);
    change(row)?.index = index(&row.path).await?;
    row.save(&cfg.home, guard)?;
    let path = row.path.clone();
    tokio::task::spawn_blocking(move || objects.materialize(&image, &path))
        .await
        .map_err(|_| invalid())??;
    let cwd = row.path.join(&owner(row)?.scope);
    fs::create_dir_all(&cwd)?;
    if cwd.canonicalize()? != cwd {
        return Err(invalid());
    }
    if owner(row)?.binding.verification {
        let cloned = turbo::copy_dependencies(
            &cfg.cwd,
            &cwd,
            &cfg.sandbox.deny_read_paths,
            |source, dest| {
                if !turbo::dependency_contents(source, true) {
                    return Ok(false);
                }
                super::super::reflink::cow_clone_path(source, dest)
            },
        )
        .await?;
        if !cloned.is_empty() {
            let root = row.path.clone();
            let scope = owner(row)?.scope.clone();
            let deps =
                tokio::task::spawn_blocking(move || evidence::dependencies(&root, &scope, &cloned))
                    .await
                    .map_err(|_| invalid())??;
            persist(&dir.join("dependencies.json"), &deps)?;
        }
    }
    if !row.manifest.branch.is_empty() {
        let reference = format!("refs/heads/{}", row.manifest.branch);
        checked(row.repo(), &["check-ref-format", &reference]).await?;
        if git(row.repo(), &["show-ref", "--verify", "--quiet", &reference])
            .await?
            .code
            != Some(1)
        {
            return Err(invalid());
        }
        change(row)?.ref_intent = true;
        row.save(&cfg.home, guard)?;
        let marker = format!("moc-swarm:{}", row.manifest.id);
        checked(
            row.repo(),
            &[
                "update-ref",
                "--create-reflog",
                "--no-deref",
                "-m",
                &marker,
                &reference,
                &row.start_oid,
                "",
            ],
        )
        .await?;
        checked(&row.path, &["symbolic-ref", "HEAD", &reference]).await?;
    }
    boundary(cfg, row, false)?;
    change(row)?.phase = Phase::Ready;
    row.save(&cfg.home, guard)
}

pub(super) fn copy_blobs(src: &Store, dest: &Store, image: &Image) -> Result<()> {
    for b in image.values() {
        if dest.put(&src.bytes(b)?, None)? != b.hash {
            return Err(invalid());
        }
    }
    Ok(())
}

/// 直接读取提交对象，避免 checkout-index 的 smudge / process 过滤器在宿主执行。
pub(super) async fn committed(root: &Path, oid: &str, store: &Store) -> Result<Image> {
    let entries = checked(root, &["ls-tree", "-rz", "--full-tree", oid]).await?;
    let mut files = Vec::new();
    let mut bytes = Vec::new();
    for entry in entries.split_terminator('\0') {
        let (info, name) = entry.split_once('\t').ok_or_else(invalid)?;
        if !Path::new(name).starts_with(&store.scope)
            || name.split('/').any(|p| p.eq_ignore_ascii_case(".env"))
        {
            continue;
        }
        if store.denied.iter().any(|p| Path::new(name).starts_with(p)) {
            return Err(invalid());
        }
        let (mode, id) = info.split_once(" blob ").ok_or_else(invalid)?;
        if !matches!(mode, "100644" | "100755" | "120000") {
            return Err(invalid());
        }
        files.push((name, mode, id));
    }
    let mut image = Image::new();
    for chunk in files.chunks(256) {
        bytes.clear();
        for (_, _, id) in chunk {
            bytes.extend_from_slice(id.as_bytes());
            bytes.push(b'\n');
        }
        let out = turbo::git_input(root, &["cat-file", "--batch"], Some(&bytes)).await?;
        if !out.success {
            return Err(invalid());
        }
        let mut input = out.stdout.as_slice();
        for &(name, mode, id) in chunk {
            let end = input.iter().position(|&b| b == b'\n').ok_or_else(invalid)?;
            let len: usize = std::str::from_utf8(&input[..end])
                .ok()
                .and_then(|s| s.strip_prefix(&format!("{id} blob ")))
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?;
            input = &input[end + 1..];
            if input.get(len) != Some(&b'\n') {
                return Err(invalid());
            }
            let link = mode == "120000";
            let perms = if link || !cfg!(unix) {
                0
            } else if mode == "100755" {
                0o755
            } else {
                0o644
            };
            image.insert(
                name.to_owned(),
                Blob {
                    hash: store.put(&input[..len], None)?,
                    mode: perms,
                    link,
                },
            );
            input = &input[len + 1..];
        }
    }
    Ok(image)
}
