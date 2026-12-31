//! 盘点只从登记簿出发。磁盘租约与内存运行状态必须合并，不能互相覆盖。
use std::collections::HashMap;
use std::path::Path;

use moc_protocol::methods::{
    SessionInfo, SessionWorktreeStatus, WorkspaceWorktreeListParams, WorkspaceWorktreeListResult,
    WorktreeEntry, WorktreeSessionRef, WorktreeWarnings,
};

use super::git_ops::resolve_main_repo_root;
use super::inspect::inspect;
use super::registry::Registration;
use crate::error::CoreError;
use crate::service::CoreInner;

pub(super) fn associated(info: &SessionInfo, id: &str) -> bool {
    info.worktree.as_ref().is_some_and(|wt| {
        wt.managed
            && wt.id == id
            && !matches!(
                wt.status,
                SessionWorktreeStatus::Cleaned | SessionWorktreeStatus::DetachedMain
            )
    })
}

pub(crate) async fn busy(inner: &CoreInner, id: &str) -> bool {
    inner.operations.is_session_busy(id)
        || inner
            .session_hub_if_present(id)
            .is_some_and(|hub| hub.has_pending_interactions())
        || inner
            .runtimes
            .lock()
            .await
            .get(id)
            .is_some_and(|runtime| runtime.jobs.running_count() != 0)
}

pub(super) async fn references(
    inner: &CoreInner,
) -> Result<HashMap<String, Vec<WorktreeSessionRef>>, CoreError> {
    let mut sessions = HashMap::new();
    for info in inner.sessions.list().await? {
        let locked = info.lock.is_some();
        sessions.insert(info.id.clone(), (info, locked));
    }
    for (id, record) in inner.sessions.loaded_records() {
        let info = record.state.lock().await.session_info();
        if info.is_subagent() {
            continue;
        }
        let external = sessions.get(&id).is_some_and(|(_, locked)| *locked)
            || inner.sessions.external_lock(&id, &record).is_some();
        if external && sessions.contains_key(&id) {
            // 只读缓存的 cwd 和 worktree 状态也可能已经过期。
            if let Some(entry) = sessions.get_mut(&id) {
                entry.1 = true;
            }
            continue;
        }
        let locked = external || inner.sessions.holds_write_lease(&id);
        sessions.insert(id, (info, locked));
    }
    let mut result = HashMap::<String, Vec<WorktreeSessionRef>>::new();
    for (id, (info, locked)) in sessions {
        let Some(wt) = &info.worktree else { continue };
        if !associated(&info, &wt.id) {
            continue;
        }
        let running = busy(inner, &id).await;
        result
            .entry(wt.id.clone())
            .or_default()
            .push(WorktreeSessionRef {
                session_id: id,
                title: info.title,
                locked: locked || running,
                running,
                updated_at_ms: info.updated_at_ms,
            });
    }
    for refs in result.values_mut() {
        refs.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    }
    Ok(result)
}

/// 首次发送前无 transcript 的会话也有内核租约。只对本进程确实持有的租约放行。
pub(super) fn foreign_creator(inner: &CoreInner, row: &Registration) -> bool {
    let Some(path) = row.creator_lock.as_ref() else {
        return false;
    };
    if inner
        .sessions
        .loaded_records()
        .iter()
        .any(|(id, r)| r.paths.lock_file(id) == *path && r.write_lease().is_some())
    {
        return false;
    }
    // 锁记录可能正处于截断、重写间隙，不能把无法解析持有者当成无人持锁。
    match std::fs::File::open(path) {
        Ok(file) => file.try_lock_shared().is_err(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

pub(super) async fn disk_bytes(path: &Path) -> u64 {
    let path = path.to_owned();
    moc_shared::task::spawn_blocking(move || super::gc::estimate_disk_bytes(&path))
        .await
        .unwrap_or(0)
}

pub(crate) async fn list_worktrees(
    inner: &CoreInner,
    params: &WorkspaceWorktreeListParams,
) -> Result<WorkspaceWorktreeListResult, CoreError> {
    let config = inner.config();
    let cwd = params.cwd.as_deref().map(Path::new).unwrap_or(&config.cwd);
    let repo = match resolve_main_repo_root(cwd).await {
        Ok(repo) => Some(repo),
        Err(_) if params.all_repos => None,
        Err(err) => return Err(err),
    };
    let effective = repo
        .as_deref()
        .map(|r| inner.project_config(r))
        .transpose()?
        .unwrap_or(config.clone());
    let dir = cwd.to_owned();
    let (cow, label) =
        moc_shared::task::spawn_blocking(move || super::reflink::probe_cow_support(&dir))
            .await
            .map_err(|e| CoreError::Session(e.to_string()))?;
    let rows = Registration::all(&config.home)?;
    let mut sessions = if rows.is_empty() {
        HashMap::new()
    } else {
        references(inner).await?
    };
    let mut worktrees = Vec::new();
    let protected: std::collections::HashSet<_> = rows
        .iter()
        .filter_map(|row| row.swarm.as_ref().map(|o| o.repo.root.clone()))
        .collect();
    let mut total_disk_bytes = 0u64;
    let mut repo_count = 0;
    for row in rows {
        let size = if row.path.is_symlink() {
            0
        } else {
            disk_bytes(&row.path).await
        };
        let mut swarm = super::swarm::cleanup::projection(&row);
        let size = if let Some(o) = &mut swarm {
            if o.state == "active" && !busy(inner, &o.session_id).await {
                o.state = "resumable".into();
            }
            size.saturating_add(
                disk_bytes(&super::swarm::data(&config.home, &row.manifest.id)).await,
            )
        } else {
            size
        };
        total_disk_bytes = total_disk_bytes.saturating_add(size);
        if repo.as_deref() == Some(row.repo()) {
            repo_count += 1;
        } else if !params.all_repos {
            continue;
        }
        let refs = sessions.remove(&row.manifest.id).unwrap_or_default();
        let locked = row.swarm.is_some()
            || protected.contains(&row.path)
            || foreign_creator(inner, &row)
            || refs
                .iter()
                .any(|r| super::lifecycle::occupied(inner, r, false));
        let last_active_ms = refs
            .iter()
            .map(|r| r.updated_at_ms)
            .max()
            .unwrap_or(row.manifest.created_at_ms);
        let (state, error) = if swarm.is_some() {
            (None, row.error.clone())
        } else {
            match inspect(&row, false).await {
                Ok(status) => (Some(status), row.error.clone()),
                Err(e) => (None, Some(e.to_string())),
            }
        };
        let can_release = state.as_ref().is_some_and(|s| !s.dirty())
            && !row.removing
            && !protected.contains(&row.path);
        let eligible =
            !locked && !row.keep && can_release && state.as_ref().is_some_and(|s| s.reclaimable());
        let auto_gc = inner
            .project_config(row.repo())
            .is_ok_and(|cfg| cfg.worktree.auto_gc_enabled);
        worktrees.push(WorktreeEntry {
            swarm,
            id: row.manifest.id,
            repo_root: row.manifest.repo_root,
            path: row.path.to_string_lossy().into_owned(),
            base_branch: row.manifest.base_branch,
            branch: row.manifest.branch,
            exists: row.path.is_dir(),
            orphan: row.swarm.is_none() && refs.is_empty(),
            locked,
            ahead: state.as_ref().map_or(0, |s| s.ahead),
            behind: state.as_ref().map_or(0, |s| s.behind),
            merged: state.as_ref().is_some_and(|s| s.landed),
            status: state.map(|s| s.status).unwrap_or_default(),
            auto_clean_eligible: eligible,
            kept: row.keep,
            can_release,
            auto_gc: row.swarm.is_none() && auto_gc,
            cleanup_error: error,
            disk_bytes: size,
            created_at_ms: row.manifest.created_at_ms,
            last_active_ms,
            sessions: refs,
        });
    }
    worktrees.sort_by_key(|e| std::cmp::Reverse((e.orphan, e.last_active_ms)));
    let repo_limit = effective.worktree.warn_max_per_repo;
    let disk_limit_bytes = effective
        .worktree
        .warn_max_disk_mib
        .saturating_mul(1024 * 1024);
    let (last_gc_ms, last_gc_count, last_gc_bytes) = *inner.worktree_report.lock();
    let warnings = WorktreeWarnings {
        repo_count_exceeded: repo_limit > 0 && repo_count > repo_limit,
        repo_count,
        repo_limit,
        disk_exceeded: disk_limit_bytes > 0 && total_disk_bytes > disk_limit_bytes,
        total_disk_bytes,
        disk_limit_bytes,
        orphan_count: worktrees.iter().filter(|e| e.orphan).count() as u32,
        cleanable_count: worktrees.iter().filter(|e| e.auto_clean_eligible).count() as u32,
        cleanable_bytes: worktrees
            .iter()
            .filter(|e| e.auto_clean_eligible)
            .map(|e| e.disk_bytes)
            .sum(),
        attention_count: worktrees
            .iter()
            .filter(|e| {
                !e.kept
                    && (e.cleanup_error.is_some()
                        || e.orphan
                        || e.merged
                        || (!e.locked && (e.ahead > 0 || !e.can_release)))
            })
            .count() as u32,
        last_gc_ms,
        last_gc_count,
        last_gc_bytes,
    };
    Ok(WorkspaceWorktreeListResult {
        repo_root: repo.map(|p| p.to_string_lossy().into_owned()),
        cow_supported: Some(cow),
        fs_label: Some(label),
        worktrees,
        warnings,
    })
}
