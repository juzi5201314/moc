//! 检出登记与冻结清单分开保存。异常退出后只回收与最后一份清单完全一致的自建工作树。
use super::{
    Result, error, load, persist,
    snapshot::{Image, Store, fingerprint},
    task::Task,
};
use crate::{
    ResolvedConfig,
    worktree::turbo::{Repo, Tree},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) fn directory(config: &ResolvedConfig, store: &Store) -> PathBuf {
    config
        .worktree_dir
        .join(".turbo")
        .join(store.dir.file_name().unwrap())
}

fn manifest(tree: &Tree, store: &Store) -> PathBuf {
    store
        .dir
        .join("checkouts")
        .join(tree.path.file_name().unwrap())
}

pub(super) fn freeze(tree: &Tree, store: &Store, image: &Image) -> Result<()> {
    persist(&manifest(tree, store), image)
}

pub(super) fn cache(tree: &Tree) -> PathBuf {
    tree.path.with_file_name(format!(
        "cache-{}",
        tree.path.file_name().unwrap().to_string_lossy()
    ))
}

pub(super) async fn release(tree: Tree, home: &Path, repo: &Repo, store: &Store) -> Result<()> {
    tree.verify(repo)?;
    let saved = manifest(&tree, store);
    let image: Image = load(&saved)?;
    if store.capture(&tree.path, Some(&image)).await? != image {
        return Err(error(format!(
            "工作树有未确认的变更，已保留：{}",
            tree.path.display()
        )));
    }
    let target = cache(&tree);
    tree.remove(home, repo).await?;
    fs::remove_file(saved)?;
    if target.try_exists()? && target.canonicalize()? == target {
        fs::remove_dir_all(target)?;
    }
    Ok(())
}

pub(super) async fn reclaim(config: &ResolvedConfig, task: &Task, store: &Store) -> Result<()> {
    let Some(repo) = &task.repo else {
        return Ok(());
    };
    let dir = directory(config, store);
    if !dir.try_exists()? {
        return Ok(());
    }
    let dir = dir.canonicalize()?;
    if dir.starts_with(&repo.root) || dir.file_name() != store.dir.file_name() {
        return Err(error("任务目录身份不匹配"));
    }
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !entry.file_type()?.is_file() || !name.starts_with("turbo-") || !name.ends_with(".json")
        {
            continue;
        }
        let Some(tree) = Tree::registered(&path, repo)? else {
            continue;
        };
        if !manifest(&tree, store).try_exists()? {
            if fs::read_dir(&tree.path)?.any(|e| !e.is_ok_and(|e| e.file_name() == ".git")) {
                return Err(error(format!(
                    "工作树创建中断，已保留：{}",
                    tree.path.display()
                )));
            }
            tree.remove(&config.home, repo).await?;
        } else {
            release(tree, &config.home, repo, store).await?;
        }
    }
    let _ = fs::remove_dir(&dir);
    Ok(())
}

/// 回收失败只影响临时目录清理，不能让用户失去终止任务的能力。
/// 未冻结的工作树连同原始快照一起保留，供用户核对。
pub(super) async fn abandon(config: &ResolvedConfig, task: &mut Task, store: &Store) -> bool {
    task.summary.phase = moc_protocol::TurboPhase::Abandoned;
    task.summary.message = "用户已终止".into();
    let Some(repo) = &task.repo else {
        return true;
    };
    let cleanup = async {
        let scoped = super::workspace::restrict_config(store, repo, config)?;
        reclaim(config, task, &scoped).await
    }
    .await;
    if let Err(e) = cleanup {
        task.summary.message = format!(
            "用户已终止，临时目录未清理：{}（{e}）",
            directory(config, store).display()
        );
        return false;
    }
    true
}

/// 基线构建是唯一的缓存来源。只复制不含外部链接的副本，绝不让候选挂载可变的公共 target。
pub(super) fn seed_path(store: &Store, image: &Image, commands: &[String]) -> Result<PathBuf> {
    let inputs = image
        .iter()
        .filter(|(p, _)| {
            matches!(
                p.rsplit('/').next(),
                Some(
                    "Cargo.lock"
                        | "Cargo.toml"
                        | "rust-toolchain"
                        | "rust-toolchain.toml"
                        | "config.toml"
                )
            )
        })
        .collect::<Vec<_>>();
    Ok(store
        .dir
        .join("build")
        .join(fingerprint(&(inputs, commands))?))
}

pub(super) async fn seed(seed: PathBuf, target: PathBuf, publish: bool) -> Result<()> {
    tokio::task::spawn_blocking(move || -> Result<()> {
        let (from, to) = if publish {
            (target, seed)
        } else {
            (seed, target)
        };
        if !from.is_dir() || from.canonicalize()? != from || fs::read_dir(&from)?.next().is_none() {
            return Ok(());
        }
        if publish && to.try_exists()? {
            return Ok(());
        }
        let parent = to.parent().unwrap();
        fs::create_dir_all(parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        let copied = temp.path().join("copy");
        if crate::worktree::reflink::cow_clone_path(&from, &copied).unwrap_or(false)
            && crate::worktree::turbo::safe_clone(&copied)
        {
            if !publish {
                fs::remove_dir(&to)?;
            }
            if let Err(e) = fs::rename(&copied, &to)
                && !to.try_exists()?
            {
                return Err(e.into());
            }
        }
        Ok(())
    })
    .await
    .map_err(error)?
}

impl Store {
    /// 终态仍可查阅所有候选差异与交付日志，但不用长期保留完整项目和构建目录。
    pub(super) fn compact(&self, task: &Task) -> Result<()> {
        if task.summary.phase.active() || task.writing {
            return Ok(());
        }
        let mut keep = std::collections::BTreeSet::new();
        let mut retain = |patch: &super::snapshot::Patch| {
            for (before, after) in patch.values() {
                for blob in before.iter().chain(after) {
                    keep.insert(blob.hash.clone());
                }
            }
        };
        for group in &task.groups {
            for v in &group.versions {
                retain(&v.change);
                retain(&v.tested);
            }
        }
        let journal = self.dir.join("delivery.json");
        if journal.try_exists()? {
            retain(&load::<super::delivery::Journal>(&journal)?.patch);
        }
        let versions = self.dir.join("versions");
        if versions.try_exists()? {
            for row in fs::read_dir(versions)? {
                retain(&load(&row?.path())?);
            }
        }
        let build = self.dir.join("build");
        if build.try_exists()? && build.canonicalize()? == build {
            fs::remove_dir_all(build)?;
        }
        let start = self.dir.join("start.json");
        if start.try_exists()? {
            fs::remove_file(start)?;
        }
        for entry in fs::read_dir(self.dir.join("objects"))? {
            let entry = entry?;
            let hash = entry.file_name().to_string_lossy().into_owned();
            if hash.len() == 32
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !keep.contains(&hash)
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}
