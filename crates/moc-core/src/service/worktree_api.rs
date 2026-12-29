//! 受管 Git Worktree 的 6 个 JSON-RPC 服务端处理器。

use std::path::PathBuf;

use moc_i18n::t;
use moc_protocol::methods::{
    SessionDeleteParams, SessionUpdate, SessionWorktreeMeta, SessionWorktreeStatus,
    WorkspaceWorktreeCleanParams, WorkspaceWorktreeCleanResult, WorkspaceWorktreeGcParams,
    WorkspaceWorktreeGcResult, WorkspaceWorktreeListParams, WorkspaceWorktreeListResult,
    WorkspaceWorktreePrepareActionParams, WorkspaceWorktreePrepareActionResult,
    WorkspaceWorktreeRecreateParams, WorkspaceWorktreeRecreateResult,
    WorkspaceWorktreeRemoveParams, WorkspaceWorktreeRemoveResult, WorktreeDeleteAction,
    WorktreePrepareDecision,
};
use moc_protocol::{RequestContext, RpcError, RpcErrorCode};

use super::errors::write_lease_error;
use super::{Core, invalid_params, session_api, to_rpc};
use crate::worktree::{
    gc, git_ops, hydrate, lifecycle,
    registry::{Registration, RepoGuard},
};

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
    if params.action == WorktreePrepareDecision::RollbackDelete {
        session_api::delete_session(
            core,
            ctx,
            SessionDeleteParams {
                session_id: params.session_id,
                worktree_action: WorktreeDeleteAction::Default,
            },
            true,
        )
        .await?;
        return Ok(WorkspaceWorktreePrepareActionResult {
            session: None,
            deleted: true,
        });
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
    let Some(mut wt) = info
        .worktree
        .filter(|wt| wt.managed && wt.status == SessionWorktreeStatus::PrepareFailed)
    else {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    };
    let (guard, mut row) = lifecycle::lock_session(&core.inner, &wt)
        .await
        .map_err(to_rpc)?;
    match params.action {
        WorktreePrepareDecision::RollbackDelete => unreachable!(),
        WorktreePrepareDecision::IgnoreAndContinue => {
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
            if lifecycle::other_references(&core.inner, &row, &params.session_id)
                .await
                .map_err(to_rpc)?
                > 0
            {
                return Err(RpcError::of(RpcErrorCode::SessionBusy));
            }

            let wt_root = PathBuf::from(&wt.path);
            let config = core.inner.project_config(&wt_root).map_err(to_rpc)?;
            let hub = core.inner.session_hub_if_present(&params.session_id);
            let res = hydrate::hydrate_worktree(&guard, &mut row, &config, |progress| {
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
    let Some(wt) = info.worktree.clone() else {
        return Err(invalid_params(
            t!("core.worktree.err_not_managed").into_owned(),
        ));
    };
    if !wt.managed || wt.status == SessionWorktreeStatus::DetachedMain {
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

    let (guard, mut row) = lifecycle::lock_session(&core.inner, &wt)
        .await
        .map_err(to_rpc)?;
    let remaining = lifecycle::other_references(&core.inner, &row, &params.session_id)
        .await
        .map_err(to_rpc)?;
    let mut outcome = git_ops::RemoveWorktreeOutcome::default();
    if remaining == 0 {
        let policy = lifecycle::RemovePolicy {
            force: params.force,
            delete_branch: params.delete_unmerged_branch,
            preserve_branch: params.preserve_branch,
        };
        lifecycle::confirm(&row, policy, "worktree_clean_confirm").await?;
        core.inner
            .runtime(&params.session_id)
            .await
            .jobs
            .kill_all()
            .await;
        outcome = lifecycle::remove_for_session(
            &core.inner,
            &guard,
            &mut row,
            policy,
            "worktree_clean_confirm",
        )
        .await?;
    }
    let updated = lifecycle::cleaned(&core.inner, &params.session_id, wt)
        .await
        .map_err(to_rpc)?;
    if remaining == 0 {
        row.forget(&core.inner.config().home, &guard)
            .map_err(to_rpc)?;
    }
    Ok(WorkspaceWorktreeCleanResult {
        session: updated,
        removed_dir: outcome.removed_dir,
        removed_branch: outcome.removed_branch,
        shared_remaining: remaining,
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

    if !wt.managed || wt.status != SessionWorktreeStatus::Cleaned {
        return Err(RpcError::of(RpcErrorCode::InvalidRequest));
    }
    let repo_root = PathBuf::from(&wt.repo_root);
    let home = &core.inner.config().home;
    let guard = RepoGuard::acquire(home, &repo_root).await.map_err(to_rpc)?;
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

    // 共享引用仍在时仅恢复连接，不重复执行 setup、更不修改目录。
    if let Ok(row) = Registration::for_session(home, &wt) {
        if row.removing
            || lifecycle::other_references(&core.inner, &row, &params.session_id)
                .await
                .map_err(to_rpc)?
                == 0
        {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        row.verify().map_err(to_rpc)?;
        wt.status = SessionWorktreeStatus::Active;
        let updated = core
            .inner
            .sessions
            .update_worktree(&params.session_id, wt.path.clone(), Some(wt))
            .await
            .map_err(to_rpc)?;
        return Ok(WorkspaceWorktreeRecreateResult { session: updated });
    }
    if !matches!(std::fs::symlink_metadata(&wt.path),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
    {
        return Err(RpcError::of(RpcErrorCode::InvalidRequest));
    }
    let config = core.inner.project_config(&repo_root).map_err(to_rpc)?;
    let spec = moc_protocol::SessionNewWorktreeSpec {
        base_branch: Some(wt.base_branch.clone()),
        branch: Some(wt.branch.clone()),
        ..Default::default()
    };
    let mut created = git_ops::create_worktree(&guard, &config, &spec, Some(&wt))
        .await
        .map_err(to_rpc)?;
    created.creator_lock = Some(record.paths.lock_file(&params.session_id));
    created.save(home, &guard).map_err(to_rpc)?;
    let wt_config = core.inner.project_config(&created.path).map_err(to_rpc)?;
    let hub = core.inner.session_hub_if_present(&params.session_id);
    let hydrate_res = hydrate::hydrate_worktree(&guard, &mut created, &wt_config, |p| {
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
        id: created.manifest.id,
        repo_root: created.manifest.repo_root,
        path: created.path.to_string_lossy().into_owned(),
        base_branch: created.manifest.base_branch,
        branch: created.manifest.branch,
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
    lifecycle::manage(&core.inner, params).await
}

pub(super) async fn workspace_worktree_gc(
    core: &Core,
    params: WorkspaceWorktreeGcParams,
) -> Result<WorkspaceWorktreeGcResult, RpcError> {
    gc::run_gc(&core.inner, &params).await.map_err(to_rpc)
}
