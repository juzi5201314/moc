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
        Some("gc") => match gc_options(&tokens[1..]) {
            Some((all, preview)) => run_gc(app, connection, current_repo_cwd(app), all, preview),
            None => app.set_notice(t!("tui.worktree.cmd_usage")),
        },
        Some("clean") => {
            let force = tokens.iter().any(|tok| *tok == "--force" || *tok == "-f");
            let delete_unmerged_branch = tokens
                .iter()
                .any(|tok| *tok == "-D" || *tok == "--delete-branch");
            clean_current(
                app,
                connection,
                force,
                delete_unmerged_branch,
                tokens.contains(&"--keep-branch"),
            );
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
    preserve_branch: bool,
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
                preserve_branch,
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

pub(super) enum EntryAction {
    Remove,
    Force { delete_branch: bool },
    Release,
    Keep(bool),
}

pub(super) fn remove_entry(
    app: &App,
    connection: &EmbeddedConnection,
    repo_root: String,
    worktree_id: String,
    action: EntryAction,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<WorkspaceWorktreeRemove>(WorkspaceWorktreeRemoveParams {
                repo_root,
                worktree_id,
                force: matches!(action, EntryAction::Force { .. }),
                delete_unmerged_branch: matches!(
                    action,
                    EntryAction::Force {
                        delete_branch: true
                    }
                ),
                preserve_branch: matches!(action, EntryAction::Release),
                keep: if let EntryAction::Keep(keep) = action {
                    Some(keep)
                } else {
                    None
                },
            })
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::WorktreeRemoved(result));
    });
}

pub(super) fn sweep(
    app: &App,
    connection: &EmbeddedConnection,
    params: moc_protocol::WorkspaceSwarmCleanupParams,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let session_id = params.session_id.clone();
        let action = params.action;
        let result = client
            .call::<moc_protocol::WorkspaceSwarmCleanup>(params)
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::SwarmCleanup {
            session_id,
            action,
            result,
        });
    });
}

pub(super) fn sweep_result(
    app: &mut App,
    connection: &EmbeddedConnection,
    root: &str,
    action: moc_protocol::SwarmCleanupAction,
    result: anyhow::Result<moc_protocol::WorkspaceSwarmCleanupResult>,
) {
    if !app.session.as_ref().is_some_and(|s| s.id == root) {
        return;
    }
    check(app, connection);
    let Some(Modal::Worktrees { state }) = app.modal.as_mut() else {
        return;
    };
    state.loading = false;
    match result {
        Err(error) => state.error = Some(error.to_string()),
        Ok(res) => {
            state.apply_sweep(res);
            if action != moc_protocol::SwarmCleanupAction::Preview {
                let (cwd, all) = (state.cwd.clone(), state.all_repos);
                refresh_modal(app, connection, cwd, all);
            }
        }
    }
}

fn gc_options(flags: &[&str]) -> Option<(bool, bool)> {
    flags
        .iter()
        .all(|arg| matches!(*arg, "--all" | "--dry-run"))
        .then(|| (flags.contains(&"--all"), flags.contains(&"--dry-run")))
}

pub(super) fn run_gc(
    app: &App,
    connection: &EmbeddedConnection,
    cwd: String,
    all_repos: bool,
    dry_run: bool,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<WorkspaceWorktreeGc>(WorkspaceWorktreeGcParams {
                cwd: (!all_repos && !cwd.is_empty()).then_some(cwd),
                all_repos,
                dry_run,
                include_unexpired_clean: true,
            })
            .await
            .map_err(Into::into);
        let _ = events.send(AppEvent::WorktreeGcCompleted(result));
    });
}

pub(super) fn check(app: &App, connection: &EmbeddedConnection) {
    let client = connection.client.clone();
    let events = app.events.clone();
    let cwd = current_repo_cwd(app);
    moc_shared::task::spawn(async move {
        if let Ok(list) = client
            .call::<WorkspaceWorktreeList>(WorkspaceWorktreeListParams {
                cwd: Some(cwd),
                all_repos: true,
            })
            .await
        {
            let _ = events.send(AppEvent::WorktreeOverview(Box::new(list)));
        }
    });
}

pub(super) fn overview(app: &mut App, list: moc_protocol::WorkspaceWorktreeListResult) {
    let warnings = list.warnings;
    let size = crate::modal::format_worktree_bytes;
    let current = app
        .session
        .as_ref()
        .and_then(|s| s.worktree.as_ref())
        .filter(|wt| wt.status == SessionWorktreeStatus::Active);
    let entry = list
        .worktrees
        .iter()
        .find(|row| current.is_some_and(|wt| wt.id == row.id) && !row.kept);
    let own = list
        .worktrees
        .iter()
        .filter(|row| {
            row.swarm.as_ref().is_some_and(|owner| {
                !owner.transferred
                    && matches!(owner.state.as_str(), "leftover" | "removing")
                    && app
                        .session
                        .as_ref()
                        .is_some_and(|s| s.id == owner.session_id)
            })
        })
        .fold((0usize, 0u64), |(n, bytes), row| {
            (n + 1, bytes.saturating_add(row.disk_bytes))
        });
    let reminder = if own.0 > 0 {
        Some(t!("tui.worktree.swarm_left_fmt", n = own.0, size = size(own.1)).into_owned())
    } else if let Some(row) = entry.filter(|row| row.merged || row.cleanup_error.is_some()) {
        Some(if row.merged && row.can_release && row.auto_gc {
            t!("tui.worktree.merged_fmt", size = size(row.disk_bytes)).into_owned()
        } else {
            t!("tui.worktree.inspect").into_owned()
        })
    } else if warnings.attention_count > 0 || warnings.disk_exceeded || warnings.repo_count_exceeded
    {
        Some(
            t!(
                "tui.worktree.pressure_fmt",
                n = list.worktrees.len(),
                size = size(warnings.total_disk_bytes),
                freed = size(warnings.cleanable_bytes)
            )
            .into_owned(),
        )
    } else {
        None
    };
    if reminder != app.worktree_reminder
        && let Some(text) = &reminder
    {
        app.set_notice(text.clone());
    }
    app.worktree_reminder = reminder;
    if warnings.last_gc_ms > app.worktree_report_ms {
        app.worktree_report_ms = warnings.last_gc_ms;
        app.set_notice(
            t!(
                "tui.worktree.gc_done_fmt",
                cleaned = warnings.last_gc_count,
                freed = size(warnings.last_gc_bytes)
            )
            .into_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::gc_options;
    #[test]
    fn preview_never_becomes_a_destructive_gc() {
        assert_eq!(gc_options(&["--dry-run"]), Some((false, true)));
        assert_eq!(gc_options(&["--all", "--dry-run"]), Some((true, true)));
        assert_eq!(gc_options(&["--dryrun"]), None);
    }
}
