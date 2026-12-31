//! 私有登记簿与跨进程仓库锁。不从检出目录、Git 配置或可编辑的标记文件授予权限。

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use moc_protocol::SessionWorktreeMeta;
use serde::{Deserialize, Serialize};

use super::{WorktreeManifest, repo_key, worktree_path_for};
use crate::config::editor::write_atomic;
use crate::error::CoreError;
use crate::service::git;

pub(crate) fn invalid() -> CoreError {
    CoreError::Session("无法核实受管工作树的登记、目录和 Git 引用，已保留原目录".into())
}

fn directory(home: &Path) -> PathBuf {
    home.join("worktree-registry")
}

fn path_for(home: &Path, id: &str) -> Result<PathBuf, CoreError> {
    if !id
        .strip_prefix("wt_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Err(invalid());
    }
    Ok(directory(home).join(format!("{id}.json")))
}

/// 创建一直持锁到会话取得写租约。GC 不等待正处于准备或恢复过程的仓库。
#[derive(Debug)]
pub(crate) struct RepoGuard {
    _file: File,
    pub repo: PathBuf,
}

impl RepoGuard {
    pub fn try_acquire(home: &Path, repo: &Path) -> Result<Option<Self>, CoreError> {
        let dir = directory(home);
        fs::create_dir_all(&dir)?;
        let file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(dir.join(format!("{}.lock", repo_key(repo))))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                _file: file,
                repo: repo.to_owned(),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    pub async fn acquire(home: &Path, repo: &Path) -> Result<Self, CoreError> {
        let until = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(lock) = Self::try_acquire(home, repo)? {
                return Ok(lock);
            }
            if tokio::time::Instant::now() >= until {
                return Err(CoreError::Session(
                    "仓库正在执行其他工作树操作，请稍后重试".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Registration {
    pub manifest: WorktreeManifest,
    pub path: PathBuf,
    /// 固定创建时的完整引用和提交，不能用当前 HEAD 或同名 tag 替代基线。
    pub base_ref: String,
    pub start_oid: String,
    /// 只缓存同仓库、同目标分支、精确 HEAD 的合并证据；分支有新提交即失效。
    pub merged_pr_head: Option<String>,
    /// 首条消息发出前尚无会话日志，其他进程靠此锁判断工作树是否被占用。
    pub creator_lock: Option<PathBuf>,
    #[serde(default)]
    pub keep: bool,
    #[serde(default)]
    pub removing: bool,
    pub error: Option<String>,
    #[serde(default)]
    pub caches: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<super::swarm::Ownership>,
}

impl Registration {
    pub fn repo(&self) -> &Path {
        Path::new(&self.manifest.repo_root)
    }

    pub fn load(home: &Path, id: &str) -> Result<Self, CoreError> {
        let path = path_for(home, id)?;
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(invalid());
        }
        let row: Self = serde_json::from_slice(&fs::read(path)?).map_err(|_| invalid())?;
        if row.manifest.id != id
            || !row.repo().is_absolute()
            || !row.path.is_absolute()
            || row
                .path
                .parent()
                .and_then(Path::parent)
                .is_none_or(|root| worktree_path_for(root, row.repo(), id) != row.path)
        {
            return Err(invalid());
        }
        Ok(row)
    }

    pub fn for_session(home: &Path, wt: &SessionWorktreeMeta) -> Result<Self, CoreError> {
        let row = Self::load(home, &wt.id)?;
        if !wt.managed
            || row.swarm.is_some()
            || row.path != Path::new(&wt.path)
            || row.manifest.repo_root != wt.repo_root
            || row.manifest.branch != wt.branch
            || row.manifest.base_branch != wt.base_branch
        {
            return Err(invalid());
        }
        Ok(row)
    }

    pub fn save(&self, home: &Path, guard: &RepoGuard) -> Result<(), CoreError> {
        if guard.repo != self.repo() {
            return Err(invalid());
        }
        let text = serde_json::to_string(self).map_err(|_| invalid())?;
        write_atomic(&path_for(home, &self.manifest.id)?, &text)
    }

    pub fn forget(&self, home: &Path, guard: &RepoGuard) -> Result<(), CoreError> {
        if guard.repo != self.repo() {
            return Err(invalid());
        }
        fs::remove_file(path_for(home, &self.manifest.id)?)?;
        Ok(())
    }

    pub fn all(home: &Path) -> Result<Vec<Self>, CoreError> {
        let dir = directory(home);
        if !dir.try_exists()? {
            return Ok(Vec::new());
        }
        let mut rows = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            match Self::load(home, id) {
                Ok(row) => rows.push(row),
                Err(CoreError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => tracing::warn!(%e,%id,"登记损坏，已保留该工作树并继续检查其他条目"),
            }
        }
        Ok(rows)
    }

    pub fn verify(&self) -> Result<PathBuf, CoreError> {
        let (root, repo, git_dir) = linked_roots(&self.path).ok_or_else(invalid)?;
        if root != self.path || repo != self.repo() {
            return Err(invalid());
        }
        Ok(git_dir)
    }
}

/// 同时检查 linked worktree 的 gitdir → commondir 和主仓库的反向 gitdir 指针。
/// 单独伪造 .git 文件不能把主仓库或任意第三方目录加进沙盒。
pub fn linked_roots(cwd: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let found = git::discover_git_fast(cwd)?;
    let common = git::common_git_dir(&found.git_dir);
    if common.file_name()? != ".git"
        || found.git_dir.parent()? != common.join("worktrees")
        || fs::canonicalize(&common).ok()? != common
    {
        return None;
    }
    let repo = common.parent()?.to_owned();
    let backlink = fs::read_to_string(found.git_dir.join("gitdir")).ok()?;
    let actual = fs::canonicalize(found.git_dir.join(backlink.trim())).ok()?;
    if actual != found.work_tree.join(".git") || repo == found.work_tree {
        return None;
    }
    Some((found.work_tree, repo, found.git_dir))
}

pub fn managed_roots(home: &Path, cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let (root, repo, _) = linked_roots(cwd)?;
    let row = Registration::load(home, root.file_name()?.to_str()?).ok()?;
    (row.swarm.is_none() && row.path == root && row.repo() == repo && !row.removing)
        .then_some((root, repo))
}
