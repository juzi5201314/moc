//! 会话、管理面板和巡检共享同一移除事务：持有仓库锁，复核所有引用，写意图，删树，保存历史，注销。
use std::path::Path;
use std::sync::Arc;

use moc_i18n::t;
use moc_protocol::methods::{SessionWorktreeMeta, SessionWorktreeStatus, WorktreeSessionRef};
use moc_protocol::{RpcError, RpcErrorCode};
use serde_json::json;

use super::git_ops::{self, RemoveWorktreeOutcome};
use super::inspect::{Snapshot, inspect};
use super::inventory::{associated, busy, foreign_creator, references};
use super::registry::{Registration, RepoGuard, invalid};
use crate::error::CoreError;
use crate::service::{CoreInner, to_rpc};
use crate::session::SessionRecord;

#[derive(Clone, Copy, Default)]
pub(crate) struct RemovePolicy {
    pub force: bool,
    pub delete_branch: bool,
    pub preserve_branch: bool,
}

impl RemovePolicy {
    fn validate(self, row: &Registration, state: &Snapshot, kind: &str) -> Result<(), RpcError> {
        if (self.delete_branch && !self.force)
            || (self.preserve_branch && (self.force || self.delete_branch))
        {
            return Err(RpcError::of(RpcErrorCode::InvalidParams));
        }
        if self.force || state.reclaimable() || (self.preserve_branch && !state.dirty()) {
            return Ok(());
        }
        Err(RpcError::new(RpcErrorCode::InvalidRequest.code(),t!("core.worktree.err_dirty_or_unmerged").into_owned()).with_data(json!({
            "kind":kind,"worktree_id":row.manifest.id,"branch":row.manifest.branch,
            "base_branch":row.manifest.base_branch,"status":state.status,"ahead":state.ahead,"merged":state.landed,
        })))
    }
}

pub(crate) async fn lock_session(
    inner: &CoreInner,
    wt: &SessionWorktreeMeta,
) -> Result<(RepoGuard, Registration), CoreError> {
    let home = &inner.config().home;
    let guard = RepoGuard::acquire(home, Path::new(&wt.repo_root)).await?;
    let row = Registration::for_session(home, wt)?;
    row.verify()?;
    if row.removing {
        return Err(invalid());
    }
    Ok((guard, row))
}

pub(crate) async fn other_references(
    inner: &CoreInner,
    row: &Registration,
    session_id: &str,
) -> Result<u32, CoreError> {
    let mut refs = references(inner)
        .await?
        .remove(&row.manifest.id)
        .unwrap_or_default();
    refs.retain(|r| r.session_id != session_id);
    Ok(refs.len() as u32 + u32::from(foreign_creator(inner, row) && refs.is_empty()))
}

pub(crate) async fn confirm(
    row: &Registration,
    policy: RemovePolicy,
    kind: &str,
) -> Result<(), RpcError> {
    let state = inspect(row, false).await.map_err(to_rpc)?;
    policy.validate(row, &state, kind)
}

pub(crate) async fn remove_for_session(
    inner: &CoreInner,
    guard: &RepoGuard,
    row: &mut Registration,
    policy: RemovePolicy,
    kind: &str,
) -> Result<RemoveWorktreeOutcome, RpcError> {
    let state = inspect(row, false).await.map_err(to_rpc)?;
    policy.validate(row, &state, kind)?;
    remove(inner, guard, row, &state, policy)
        .await
        .map_err(to_rpc)
}

async fn remove(
    inner: &CoreInner,
    guard: &RepoGuard,
    row: &mut Registration,
    state: &Snapshot,
    policy: RemovePolicy,
) -> Result<RemoveWorktreeOutcome, CoreError> {
    let home = &inner.config().home;
    super::swarm::check_unowned(home, row)?;
    row.removing = true;
    row.error = None;
    row.save(home, guard)?;
    // 分支保留与 --force 分离。保留分支时仍须由 Git 执行非强制移除。
    let result = git_ops::remove(row, state, policy).await;
    if let Err(error) = &result {
        row.removing = !row.path.try_exists().unwrap_or(true);
        row.error = Some(error.to_string());
        row.save(home, guard)?;
    }
    result
}

pub(crate) async fn cleaned(
    inner: &CoreInner,
    id: &str,
    mut wt: SessionWorktreeMeta,
) -> Result<moc_protocol::SessionInfo, CoreError> {
    wt.status = SessionWorktreeStatus::Cleaned;
    wt.prepare_error = None;
    inner
        .sessions
        .update_worktree(id, wt.path.clone(), Some(wt))
        .await
}

/// 只有本次为历史回写临时取得的租约需要释放。任何失败或任务取消也必须释放。
struct TemporaryLeases<'a> {
    inner: &'a CoreInner,
    acquired: Vec<(String, std::sync::Weak<SessionRecord>)>,
}
impl Drop for TemporaryLeases<'_> {
    fn drop(&mut self) {
        for (sid, weak) in &self.acquired {
            if let Some(record) = weak.upgrade() {
                self.inner.sessions.finish_temporary(sid, &record);
            }
        }
    }
}

pub(super) fn occupied(inner: &CoreInner, session: &WorktreeSessionRef, shutdown: bool) -> bool {
    if session.running {
        return true;
    }
    let local = inner.sessions.holds_write_lease(&session.session_id);
    if session.locked && !local {
        return true;
    }
    if shutdown {
        return false;
    }
    let subscribed = inner
        .session_hub_if_present(&session.session_id)
        .is_some_and(|hub| hub.has_subscribers());
    subscribed
        || (local
            && !inner
                .worktree_departures
                .lock()
                .contains(&session.session_id))
}

/// 批量操作按会话 ID 顺序尝试获取提示锁与磁盘租约，不在仓库锁内等待运行中的会话。
pub(super) async fn release_all(
    inner: &CoreInner,
    guard: &RepoGuard,
    row: &mut Registration,
    refs: &[WorktreeSessionRef],
    policy: RemovePolicy,
    shutdown: bool,
) -> Result<RemoveWorktreeOutcome, CoreError> {
    let home = &inner.config().home;
    super::swarm::check_unowned(home, row)?;
    let mut leases = TemporaryLeases {
        inner,
        acquired: Vec::new(),
    };
    let mut records = Vec::with_capacity(refs.len());
    for session in refs {
        let fresh = inner.sessions.get_loaded(&session.session_id).is_none();
        let record = inner.sessions.get(&session.session_id).await?;
        if fresh {
            leases
                .acquired
                .push((session.session_id.clone(), Arc::downgrade(&record)));
        }
        records.push(record);
    }
    let mut prompts = Vec::new();
    let mut gates = Vec::new();
    let mut updates = Vec::new();
    for (session, record) in refs.iter().zip(&records) {
        let id = &session.session_id;
        prompts.push(record.try_prompt_lock()?);
        let mut gate = record.lease_gate.try_lock().map_err(|_| invalid())?;
        if occupied(inner, session, shutdown) || busy(inner, id).await {
            return Err(CoreError::Session("会话仍在使用工作树".into()));
        }
        inner
            .sessions
            .acquire_locked(id, record, "moc-worktree", &mut gate)
            .await?;
        if gate.fault
            || !gate.disk.items.is_empty()
            || gate.current.is_some()
            || !gate.shells.is_empty()
        {
            return Err(CoreError::Session("会话队列尚有待处理的工作".into()));
        }
        let info = record.state.lock().await.session_info();
        if !associated(&info, &row.manifest.id) || info.updated_at_ms != session.updated_at_ms {
            return Err(CoreError::Session(
                "会话在清理前发生变更，等待重新核对".into(),
            ));
        }
        let wt = info.worktree.ok_or_else(invalid)?;
        Registration::for_session(home, &wt)?;
        updates.push((id, wt));
        gates.push(gate);
    }
    if foreign_creator(inner, row) {
        return Err(CoreError::Session("工作树创建者仍持有租约".into()));
    }
    let result = if row.removing && !row.path.try_exists()? && !row.path.is_symlink() {
        // 上次删除成功后写历史或注销中断，只补齐后半段，不再碰任何 Git 引用。
        RemoveWorktreeOutcome::default()
    } else {
        let state = inspect(row, false).await?;
        if !policy.force && !(state.reclaimable() || (policy.preserve_branch && !state.dirty())) {
            return Err(invalid());
        }
        remove(inner, guard, row, &state, policy).await?
    };
    for (id, wt) in updates {
        cleaned(inner, id, wt).await?;
    }
    row.forget(home, guard)?;
    Ok(result)
}

pub(crate) async fn manage(
    inner: &CoreInner,
    params: moc_protocol::WorkspaceWorktreeRemoveParams,
) -> Result<moc_protocol::WorkspaceWorktreeRemoveResult, RpcError> {
    let home = &inner.config().home;
    let repo = Path::new(&params.repo_root);
    let guard = RepoGuard::acquire(home, repo).await.map_err(to_rpc)?;
    let mut row = Registration::load(home, &params.worktree_id).map_err(to_rpc)?;
    if row.repo() != repo {
        return Err(to_rpc(invalid()));
    }
    super::swarm::check_unowned(home, &row).map_err(to_rpc)?;
    if let Some(keep) = params.keep {
        row.keep = keep;
        row.save(home, &guard).map_err(to_rpc)?;
        return Ok(moc_protocol::WorkspaceWorktreeRemoveResult {
            removed_dir: false,
            removed_branch: false,
            affected_sessions: Vec::new(),
        });
    }
    let refs = references(inner)
        .await
        .map_err(to_rpc)?
        .remove(&params.worktree_id)
        .unwrap_or_default();
    if foreign_creator(inner, &row) || refs.iter().any(|r| occupied(inner, r, false)) {
        return Err(RpcError::of(RpcErrorCode::SessionBusy));
    }
    let policy = RemovePolicy {
        force: params.force,
        delete_branch: params.delete_unmerged_branch,
        preserve_branch: params.preserve_branch,
    };
    confirm(&row, policy, "worktree_remove_confirm").await?;
    let outcome = release_all(inner, &guard, &mut row, &refs, policy, false)
        .await
        .map_err(to_rpc)?;
    Ok(moc_protocol::WorkspaceWorktreeRemoveResult {
        removed_dir: outcome.removed_dir,
        removed_branch: outcome.removed_branch,
        affected_sessions: refs.into_iter().map(|r| r.session_id).collect(),
    })
}
