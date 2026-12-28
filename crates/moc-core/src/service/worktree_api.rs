//! 受管 Git Worktree 的 6 个 JSON-RPC 服务端处理器。

use std::path::PathBuf;

use moc_i18n::t;
use moc_protocol::methods::{
    SessionDeleteParams, SessionUpdate, SessionWorktreeMeta, SessionWorktreeStatus,
    WorktreeDeleteAction, WorktreePrepareDecision, WorkspaceWorktreeCleanParams,
    WorkspaceWorktreeCleanResult, WorkspaceWorktreeGcParams, WorkspaceWorktreeGcResult,
    WorkspaceWorktreeListParams, WorkspaceWorktreeListResult,
    WorkspaceWorktreePrepareActionParams, WorkspaceWorktreePrepareActionResult,
    WorkspaceWorktreeRecreateParams, WorkspaceWorktreeRecreateResult,
    WorkspaceWorktreeRemoveParams, WorkspaceWorktreeRemoveResult,
};
use moc_protocol::{RequestContext, RpcError, RpcErrorCode};
use serde_json::json;

use super::errors::write_lease_error;
use super::{Core, invalid_params, session_api, to_rpc};
use crate::worktree::{gc, git_ops, hydrate};

pub(super) async fn workspace_worktree_list(
    core: &Core,
    params: WorkspaceWorktreeListParams,
) -> Result<WorkspaceWorktreeListResult, RpcError> {
    gc::list_worktrees(&core.inner, &params)
        .await
        .map_err(to_rpc)
}

pub(super) async fn workspace_worktree_prepare_action(
    core: &Core,
    ctx: RequestContext,
    params: WorkspaceWorktreePrepareActionParams,
) -> Result<WorkspaceWorktreePrepareActionResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let info = record.state.lock().await.session_info();
    let Some(mut wt) = info.worktree.clone() else {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    };
    if !wt.managed {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    }

    match params.action {
        WorktreePrepareDecision::RollbackDelete => {
            session_api::session_delete(
                core,
                ctx,
                SessionDeleteParams {
                    session_id: params.session_id,
                    worktree_action: WorktreeDeleteAction::ForceRemoveWithBranch,
                },
            )
            .await?;
            Ok(WorkspaceWorktreePrepareActionResult {
                session: None,
                deleted: true,
            })
        }
        WorktreePrepareDecision::IgnoreAndContinue => {
            core.inner
                .sessions
                .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
                .await
                .map_err(|err| write_lease_error(core, &params.session_id, &record, err))?;
            wt.status = SessionWorktreeStatus::Active;
            wt.prepare_error = None;
            let updated = core
                .inner
                .sessions
                .update_worktree(&params.session_id, info.cwd.clone(), Some(wt))
                .await
                .map_err(to_rpc)?;
            Ok(WorkspaceWorktreePrepareActionResult {
                session: Some(updated),
                deleted: false,
            })
        }
        WorktreePrepareDecision::Retry => {
            core.inner
                .sessions
                .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
                .await
                .map_err(|err| write_lease_error(core, &params.session_id, &record, err))?;
            let repo_root = PathBuf::from(&wt.repo_root);
            let wt_root = PathBuf::from(&wt.path);
            let config = core.inner.project_config(&wt_root).map_err(to_rpc)?;
            let hub = core.inner.session_hub_if_present(&params.session_id);
            let res = hydrate::hydrate_worktree(&repo_root, &wt_root, &config, |progress| {
                if let Some(ref hub) = hub {
                    hub.publish(
                        None,
                        SessionUpdate::WorktreePrepareProgress {
                            phase: progress.phase,
                            detail: progress.detail,
                            done: false,
                            error: None,
                        },
                    );
                }
            })
            .await;

            match res {
                Ok(()) => {
                    wt.status = SessionWorktreeStatus::Active;
                    wt.prepare_error = None;
                    if let Some(ref hub) = hub {
                        hub.publish(
                            None,
                            SessionUpdate::WorktreePrepareProgress {
                                phase: t!("core.worktree.phase_ready").into_owned(),
                                detail: None,
                                done: true,
                                error: None,
                            },
                        );
                    }
                }
                Err(err) => {
                    wt.status = SessionWorktreeStatus::PrepareFailed;
                    wt.prepare_error = Some(err.to_string());
                    if let Some(ref hub) = hub {
                        hub.publish(
                            None,
                            SessionUpdate::WorktreePrepareProgress {
                                phase: err.phase.clone(),
                                detail: None,
                                done: true,
                                error: Some(err.to_string()),
                            },
                        );
                    }
                }
            }
            let updated = core
                .inner
                .sessions
                .update_worktree(&params.session_id, info.cwd.clone(), Some(wt))
                .await
                .map_err(to_rpc)?;
            Ok(WorkspaceWorktreePrepareActionResult {
                session: Some(updated),
                deleted: false,
            })
        }
    }
}

pub(super) async fn workspace_worktree_clean(
    core: &Core,
    ctx: RequestContext,
    params: WorkspaceWorktreeCleanParams,
) -> Result<WorkspaceWorktreeCleanResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    if core.inner.operations.is_session_busy(&params.session_id) {
        return Err(RpcError::of(RpcErrorCode::SessionBusy));
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|err| write_lease_error(core, &params.session_id, &record, err))?;

    let info = record.state.lock().await.session_info();
    let Some(mut wt) = info.worktree.clone() else {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    };
    if !wt.managed {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    }

    // 若工作树已回收，幂等返回当前状态。
    if wt.status == SessionWorktreeStatus::Cleaned {
        return Ok(WorkspaceWorktreeCleanResult {
            session: info,
            removed_dir: false,
            removed_branch: false,
            shared_remaining: 0,
        });
    }

    // 检查是否被其他 fork 会话共享（引用计数保护）。
    let others = gc::referencing_sessions(&core.inner, &wt.id, Some(&params.session_id))
        .await
        .map_err(to_rpc)?;
    if !others.is_empty() {
        wt.status = SessionWorktreeStatus::Cleaned;
        wt.prepare_error = None;
        let updated = core
            .inner
            .sessions
            .update_worktree(&params.session_id, info.cwd.clone(), Some(wt))
            .await
            .map_err(to_rpc)?;
        return Ok(WorkspaceWorktreeCleanResult {
            session: updated,
            removed_dir: false,
            removed_branch: false,
            shared_remaining: others.len() as u32,
        });
    }

    let repo_root = PathBuf::from(&wt.repo_root);
    let wt_path = PathBuf::from(&wt.path);
    let state = git_ops::inspect_worktree_state(&repo_root, &wt_path, &wt.base_branch, &wt.branch)
        .await;
    let is_dirty = state.status.has_changes() || state.status.conflicted > 0;
    let has_unmerged = !state.merged && state.ahead > 0;
    if !params.force && state.exists && (is_dirty || has_unmerged) {
        return Err(
            RpcError::new(
                RpcErrorCode::InvalidRequest.code(),
                t!("core.worktree.err_dirty_or_unmerged").into_owned(),
            )
            .with_data(json!({
                "kind": "worktree_clean_confirm",
                "worktree_id": wt.id,
                "branch": state.current_branch.as_deref().unwrap_or(&wt.branch),
                "base_branch": wt.base_branch,
                "status": state.status,
                "ahead": state.ahead,
                "merged": state.merged,
            })),
        );
    }

    // 停掉该会话可能占用工作树目录的后台任务，避免 Windows/Linux 目录句柄占用。
    let runtime = core.inner.runtime(&params.session_id).await;
    runtime.jobs.kill_all().await;

    let outcome = git_ops::remove_worktree(
        &repo_root,
        &wt_path,
        &wt.base_branch,
        &wt.branch,
        params.force,
        params.delete_unmerged_branch,
    )
    .await
    .map_err(to_rpc)?;

    wt.status = SessionWorktreeStatus::Cleaned;
    wt.prepare_error = None;
    let updated = core
        .inner
        .sessions
        .update_worktree(&params.session_id, info.cwd.clone(), Some(wt))
        .await
        .map_err(to_rpc)?;

    Ok(WorkspaceWorktreeCleanResult {
        session: updated,
        removed_dir: outcome.removed_dir,
        removed_branch: outcome.removed_branch,
        shared_remaining: 0,
    })
}

pub(super) async fn workspace_worktree_recreate(
    core: &Core,
    ctx: RequestContext,
    params: WorkspaceWorktreeRecreateParams,
) -> Result<WorkspaceWorktreeRecreateResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    if core.inner.operations.is_session_busy(&params.session_id) {
        return Err(RpcError::of(RpcErrorCode::SessionBusy));
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|err| write_lease_error(core, &params.session_id, &record, err))?;

    let info = record.state.lock().await.session_info();
    let Some(mut wt) = info.worktree.clone() else {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    };

    let repo_root = PathBuf::from(&wt.repo_root);
    if params.switch_to_main {
        if !repo_root.is_dir() {
            return Err(invalid_params(
                t!("core.worktree.err_not_a_repo").into_owned(),
            ));
        }
        wt.status = SessionWorktreeStatus::DetachedMain;
        wt.prepare_error = None;
        let updated = core
            .inner
            .sessions
            .update_worktree(&params.session_id, wt.repo_root.clone(), Some(wt))
            .await
            .map_err(to_rpc)?;
        let runtime = core.inner.runtime(&params.session_id).await;
        runtime.anchors.invalidate_all();
        runtime.invalidate_context_files();
        return Ok(WorkspaceWorktreeRecreateResult { session: updated });
    }

    let config = core.inner.project_config(&repo_root).map_err(to_rpc)?;
    let created = git_ops::recreate_worktree(&repo_root, &config, &wt.id, &wt.base_branch, &wt.branch)
        .await
        .map_err(to_rpc)?;
    let wt_config = core.inner.project_config(&created.path).unwrap_or(config);
    let hub = core.inner.session_hub_if_present(&params.session_id);
    let hydrate_res = hydrate::hydrate_worktree(&created.repo_root, &created.path, &wt_config, |p| {
        if let Some(ref hub) = hub {
            hub.publish(
                None,
                SessionUpdate::WorktreePrepareProgress {
                    phase: p.phase,
                    detail: p.detail,
                    done: false,
                    error: None,
                },
            );
        }
    })
    .await;

    let (status, prepare_error) = match hydrate_res {
        Ok(()) => (SessionWorktreeStatus::Active, None),
        Err(err) => (SessionWorktreeStatus::PrepareFailed, Some(err.to_string())),
    };
    let next_meta = SessionWorktreeMeta {
        id: created.id,
        repo_root: created.repo_root.to_string_lossy().into_owned(),
        path: created.path.to_string_lossy().into_owned(),
        base_branch: created.base_branch,
        branch: created.branch,
        managed: true,
        status,
        prepare_error,
    };
    let next_cwd = next_meta.path.clone();
    let updated = core
        .inner
        .sessions
        .update_worktree(&params.session_id, next_cwd, Some(next_meta))
        .await
        .map_err(to_rpc)?;
    let runtime = core.inner.runtime(&params.session_id).await;
    runtime.anchors.invalidate_all();
    runtime.invalidate_context_files();

    Ok(WorkspaceWorktreeRecreateResult { session: updated })
}

pub(super) async fn workspace_worktree_remove(
    core: &Core,
    params: WorkspaceWorktreeRemoveParams,
) -> Result<WorkspaceWorktreeRemoveResult, RpcError> {
    let list = gc::list_worktrees(
        &core.inner,
        &WorkspaceWorktreeListParams {
            cwd: Some(params.repo_root.clone()),
            all_repos: true,
        },
    )
    .await
    .map_err(to_rpc)?;

    let Some(entry) = list
        .worktrees
        .into_iter()
        .find(|item| item.id == params.worktree_id)
    else {
        return Err(invalid_params(
            t!("core.worktree.err_not_found", id = &params.worktree_id).into_owned(),
        ));
    };

    if entry.locked {
        return Err(RpcError::new(
            RpcErrorCode::SessionBusy.code(),
            t!("core.worktree.err_locked_by_active").into_owned(),
        ));
    }

    let is_dirty = entry.status.has_changes() || entry.status.conflicted > 0;
    let has_unmerged = !entry.merged && entry.ahead > 0;
    if !params.force && entry.exists && (is_dirty || has_unmerged) {
        return Err(
            RpcError::new(
                RpcErrorCode::InvalidRequest.code(),
                t!("core.worktree.err_dirty_or_unmerged").into_owned(),
            )
            .with_data(json!({
                "kind": "worktree_remove_confirm",
                "worktree_id": entry.id,
                "branch": entry.branch,
                "base_branch": entry.base_branch,
                "status": entry.status,
                "ahead": entry.ahead,
                "merged": entry.merged,
            })),
        );
    }

    let repo_root = PathBuf::from(&entry.repo_root);
    let wt_path = PathBuf::from(&entry.path);
    let outcome = git_ops::remove_worktree(
        &repo_root,
        &wt_path,
        &entry.base_branch,
        &entry.branch,
        params.force,
        params.delete_unmerged_branch,
    )
    .await
    .map_err(to_rpc)?;

    let sids: Vec<String> = entry
        .sessions
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    let affected_sessions = gc::mark_sessions_cleaned(&core.inner, &entry.id, &sids).await;

    Ok(WorkspaceWorktreeRemoveResult {
        removed_dir: outcome.removed_dir,
        removed_branch: outcome.removed_branch,
        affected_sessions,
    })
}

pub(super) async fn workspace_worktree_gc(
    core: &Core,
    params: WorkspaceWorktreeGcParams,
) -> Result<WorkspaceWorktreeGcResult, RpcError> {
    gc::run_gc(&core.inner, &params).await.map_err(to_rpc)
}
