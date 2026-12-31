//! 蜂群按任务登记。任务代次由 Core 生成，不能由成员名、路径或 Git 分支反推。
pub(crate) mod batch;
pub(crate) mod branch;
mod checkout;
pub(crate) mod cleanup;
#[cfg(test)]
mod controller_tests;
mod evidence;
pub(crate) mod leftover;
mod release;
#[cfg(test)]
mod tests;
pub(crate) mod transfer;

use super::registry::{Registration, RepoGuard, invalid};
use super::turbo::{Repo, checked, git};
use crate::turbo::{
    Boundary, load, persist,
    snapshot::{Image, Store, fingerprint},
};
use crate::{CoreError, ResolvedConfig};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) use checkout::prepare;
pub(crate) use release::{close, discard, preview};

type Result<T> = std::result::Result<T, CoreError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub root: String,
    pub swarm: String,
    pub task: String,
    pub id: String,
    /// 独立分支从本地引用或完整提交开始。普通开发从实际检出（包括未提交修改）开始。
    pub base: Option<String>,
    pub verification: bool,
}

impl Binding {
    pub fn new(root: &str, swarm: &str, task: &str, base: Option<String>) -> Self {
        Self {
            root: root.into(),
            swarm: swarm.into(),
            task: task.into(),
            id: format!("wt_{}", uuid::Uuid::new_v4().simple()),
            base,
            verification: false,
        }
    }

    pub fn load(&self, home: &Path) -> Result<Registration> {
        let row = Registration::load(home, &self.id)?;
        if owner(&row)?.binding != *self {
            return Err(invalid());
        }
        Ok(row)
    }

    pub fn retired(&self, home: &Path) -> Result<bool> {
        let file = self.receipt(home)?;

        if !file.try_exists()? {
            return Ok(false);
        }
        let receipt: Receipt = load(&file)?;
        if receipt.binding != *self {
            return Err(invalid());
        }
        Ok(true)
    }

    pub fn retire_reservation(&self, home: &Path) -> Result<()> {
        if !self.retired(home)? {
            persist(
                &self.receipt(home)?,
                &Receipt {
                    binding: self.clone(),
                    delivery: None,
                    branch: None,
                    checks: Vec::new(),
                    evidence: None,
                },
            )?;
        }
        Ok(())
    }

    pub fn retained_branch(&self, home: &Path) -> Result<Option<(String, String)>> {
        if !self.retired(home)? {
            return Ok(None);
        }
        Ok(load::<Receipt>(&self.receipt(home)?)?.branch)
    }
    fn receipt(&self, home: &Path) -> Result<PathBuf> {
        if !self
            .id
            .strip_prefix("wt_")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        Ok(home
            .join("worktree-registry/swarm/closed")
            .join(fingerprint(&self.root)?)
            .join(&self.id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase {
    Creating,
    Ready,
    Active,
    Checking,
    Closing,
    Leftover,
    Claimed,
    Removing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Ownership {
    pub binding: Binding,
    pub phase: Phase,
    pub repo: Repo,
    pub scope: PathBuf,
    pub gitdir: PathBuf,
    identity: Option<evidence::Identity>,
    storage: Option<evidence::Storage>,
    pub index: String,
    pub source_index: String,
    pub ref_intent: bool,
    pub delivery: Option<String>,
    #[serde(default)]
    pub batch_key: Option<String>,
    pub transferred: bool,
    pub transferring: bool,
    #[serde(default)]
    pub transfer_log: Option<PathBuf>,
    pub sessions: Vec<String>,
    #[serde(default)]
    pub checks: Vec<(String, i32)>,
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Receipt {
    binding: Binding,
    delivery: Option<String>,
    branch: Option<(String, String)>,
    #[serde(default)]
    checks: Vec<(String, i32)>,
    #[serde(default)]
    evidence: Option<String>,
}

pub(crate) fn owner(row: &Registration) -> Result<&Ownership> {
    row.swarm
        .as_ref()
        .filter(|o| o.binding.id == row.manifest.id && o.repo.main == row.repo())
        .ok_or_else(invalid)
}

fn change(row: &mut Registration) -> Result<&mut Ownership> {
    row.swarm.as_mut().ok_or_else(invalid)
}

pub(crate) fn data(home: &Path, id: &str) -> PathBuf {
    home.join("worktree-registry/swarm").join(id)
}

pub(crate) fn check_unowned(home: &Path, row: &Registration) -> Result<()> {
    if row.swarm.is_some()
        || Registration::all(home)?
            .iter()
            .any(|r| r.swarm.as_ref().is_some_and(|o| o.repo.root == row.path))
    {
        return Err(CoreError::Session(
            "蜂群仍持有该工作树，请先处理关联任务".into(),
        ));
    }
    Ok(())
}

pub(crate) fn store(cfg: &ResolvedConfig, row: &Registration) -> Result<Store> {
    let o = owner(row)?;
    if cfg.cwd != o.repo.root.join(&o.scope) {
        return Err(invalid());
    }
    let dir = data(&cfg.home, &o.binding.id);
    o.storage
        .as_ref()
        .ok_or_else(invalid)?
        .verify(&dir, false)?;
    let mut store = crate::turbo::workspace::restrict_config(&Store::open(&dir)?, &o.repo, cfg)?;
    store.exclude_env = true;
    Ok(store)
}

pub(crate) fn verify(row: &Registration) -> Result<()> {
    let o = owner(row)?;
    if row.verify()? != o.gitdir
        || o.identity.as_ref() != Some(&evidence::Identity::read(row)?)
        || o.gitdir.join("locked").try_exists()?
        || o.gitdir.join("index.lock").try_exists()?
        || o.gitdir.join("HEAD.lock").try_exists()?
    {
        return Err(invalid());
    }
    let head = fs::read_to_string(o.gitdir.join("HEAD"))?;
    let expected = if o.binding.base.is_some() {
        format!("ref: refs/heads/{}", row.manifest.branch)
    } else {
        row.start_oid.clone()
    };
    let unbound = o.sessions.is_empty() && matches!(o.phase, Phase::Creating | Phase::Removing);
    if head.trim() != expected && !(unbound && head.trim() == row.start_oid) {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn boundary(
    cfg: &ResolvedConfig,
    row: &Registration,
    readonly: bool,
) -> Result<Arc<Boundary>> {
    verify(row)?;
    let o = owner(row)?;
    let root = row.path.join(&o.scope);
    let source = o.repo.root.join(&o.scope);
    let cache = data(&cfg.home, &o.binding.id).join("cache");
    o.storage
        .as_ref()
        .ok_or_else(invalid)?
        .verify(cache.parent().ok_or_else(invalid)?, false)?;
    if source != cfg.cwd
        || row.removing
        || root.canonicalize()? != root
        || cache.canonicalize()? != cache
        || cfg
            .sandbox
            .deny_read_paths
            .iter()
            .any(|p| source.starts_with(p) || root.starts_with(p))
        || !readonly
            && cfg
                .sandbox
                .deny_write_paths
                .iter()
                .any(|p| source.starts_with(p) || root.starts_with(p))
    {
        return Err(invalid());
    }
    Ok(Arc::new(Boundary {
        root: root.clone(),
        cwd: root,
        source,
        readonly,
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        cache: Some(cache),
    }))
}

pub(crate) async fn index(path: &Path) -> Result<String> {
    fingerprint(&checked(path, &["ls-files", "-z", "-v", "--stage"]).await?)
}

/// 只有已被根日志引用的成员才能取得写权限。根日志先提交，崩溃后可按同一成员 ID 补齐绑定。
pub(crate) async fn activate(home: &Path, task: &Binding, id: &str) -> Result<Registration> {
    let initial = task.load(home)?;
    let authorized = |o: &Ownership| o.phase == Phase::Active && o.sessions.iter().any(|s| s == id);
    if authorized(owner(&initial)?) && !batch::pending(home, &initial)? {
        return Ok(initial);
    }
    let guard = RepoGuard::acquire(home, initial.repo()).await?;
    let mut row = task.load(home)?;
    if task.retired(home)? || batch::pending(home, &row)? {
        return Err(invalid());
    }
    let o = change(&mut row)?;
    if !matches!(o.phase, Phase::Ready | Phase::Active) {
        return Err(invalid());
    }
    if !authorized(o) {
        o.phase = Phase::Active;
        o.sessions.push(id.to_owned());
        row.save(home, &guard)?;
    }
    Ok(row)
}
