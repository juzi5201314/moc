//! 收尾先封存任务，再逐项核销。中断后仅重试已有意图，绝不按闲置时间推断任务结束。
use super::*;
use evidence::Manifest;

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) async fn preview(row: &Registration) -> Result<String> {
    let o = owner(row)?;
    if row.keep {
        return Err(CoreError::Session("已标记保留".into()));
    }
    if row.removing {
        return Err(CoreError::Session("移除尚未完成，请重新核对".into()));
    }
    if o.gitdir.join("locked").try_exists()? {
        return Err(CoreError::Session("Git 工作树已锁定".into()));
    }
    if o.phase != Phase::Leftover || o.transferring {
        return Err(invalid());
    }
    fingerprint(&(
        &o.binding,
        &row.path,
        o.transferred,
        Manifest::read(row).await?,
    ))
}

pub(crate) async fn discard(
    home: &Path,
    task: &Binding,
    stamp: &str,
    authorized: impl FnOnce() -> bool,
) -> Result<()> {
    let initial = task.load(home)?;
    let lock = RepoGuard::acquire(home, initial.repo()).await?;
    let mut row = task.load(home)?;
    if preview(&row).await? != stamp {
        return Err(CoreError::Session("工作树已改变，请重新预览".into()));
    }
    if !authorized() {
        return Err(CoreError::Session("清理授权已失效".into()));
    }
    settle(home, &lock, &mut row, Some(stamp)).await
}

pub(crate) async fn close(home: &Path, task: &Binding) -> Result<()> {
    let initial = match task.load(home) {
        Err(CoreError::Io(e))
            if e.kind() == std::io::ErrorKind::NotFound && task.retired(home)? =>
        {
            return Ok(());
        }
        v => v?,
    };
    let lock = RepoGuard::acquire(home, initial.repo()).await?;
    let mut row = task.load(home)?;
    let o = owner(&row)?;
    if o.phase == Phase::Leftover {
        return Ok(());
    }
    if o.phase == Phase::Checking || o.transferring {
        return Err(invalid());
    }
    settle(home, &lock, &mut row, None).await
}

pub(super) async fn settle(
    home: &Path,
    lock: &RepoGuard,
    row: &mut Registration,
    discard: Option<&str>,
) -> Result<()> {
    if batch::pending(home, row)? {
        return Err(CoreError::Session("仍在核对批次写回，不能回收".into()));
    }
    if !row.removing && owner(row)?.phase != Phase::Creating && discard.is_none() {
        change(row)?.phase = Phase::Closing;
        row.save(home, lock)?;
    }
    let result = release(home, lock, row, discard).await;
    if let Err(err) = &result {
        if !row.removing {
            change(row)?.phase = Phase::Leftover;
        }
        row.error = Some(err.to_string());
        row.save(home, lock)?;
    }
    result
}

async fn safe(home: &Path, row: &Registration, current: &Manifest) -> Result<bool> {
    let o = owner(row)?;
    let dir = data(home, &row.manifest.id);
    if o.binding.base.is_some() && current.head != row.start_oid {
        let tree = checked(&row.path, &["rev-parse", "HEAD^{tree}"]).await?;
        if checked(&row.path, &["write-tree"]).await? != tree {
            return Ok(false);
        }
        let mut objects = Store::open(&dir)?;
        objects.scope = o.scope.clone();
        let committed = checkout::committed(&row.path, &current.head, &objects).await?;
        return Ok(current.matches(&committed, &o.scope, false));
    }
    if current.head != row.start_oid || current.index != o.index {
        return Ok(false);
    }
    let image = expected(&dir, o)?;
    Ok(current.matches(&image, &o.scope, o.phase == Phase::Creating))
}

pub(super) fn expected(dir: &Path, o: &Ownership) -> Result<Image> {
    let name = if o.delivery.is_some() {
        "delivered.json"
    } else {
        "start.json"
    };
    let mut image: Image = load(&dir.join(name))?;
    let deps = dir.join("dependencies.json");
    if o.binding.verification && deps.try_exists()? {
        image.extend(load::<Image>(&deps)?);
    }
    Ok(image)
}

async fn listed(row: &Registration) -> Result<Vec<String>> {
    Ok(
        checked(row.repo(), &["worktree", "list", "--porcelain", "-z"])
            .await?
            .split_terminator('\0')
            .map(str::to_owned)
            .collect(),
    )
}

async fn release(
    home: &Path,
    lock: &RepoGuard,
    row: &mut Registration,
    discard: Option<&str>,
) -> Result<()> {
    let dir = data(home, &row.manifest.id);
    let intent = dir.join("remove.json");
    if let Some(storage) = &owner(row)?.storage
        && present(&dir)?
    {
        storage.verify(&dir, row.removing)?;
    }
    // Git 已经创建检出、但进程尚未来得及写入身份。此时只认空检出和预留的双向指针。
    if owner(row)?.phase == Phase::Creating && owner(row)?.identity.is_none() && present(&row.path)?
    {
        if row.verify()? != owner(row)?.gitdir
            || fs::read_dir(&row.path)?.any(|f| !f.is_ok_and(|e| e.file_name() == ".git"))
        {
            return Err(invalid());
        }
        let identity = evidence::Identity::read(row)?;
        let index = index(&row.path).await?;
        let o = change(row)?;
        o.identity = Some(identity);
        o.index = index;
        row.save(home, lock)?;
    }
    let o = owner(row)?.clone();
    if row.keep
        || row.repo().canonicalize()? != row.repo()
        || o.gitdir != row.repo().join(".git/worktrees").join(&row.manifest.id)
    {
        return Err(invalid());
    }
    if !row.removing && !present(&row.path)? && present(&o.gitdir)? {
        let proof = Manifest::missing_root(row)?;
        let gitdir = o.gitdir.to_str().ok_or_else(invalid)?;
        let path = row.path.to_str().ok_or_else(invalid)?;
        let stage = checked(
            row.repo(),
            &[
                "--git-dir",
                gitdir,
                "--work-tree",
                path,
                "ls-files",
                "-z",
                "-v",
                "--stage",
            ],
        )
        .await?;
        if fingerprint(&stage)? != o.index {
            return Err(CoreError::Session(
                "目录已丢失，保留有变化的任务索引".into(),
            ));
        }
        persist(&intent, &proof)?;
    } else if !row.removing && present(&row.path)? {
        let current = Manifest::read(row).await?;
        if let Some(stamp) = discard {
            if fingerprint(&(&o.binding, &row.path, o.transferred, &current))? != stamp {
                return Err(invalid());
            }
        } else if !safe(home, row, &current).await? {
            row.error = Some("未交付的改动、索引变化或额外文件".into());
            change(row)?.phase = Phase::Leftover;
            row.save(home, lock)?;
            return Ok(());
        }
        // write-tree 可能更新 index 的 cache-tree 扩展，保存最新物理证据前再核对文件和逻辑索引。
        let latest = Manifest::read(row).await?;
        if !current.same_input(&latest) {
            return Err(invalid());
        }
        persist(&intent, &latest)?;
    }
    row.removing = true;
    change(row)?.phase = Phase::Removing;
    row.save(home, lock)?;
    let path = row.path.to_str().ok_or_else(invalid)?;
    let exists = present(&row.path)?;
    let registered = present(&o.gitdir)?;
    if exists || registered {
        let proof: Manifest = load(&intent)?;
        match (exists, registered) {
            (true, true) => {
                if Manifest::read(row).await? != proof {
                    return Err(invalid());
                }
                // 不运行隐式 status 的外部过滤器；已逐项复核原始文件、忽略文件、索引与 HEAD。
                let clean = git(
                    &row.path,
                    &["config", "--name-only", "--get-regexp", "^filter\\."],
                )
                .await?
                .code
                    == Some(1)
                    && checked(
                        &row.path,
                        &["status", "--porcelain", "--untracked-files=all"],
                    )
                    .await?
                    .is_empty();
                if Manifest::read(row).await? != proof {
                    return Err(invalid());
                }
                if clean {
                    checked(row.repo(), &["worktree", "remove", "--", path]).await?;
                } else {
                    checked(row.repo(), &["worktree", "remove", "--force", "--", path]).await?;
                }
            }
            (false, true) => {
                let backlink = fs::read_to_string(o.gitdir.join("gitdir"))?;
                if Path::new(backlink.trim_end()) != row.path.join(".git")
                    || o.gitdir.join("locked").try_exists()?
                {
                    return Err(invalid());
                }
                proof.remaining(row, true)?;
            }
            (true, false) => {
                if listed(row)
                    .await?
                    .iter()
                    .any(|s| s == &format!("worktree {path}"))
                {
                    return Err(invalid());
                }
                proof.remaining(row, false)?;
            }
            _ => unreachable!(),
        }
    }
    if present(&row.path)?
        || present(&o.gitdir)?
        || listed(row)
            .await?
            .iter()
            .any(|s| s == &format!("worktree {path}"))
    {
        return Err(invalid());
    }
    let receipt = o.binding.receipt(home)?;
    if !o.binding.retired(home)? {
        let branch = release_ref(home, row).await?;
        persist(
            &receipt,
            &Receipt {
                binding: o.binding,
                delivery: o.delivery,
                branch,
                checks: o.checks,
                evidence: o.evidence,
            },
        )?;
    }
    if present(&dir)? {
        if !fs::symlink_metadata(&dir)?.is_dir() || dir.canonicalize()? != dir {
            return Err(invalid());
        }
        if let Some(storage) = &o.storage {
            storage.verify(&dir, true)?;
            fs::remove_dir_all(&dir)?;
        } else {
            // 首次记录身份前崩溃时只允许移除空的初始化目录。
            for sub in ["cache", "objects"] {
                let path = dir.join(sub);
                if present(&path)? {
                    fs::remove_dir(path)?;
                }
            }
            fs::remove_dir(&dir)?;
        }
    }
    row.forget(home, lock)
}

async fn release_ref(home: &Path, row: &Registration) -> Result<Option<(String, String)>> {
    let o = owner(row)?;
    if !o.ref_intent {
        return Ok(None);
    }
    let name = &row.manifest.branch;
    let reference = format!("refs/heads/{name}");
    let head = git(row.repo(), &["show-ref", "--verify", "--hash", &reference]).await?;
    if !head.success {
        if git(row.repo(), &["show-ref", "--verify", "--quiet", &reference])
            .await?
            .code
            == Some(1)
        {
            return Ok(None);
        }
        return Err(invalid());
    }
    let oid = String::from_utf8(head.stdout)
        .map_err(|_| invalid())?
        .trim()
        .to_owned();
    if oid != row.start_oid {
        return Ok(Some((name.clone(), oid)));
    }
    let log = checked(
        row.repo(),
        &["reflog", "show", "--format=%H %gs", &reference],
    )
    .await?;
    if log != format!("{} moc-swarm:{}", row.start_oid, row.manifest.id)
        || listed(row)
            .await?
            .iter()
            .any(|s| s == &format!("branch {reference}"))
        || Registration::all(home)?.iter().any(|r| {
            r.repo() == row.repo()
                && r.manifest.id != row.manifest.id
                && (r.manifest.branch == *name || r.base_ref == reference)
        })
    {
        return Err(CoreError::Session(format!(
            "保留分支 {name}：已被占用或无法核实创建记录"
        )));
    }
    checked(
        row.repo(),
        &["update-ref", "--no-deref", "-d", &reference, &row.start_oid],
    )
    .await?;
    Ok(None)
}
