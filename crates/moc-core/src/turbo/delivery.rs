//! 整批预检、逐路径比较替换。未完成的写入只撤回仍匹配后镜像的文件。
use super::{
    Result, error, load, persist,
    snapshot::{Blob, Image, Patch, Store, safe_path, set_mode},
    sync_dir,
};
use crate::worktree::{registry::RepoGuard, turbo::Repo};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::Path};

#[derive(Serialize, Deserialize)]
pub(crate) struct Journal {
    pub patch: Patch,
    complete: bool,
    started: usize,
}

impl Journal {
    pub fn new(patch: Patch) -> Self {
        Self {
            patch,
            complete: false,
            started: 0,
        }
    }

    fn save(&self, store: &Store) -> Result<()> {
        persist(&store.dir.join("delivery.json"), self)
    }

    pub async fn prepare(&self, store: &Store, repo: &Repo, verified_base: &Image) -> Result<()> {
        // 回答进度问题期间验收可以先结束；拿到提交锁后再核对整个受测基线，包括补丁外依赖。
        if store.capture(&repo.root, Some(verified_base)).await? != *verified_base {
            return Err(error("Workspace changed during integration; verify again"));
        }
        for (p, (before, after)) in &self.patch {
            if before.iter().chain(after).any(|b| b.link) {
                return Err(error(format!("不自动交付符号链接：{p}")));
            }
            if &store.read(&repo.root, p)? != before {
                return Err(changed(p));
            }
            if let Some(blob) = after {
                store.bytes(blob)?;
            }
        }
        self.save(store)
    }

    pub fn write(&mut self, store: &Store, repo: &Repo) -> Result<()> {
        for (i, (p, (before, after))) in self.patch.iter().enumerate() {
            self.started = i + 1;
            self.save(store)?;
            replace(store, &repo.root, p, before.as_ref(), after.as_ref())?;
        }
        Ok(())
    }

    pub fn finish(&mut self, store: &Store) -> Result<()> {
        self.complete = true;
        self.save(store)
    }

    pub fn recover(store: &Store, repo: &Repo) -> Result<bool> {
        let path = store.dir.join("delivery.json");
        if !path.try_exists()? {
            return Ok(false);
        }
        let journal: Self = load(&path)?;
        if journal.complete {
            return Ok(true);
        }
        let mut conflicts = Vec::new();
        for (p, (before, after)) in journal.patch.iter().take(journal.started).rev() {
            let current = store.read(&repo.root, p)?;
            if &current == before {
                continue;
            }
            if &current != after {
                conflicts.push(p.as_str());
                continue;
            }
            replace(store, &repo.root, p, after.as_ref(), before.as_ref())?;
        }
        if !conflicts.is_empty() {
            return Err(error(format!(
                "恢复时发现新的修改，保留恢复材料：{}",
                conflicts.join(", ")
            )));
        }
        fs::remove_file(path)?;
        sync_dir(&store.dir)?;
        Ok(false)
    }

    pub async fn resume(
        store: &Store,
        repo: &Repo,
        config: &crate::ResolvedConfig,
    ) -> Result<bool> {
        let path = store.dir.join("delivery.json");
        if !path.try_exists()? {
            return Ok(false);
        }
        let journal: Self = load(&path)?;
        if journal.complete {
            return Ok(true);
        }
        let paths = journal.paths(repo)?;
        let _files =
            moc_shared::commit_lock::lock_commit_batch(paths.iter().map(|p| p.as_path())).await;
        let _repo = RepoGuard::acquire(&config.home, &repo.main).await?;
        repo.recheck().await?;
        super::workspace::authorize_config(config, repo, &journal.patch)?;
        Self::recover(store, repo)
    }

    pub(crate) fn paths(&self, repo: &Repo) -> Result<Vec<std::path::PathBuf>> {
        self.patch
            .keys()
            .map(|p| safe_path(&repo.root, p))
            .collect()
    }
    pub async fn commit(
        &mut self,
        ctx: &crate::tools::ToolCtx,
        store: &Store,
        repo: &Repo,
        verified_base: &Image,
    ) -> Result<()> {
        let paths = self.paths(repo)?;
        let _files =
            moc_shared::commit_lock::lock_commit_batch(paths.iter().map(|p| p.as_path())).await;
        let _guard = RepoGuard::acquire(&ctx.config.home, &repo.main).await?;
        repo.recheck().await?;
        super::workspace::authorize(ctx, repo, &self.patch)?;
        if Self::recover(store, repo)? {
            return Err(error("已交付，不能再次写入"));
        }
        self.prepare(store, repo, verified_base).await?;
        if let Err(e) = super::workspace::authorize(ctx, repo, &self.patch)
            .and_then(|()| self.write(store, repo))
            .and_then(|()| self.finish(store))
        {
            if !Self::recover(store, repo)? {
                return Err(e);
            }
        }
        Ok(())
    }
}

fn changed(path: &str) -> crate::CoreError {
    error(format!("提交前文件已变化：{path}"))
}

fn replace(
    store: &Store,
    root: &Path,
    rel: &str,
    before: Option<&Blob>,
    after: Option<&Blob>,
) -> Result<()> {
    let path = safe_path(root, rel)?;
    let dir = path.parent().unwrap();
    if let Some(blob) = after {
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&store.bytes(blob)?)?;
        set_mode(tmp.as_file(), blob.mode)?;
        tmp.as_file().sync_all()?;
        if store.read(root, rel)?.as_ref() != before {
            return Err(changed(rel));
        }
        if before.is_none() {
            tmp.persist_noclobber(&path)
        } else {
            tmp.persist(&path)
        }
        .map_err(|e| e.error)?;
    } else {
        if store.read(root, rel)?.as_ref() != before {
            return Err(changed(rel));
        }
        fs::remove_file(&path)?;
    }
    sync_dir(dir)
}
