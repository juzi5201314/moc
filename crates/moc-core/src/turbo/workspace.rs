//! 只在私有工作树内合成各组版本，回写前再与实际检出比较。
use super::{
    Boundary, Result, error, load, persist,
    snapshot::{Image, Patch, Store, delta, fingerprint, safe_path},
    task::Task,
};
use crate::tools::ToolCtx;
use crate::worktree::turbo::{Repo, Tree, dependencies};
use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

pub(super) async fn initialize(ctx: &ToolCtx, store: &Store, write: bool) -> Result<Repo> {
    let config = ctx.live_config();
    ctx.core
        .check_session_policy(&config, moc_protocol::SessionPermission::WorkspaceOnly)?;
    if ctx.permission_epoch.changed.is_cancelled() {
        return Err(error("授权已变化"));
    }
    if config
        .sandbox
        .deny_read_paths
        .iter()
        .any(|p| config.cwd.starts_with(p))
        || write
            && config
                .sandbox
                .deny_write_paths
                .iter()
                .any(|p| config.cwd.starts_with(p))
    {
        return Err(error("项目目录未授权"));
    }
    let repo = Repo::open(&config.cwd, write).await?;
    if write {
        let store = restricted(store, &repo, ctx)?;
        let start = store.capture(&repo.root, None).await?;
        repo.recheck().await?;
        persist(&store.dir.join("start.json"), &start)?;
    }
    Ok(repo)
}

pub(super) fn restricted(store: &Store, repo: &Repo, ctx: &ToolCtx) -> Result<Store> {
    restrict_config(store, repo, &ctx.live_config())
}

pub(super) fn restrict_config(
    store: &Store,
    repo: &Repo,
    cfg: &crate::ResolvedConfig,
) -> Result<Store> {
    let mut store = store.clone();
    store.scope = cfg.cwd.strip_prefix(&repo.root).map_err(error)?.to_owned();
    if cfg
        .sandbox
        .deny_read_paths
        .iter()
        .any(|p| cfg.cwd.starts_with(p))
    {
        return Err(error("仓库不在读取授权内"));
    }
    store.denied = cfg
        .sandbox
        .deny_read_paths
        .iter()
        .filter_map(|p| p.strip_prefix(&repo.root).ok().map(Path::to_owned))
        .collect();
    Ok(store)
}

pub(super) struct Workspace {
    pub boundary: Arc<Boundary>,
    pub tree: Option<Tree>,
    store: Store,
}

impl Workspace {
    pub async fn open(
        ctx: &ToolCtx,
        repo: &Repo,
        store: &Store,
        id: &str,
        image: Option<&Image>,
    ) -> Result<Self> {
        let root = ctx
            .turbo
            .as_ref()
            .ok_or_else(|| error("缺少 Turbo 目录授权"))?;
        let Some(image) = image else {
            return Ok(Self {
                boundary: root.clone(),
                tree: None,
                store: store.clone(),
            });
        };
        let config = ctx.live_config();
        let dir = super::checkouts::directory(&config, store);
        fs::create_dir_all(&dir)?;
        let dir = dir.canonicalize()?;
        if dir.starts_with(&repo.root) {
            return Err(error("临时工作树必须位于项目之外"));
        }
        let tree = repo.create(&config.home, &dir, id).await?;
        let result = async {
            let path = tree.path.clone();
            let (objects, files) = (store.clone(), image.clone());
            tokio::task::spawn_blocking(move || objects.materialize(&files, &path))
                .await
                .map_err(error)??;
            let relative = &store.scope;
            let cwd = tree.path.join(relative);
            fs::create_dir_all(&cwd)?;
            if cwd.canonicalize()? != cwd {
                return Err(error("候选工作目录已变化"));
            }
            dependencies(&config.cwd, &cwd, &config.sandbox.deny_read_paths).await?;
            let cache = super::checkouts::cache(&tree);
            fs::create_dir(&cache)?;
            super::checkouts::freeze(&tree, store, image)?;
            Ok(Arc::new(Boundary {
                root: cwd.clone(),
                cwd,
                source: config.cwd.clone(),
                readonly: false,
                slots: root.slots.clone(),
                cache: Some(cache),
            }))
        }
        .await;
        match result {
            Ok(boundary) => Ok(Self {
                boundary,
                tree: Some(tree),
                store: store.clone(),
            }),
            Err(e) => {
                tree.remove(&config.home, repo).await?;
                Err(e)
            }
        }
    }

    pub async fn freeze(&self, repo: &Repo, store: &Store, base: &Image) -> Result<Image> {
        if let Some(tree) = &self.tree {
            tree.verify(repo)?;
            let image = store.capture(&tree.path, Some(base)).await?;
            super::checkouts::freeze(tree, store, &image)?;
            Ok(image)
        } else {
            Ok(Image::new())
        }
    }

    pub async fn close(self, ctx: &ToolCtx, repo: &Repo) -> Result<()> {
        if let Some(tree) = self.tree {
            super::checkouts::release(tree, &ctx.config.home, repo, &self.store).await?;
        }
        Ok(())
    }
}

pub(super) fn start(store: &Store) -> Result<Image> {
    load(&store.dir.join("start.json"))
}

/// 分组已经拓扑排序。逆序收集传递前置，再正序应用，菱形依赖只会应用一次。
pub(super) async fn compose(
    ctx: Option<&ToolCtx>,
    task: &Task,
    store: &Store,
    upto: Option<usize>,
) -> Result<Image> {
    let mut image = start(store)?;
    let end = upto.unwrap_or(task.groups.len());
    let mut need = BTreeSet::new();
    if let Some(index) = upto {
        need.extend(task.groups[index].plan.depends.iter());
    }
    for g in task.groups[..end].iter().rev() {
        if upto.is_none() || need.contains(&g.plan.id) {
            need.insert(&g.plan.id);
            need.extend(g.plan.depends.iter());
        }
    }
    let mut commands = Vec::new();
    let mut acceptance = Vec::new();
    let mut resolved = false;
    for g in &task.groups[..end] {
        if !need.contains(&g.plan.id) || g.plan.research {
            continue;
        }
        let chosen = g.winner().ok_or_else(|| error("前置任务未选定"))?;
        commands.extend(g.tester().commands.iter().cloned());
        acceptance.push(&g.tester().change);
        resolved |= super::integrate::merge(
            ctx,
            task,
            store,
            &mut image,
            &chosen.tested,
            &chosen.info.id,
            &acceptance,
        )
        .await?;
    }
    if resolved && upto.is_some() {
        let ctx = ctx.ok_or_else(|| error("前置增量需要验证"))?;
        super::integrate::verify_base(ctx, task, store, &image, &commands).await?;
    }
    Ok(image)
}

pub(super) fn diff(store: &Store, root: &Path, patch: &Patch) -> Result<moc_protocol::ToolDiff> {
    let mut diff = moc_protocol::ToolDiff {
        files: Vec::new(),
        truncated: false,
    };
    for (path, (before, after)) in patch {
        let old = before.as_ref().map(|b| store.bytes(b)).transpose()?;
        let new = after
            .as_ref()
            .map(|b| store.bytes(b))
            .transpose()?
            .unwrap_or_default();
        if let Ok(text) = std::str::from_utf8(&new)
            && let Some(change) =
                crate::tools::write::write_diff(&root.join(path), old.as_deref(), text, 128 * 1024)
        {
            diff.files.extend(change.files);
            diff.truncated |= change.truncated;
        } else {
            diff.truncated = true;
        }
    }
    diff.clamp_default();
    Ok(diff)
}

pub(super) fn detail(task: &Task, store: &Store, id: &str) -> Result<String> {
    let (i, j) = task.item(id)?;
    let group = &task.groups[i];
    let item = &group.versions[j];
    use moc_protocol::DiffLineKind;
    use std::fmt::Write as _;
    let mut text = format!("{}\n{}\n", item.report, item.info.reason);
    let baseline = group.baseline.iter().filter(|_| !item.tester);
    for c in item.checks.iter().chain(baseline).chain(&task.checks) {
        let _ = writeln!(
            text,
            "\n$ {}\n[{} · {} ms · r{} · {}] {}",
            c.command, c.code, c.elapsed_ms, c.revision, c.fingerprint, c.output
        );
        if text.len() > 64 * 1024 {
            text.push_str("\n…");
            break;
        }
    }
    let patch = diff(store, Path::new(""), item.preview())?;
    for file in patch.files {
        let _ = writeln!(text, "\n--- a/{}\n+++ b/{}", file.path, file.path);
        for h in file.hunks {
            let _ = writeln!(text, "@@ -{} +{} @@", h.old_start, h.new_start);
            for l in h.lines {
                let prefix = match l.kind {
                    DiffLineKind::Insert => '+',
                    DiffLineKind::Delete => '-',
                    DiffLineKind::Equal => ' ',
                };
                let _ = writeln!(text, "{prefix}{}", l.text);
            }
        }
    }
    if patch.truncated {
        text.push_str("\n…");
    }
    Ok(text)
}

pub(super) async fn prepare_delivery(
    ctx: &ToolCtx,
    task: &Task,
    store: &Store,
) -> Result<(Image, Image)> {
    let repo = task.repo.as_ref().ok_or_else(|| error("未绑定仓库"))?;
    repo.recheck().await?;
    for (i, g) in task.groups.iter().enumerate() {
        if !g.plan.research
            && fingerprint(&compose(Some(ctx), task, store, Some(i)).await?)? != g.base
        {
            return Err(error("组基线已过期"));
        }
    }
    let combined = compose(Some(ctx), task, store, None).await?;
    let source = start(store)?;
    let patch = delta(&source, &combined);
    authorize(ctx, repo, &patch)?;
    let latest = store.capture(&repo.root, Some(&source)).await?;
    if latest == source {
        return Ok((latest, combined));
    }
    let mut output = latest.clone();
    store.apply(&mut output, &patch).await?;
    for group in &task.groups {
        super::verify::preserve_acceptance(store, &output, &group.tester().change).await?;
    }
    Ok((latest, output))
}

pub(super) fn authorize(ctx: &ToolCtx, repo: &Repo, patch: &Patch) -> Result<()> {
    if ctx.cancel.is_cancelled() || ctx.permission_epoch.changed.is_cancelled() {
        return Err(error("操作取消或授权已失效"));
    }
    let config = ctx.live_config();
    ctx.core
        .check_session_policy(&config, moc_protocol::SessionPermission::WorkspaceOnly)?;
    authorize_config(&config, repo, patch)
}

pub(super) fn authorize_config(
    config: &crate::ResolvedConfig,
    repo: &Repo,
    patch: &Patch,
) -> Result<()> {
    let policy = crate::sandbox::SandboxPolicy::new(
        moc_protocol::SessionPermission::WorkspaceOnly,
        config.cwd.clone(),
        &config.sandbox,
        &Default::default(),
        &Default::default(),
        None,
    );
    for rel in patch.keys() {
        let path = safe_path(&repo.root, rel)?;
        if !path.starts_with(&config.cwd)
            || policy.check(&path, crate::sandbox::Access::Write) != crate::sandbox::Decision::Allow
        {
            return Err(error(format!("未授权写入：{rel}")));
        }
    }
    Ok(())
}
