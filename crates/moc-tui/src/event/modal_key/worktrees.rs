//! `/worktree` 工作树管理模态的键盘交互。

use crossterm::event::{KeyCode, KeyModifiers};
use moc_i18n::t;
use moc_protocol::methods::{SessionWorktreeStatus, WorktreePrepareDecision};

use super::Actions;
use crate::app::App;
use crate::event::load_and_attach_session;
use crate::event::worktrees::{
    EntryAction, clean_current, prepare_action, recreate_current, refresh_modal, remove_entry,
    run_gc,
};
use crate::modal::{Modal, dirty_file_count};
use crate::protocol::{AppEvent, EmbeddedConnection};

pub(super) fn handle(
    app: &mut App,
    connection: &EmbeddedConnection,
    modifiers: KeyModifiers,
    code: KeyCode,
    actions: &mut Actions,
) -> bool {
    let current_wt_status = app
        .session
        .as_ref()
        .and_then(|s| s.worktree.as_ref())
        .map(|w| w.status);
    let events = app.events.clone();

    let Some(Modal::Worktrees { state }) = app.modal.as_mut() else {
        return false;
    };
    use moc_protocol::SwarmCleanupAction as Sweep;
    if let Some(result) = &state.sweep {
        match code {
            KeyCode::Esc => state.sweep = None,
            KeyCode::Up | KeyCode::Char('k') => {
                state.sweep_offset = state.sweep_offset.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.sweep_offset = state.sweep_offset.saturating_add(1)
            }
            KeyCode::Char('Y') if !state.loading && result.token.is_some() => {
                let Some(root) = &app.session else {
                    return true;
                };
                let params = moc_protocol::WorkspaceSwarmCleanupParams {
                    session_id: root.id.clone(),
                    action: Sweep::Confirm,
                    ids: result.items.iter().map(|i| i.id.clone()).collect(),
                    token: result.token.clone(),
                };
                state.sweep = None;
                state.loading = true;
                crate::event::worktrees::sweep(app, connection, params);
            }
            _ => (),
        }
        return true;
    }
    if state.pending_remove.is_none()
        && let Some(root) = app.session.as_ref()
        && modifiers.is_empty()
    {
        let selected = state.selected_entry().filter(|entry| entry.swarm.is_some());
        let request = match (code, selected) {
            (KeyCode::Char('a'), _) => Some((Sweep::Preview, state.swarm_ids(&root.id))),
            (KeyCode::Char('d'), Some(e)) => Some((Sweep::Preview, vec![e.id.clone()])),
            (KeyCode::Char('x'), Some(e)) => Some((Sweep::Recheck, vec![e.id.clone()])),
            (KeyCode::Char('p'), Some(e)) => Some((
                if e.kept { Sweep::Unkeep } else { Sweep::Keep },
                vec![e.id.clone()],
            )),
            (KeyCode::Char('b'), Some(_)) => return true,
            _ => None,
        };
        if let Some((action, ids)) = request {
            if !ids.is_empty() && !state.loading {
                state.loading = true;
                let params = moc_protocol::WorkspaceSwarmCleanupParams {
                    session_id: root.id.clone(),
                    action,
                    ids,
                    token: None,
                };
                crate::event::worktrees::sweep(app, connection, params);
            }
            return true;
        }
    }

    // 处于待确认强制删除状态时，优先响应 d / D / Esc。
    if let Some(idx) = state.pending_remove {
        match (code, modifiers) {
            (KeyCode::Char('d'), KeyModifiers::NONE) => {
                if let Some(entry) = state.entries.get(idx).cloned() {
                    state.pending_remove = None;
                    state.loading = true;
                    remove_entry(
                        app,
                        connection,
                        entry.repo_root,
                        entry.id,
                        EntryAction::Force {
                            delete_branch: false,
                        },
                    );
                }
                return true;
            }
            (KeyCode::Char('D'), KeyModifiers::SHIFT | KeyModifiers::NONE) => {
                if let Some(entry) = state.entries.get(idx).cloned() {
                    state.pending_remove = None;
                    state.loading = true;
                    remove_entry(
                        app,
                        connection,
                        entry.repo_root,
                        entry.id,
                        EntryAction::Force {
                            delete_branch: true,
                        },
                    );
                }
                return true;
            }
            (KeyCode::Esc, _) => {
                state.pending_remove = None;
                return true;
            }
            _ => {
                state.pending_remove = None;
            }
        }
    }

    match (code, modifiers) {
        (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
            state.selected = state.selected.saturating_sub(1);
            state.scroll.reveal_selection = true;
        }
        (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
            state.selected = (state.selected + 1).min(state.entries.len().saturating_sub(1));
            state.scroll.reveal_selection = true;
        }
        (KeyCode::Tab, _) => {
            state.all_repos = !state.all_repos;
            state.loading = true;
            state.error = None;
            state.selected = 0;
            state.offset = 0;
            let cwd = state.cwd.clone();
            let all_repos = state.all_repos;
            refresh_modal(app, connection, cwd, all_repos);
        }
        (KeyCode::Enter, KeyModifiers::NONE) => {
            let Some(entry) = state.selected_entry() else {
                return true;
            };
            let Some(session_ref) = entry.sessions.first() else {
                app.set_notice(t!("tui.worktree.no_linked_session"));
                return true;
            };
            let session_id = session_ref.session_id.clone();
            state.loading = true;
            let client = connection.client.clone();
            moc_shared::task::spawn(async move {
                let first =
                    load_and_attach_session(&client, &events, session_id.clone(), false).await;
                let (loaded, read_only) = match first {
                    Ok(loaded) => (Ok(loaded), false),
                    Err(error)
                        if error.code()
                            == Some(moc_protocol::RpcErrorCode::SessionLocked.code()) =>
                    {
                        let retry =
                            load_and_attach_session(&client, &events, session_id, true).await;
                        (retry, true)
                    }
                    Err(error) => (Err(error), false),
                };
                match loaded {
                    Ok(loaded) => {
                        let before_entry_id = loaded.entries.first().map(|entry| entry.id.clone());
                        let _ = events.send(AppEvent::Loaded(
                            loaded.session,
                            loaded.user_image_count,
                            crate::transcript_restore::blocks_from_entries_with_children(
                                &loaded.entries,
                                &loaded.child_calls,
                            ),
                            loaded.truncated,
                            before_entry_id,
                            loaded.todos,
                            read_only,
                            loaded.goal,
                        ));
                    }
                    Err(error) => {
                        let _ = events.send(AppEvent::PickerError(
                            t!("tui.event.session_load_failed_fmt", err = error.to_string())
                                .into_owned(),
                        ));
                    }
                }
            });
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) => {
            clean_current(app, connection, false, false, false);
        }
        (KeyCode::Char('p' | 'b'), KeyModifiers::NONE) => {
            let Some(entry) = state.selected_entry().cloned() else {
                return true;
            };
            let action = if code == KeyCode::Char('p') {
                EntryAction::Keep(!entry.kept)
            } else {
                if app
                    .session
                    .as_ref()
                    .and_then(|s| s.worktree.as_ref())
                    .is_some_and(|wt| wt.id == entry.id)
                {
                    clean_current(app, connection, false, false, true);
                    return true;
                }
                EntryAction::Release
            };
            state.loading = true;
            remove_entry(app, connection, entry.repo_root, entry.id, action);
        }
        (KeyCode::Char('d'), KeyModifiers::NONE) => {
            let Some(entry) = state.selected_entry().cloned() else {
                return true;
            };
            let needs_confirm =
                dirty_file_count(&entry.status) > 0 || (entry.ahead > 0 && !entry.merged);
            if needs_confirm {
                state.pending_remove = Some(state.selected);
            } else {
                state.loading = true;
                remove_entry(
                    app,
                    connection,
                    entry.repo_root,
                    entry.id,
                    EntryAction::Remove,
                );
            }
        }
        (KeyCode::Char('g'), KeyModifiers::NONE) => {
            state.loading = true;
            let cwd = state.cwd.clone();
            let all_repos = state.all_repos;
            run_gc(app, connection, cwd, all_repos, false);
        }
        (KeyCode::Char('r'), KeyModifiers::NONE) => match current_wt_status {
            Some(SessionWorktreeStatus::PrepareFailed) => {
                prepare_action(app, connection, WorktreePrepareDecision::Retry);
                actions.close = true;
            }
            Some(SessionWorktreeStatus::Cleaned) => {
                recreate_current(app, connection, false);
                actions.close = true;
            }
            _ => {
                state.loading = true;
                let cwd = state.cwd.clone();
                let all_repos = state.all_repos;
                refresh_modal(app, connection, cwd, all_repos);
            }
        },
        (KeyCode::Char('i'), KeyModifiers::NONE)
            if current_wt_status == Some(SessionWorktreeStatus::PrepareFailed) =>
        {
            prepare_action(app, connection, WorktreePrepareDecision::IgnoreAndContinue);
            actions.close = true;
        }
        (KeyCode::Char('x'), KeyModifiers::NONE)
            if current_wt_status == Some(SessionWorktreeStatus::PrepareFailed) =>
        {
            prepare_action(app, connection, WorktreePrepareDecision::RollbackDelete);
            actions.close = true;
        }
        (KeyCode::Char('m'), KeyModifiers::NONE)
            if current_wt_status == Some(SessionWorktreeStatus::Cleaned) =>
        {
            recreate_current(app, connection, true);
            actions.close = true;
        }
        (KeyCode::Esc, _) | (KeyCode::Char('q'), KeyModifiers::NONE) => {
            actions.close = true;
        }
        _ => {}
    }
    true
}
