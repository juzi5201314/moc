//! Worktree 管理事件流：打开面板、加载列表、清理/重建/恢复与 `/new --worktree` 解析。

use moc_i18n::t;
use moc_protocol::methods::{
    SessionNewWorktreeSpec, SessionWorktreeStatus, WorkspaceWorktreeClean,
    WorkspaceWorktreeCleanParams, WorkspaceWorktreeGc, WorkspaceWorktreeGcParams,
    WorkspaceWorktreeList, WorkspaceWorktreeListParams, WorkspaceWorktreePrepareAction,
    WorkspaceWorktreePrepareActionParams, WorkspaceWorktreeRecreate,
    WorkspaceWorktreeRecreateParams, WorkspaceWorktreeRemove, WorkspaceWorktreeRemoveParams,
    WorktreePrepareDecision,
};

use crate::app::App;
use crate::modal::{Modal, WorktreesModalState};
use crate::protocol::{AppEvent, EmbeddedConnection};

/// 解析 `/new` 的 `--worktree [base] [--branch <name>] [--carry-dirty]` 参数。
pub(super) fn parse_new_worktree_args(
    rest: &str,
) -> Result<Option<SessionNewWorktreeSpec>, String> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut enabled = false;
    let mut base_branch: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut carry_dirty = false;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--worktree" | "-w" => {
                enabled = true;
                if let Some(&next) = tokens.get(i + 1)
                    && !next.starts_with('-')
                {
                    base_branch = Some(next.to_owned());
                    i += 1;
                }
            }
            "--branch" | "-b" => {
                enabled = true;
                let Some(&name) = tokens.get(i + 1) else {
                    return Err(t!("tui.worktree.new_usage").into_owned());
                };
                branch = Some(name.to_owned());
                i += 1;
            }
            "--carry-dirty" => {
                enabled = true;
                carry_dirty = true;
            }
            _ => return Err(t!("tui.worktree.new_usage").into_owned()),
        }
        i += 1;
    }
    Ok(enabled.then_some(SessionNewWorktreeSpec {
        base_branch,
        remote: false,
        branch,
        carry_dirty,
    }))
}

/// 当前会话所属的仓库根路径（工作树会话取 `repo_root`，否则取 `cwd` 或启动目录）。
pub(super) fn current_repo_cwd(app: &App) -> String {
    app.session
        .as_ref()
        .map(|session| {
            session
                .worktree
                .as_ref()
                .map(|wt| wt.repo_root.clone())
                .unwrap_or_else(|| session.cwd.clone())
        })
        .unwrap_or_else(|| app.startup_cwd.clone())
}

/// `/worktree` 命令入口：无参打开管理模态，带子命令时直接执行快捷操作。
pub(super) fn command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    match tokens.first().copied() {
        None | Some("list") => {
            let all_repos = tokens.iter().any(|tok| *tok == "--all");
            open_modal(app, connection, all_repos);
        }
        Some("gc") => {
            let all_repos = tokens.iter().any(|tok| *tok == "--all");
            let cwd = current_repo_cwd(app);
            run_gc(app, connection, cwd, all_repos);
        }
        Some("clean") => {
            let force = tokens.iter().any(|tok| *tok == "--force" || *tok == "-f");
            let delete_unmerged_branch = tokens
                .iter()
                .any(|tok| *tok == "-D" || *tok == "--delete-branch");
            clean_current(app, connection, force, delete_unmerged_branch);
        }
        Some("recreate") => recreate_current(app, connection, false),
        Some("main" | "switch-main") => recreate_current(app, connection, true),
        Some("retry") => prepare_action(app, connection, WorktreePrepareDecision::Retry),
        Some("ignore") => {
            prepare_action(app, connection, WorktreePrepareDecision::IgnoreAndContinue)
        }
        Some("rollback") => {
            prepare_action(app, connection, WorktreePrepareDecision::RollbackDelete)
        }
        _ => app.set_notice(t!("tui.worktree.cmd_usage")),
    }
}

pub(super) fn open_modal(app: &mut App, connection: &EmbeddedConnection, all_repos: bool) {
    let cwd = current_repo_cwd(app);
    app.set_modal(Some(Modal::Worktrees {
        state: Box::new(WorktreesModalState::loading(cwd.clone(), all_repos)),
    }));
    refresh_modal(app, connection, cwd, all_repos);
}

pub(super) fn refresh_modal(
    app: &App,
    connection: &EmbeddedConnection,
    cwd: String,
    all_repos: bool,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
                cwd: (!all_repos && !cwd.is_empty()).then_some(cwd),
                all_repos,
            })
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::WorktreesLoaded { all_repos, result });
    });
}

pub(super) fn clean_current(
    app: &mut App,
    connection: &EmbeddedConnection,
    force: bool,
    delete_unmerged_branch: bool,
) {
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    if session
        .worktree
        .as_ref()
        .is_none_or(|wt| !wt.managed || wt.status != SessionWorktreeStatus::Active)
    {
        app.set_notice(t!("tui.worktree.no_active_worktree"));
        return;
    }
    let session_id = session.id.clone();
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<WorkspaceWorktreeClean>(WorkspaceWorktreeCleanParams {
                session_id,
                force,
                delete_unmerged_branch,
            })
            .await
        {
            Ok(result) => {
                let _ = events.send(AppEvent::WorktreeSessionUpdated {
                    session: result.session,
                    notice: t!("tui.worktree.cleaned_notice").into_owned(),
                });
            }
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.worktree.action_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

pub(super) fn recreate_current(
    app: &mut App,
    connection: &EmbeddedConnection,
    switch_to_main: bool,
) {
    let Some(session_id) = app.session.as_ref().map(|s| s.id.clone()) else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<WorkspaceWorktreeRecreate>(WorkspaceWorktreeRecreateParams {
                session_id,
                switch_to_main,
            })
            .await
        {
            Ok(result) => {
                let notice = if switch_to_main {
                    t!("tui.worktree.switched_main_notice").into_owned()
                } else {
                    t!("tui.worktree.recreated_notice").into_owned()
                };
                let _ = events.send(AppEvent::WorktreeSessionUpdated {
                    session: result.session,
                    notice,
                });
            }
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.worktree.action_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

pub(super) fn prepare_action(
    app: &mut App,
    connection: &EmbeddedConnection,
    action: WorktreePrepareDecision,
) {
    let Some(session_id) = app.session.as_ref().map(|s| s.id.clone()) else {
        app.set_notice(t!("tui.common.no_session"));
        return;
    };
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        match client
            .call::<WorkspaceWorktreePrepareAction>(WorkspaceWorktreePrepareActionParams {
                session_id: session_id.clone(),
                action,
            })
            .await
        {
            Ok(result) => {
                if result.deleted {
                    let _ = events.send(AppEvent::WorktreeRolledBack {
                        deleted_session_id: session_id,
                    });
                } else if let Some(session) = result.session {
                    let notice = match session.worktree.as_ref().map(|w| w.status) {
                        Some(SessionWorktreeStatus::PrepareFailed) => t!(
                            "tui.worktree.prepare_failed_banner_fmt",
                            err = session
                                .worktree
                                .as_ref()
                                .and_then(|w| w.prepare_error.as_deref())
                                .unwrap_or("")
                        )
                        .into_owned(),
                        _ => t!("tui.worktree.recreated_notice").into_owned(),
                    };
                    let _ = events.send(AppEvent::WorktreeSessionUpdated { session, notice });
                }
            }
            Err(error) => {
                let _ = events.send(AppEvent::Notice(
                    t!("tui.worktree.action_failed_fmt", err = error.to_string()).into_owned(),
                ));
            }
        }
    });
}

pub(super) fn remove_entry(
    app: &App,
    connection: &EmbeddedConnection,
    repo_root: String,
    worktree_id: String,
    force: bool,
    delete_unmerged_branch: bool,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<WorkspaceWorktreeRemove>(WorkspaceWorktreeRemoveParams {
                repo_root,
                worktree_id,
                force,
                delete_unmerged_branch,
            })
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::WorktreeRemoved(result));
    });
}

pub(super) fn run_gc(
    app: &App,
    connection: &EmbeddedConnection,
    cwd: String,
    all_repos: bool,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
                cwd: (!all_repos && !cwd.is_empty()).then_some(cwd),
                all_repos,
                dry_run: false,
                include_unexpired_clean: true,
            })
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::WorktreeGcCompleted(result));
    });
}
