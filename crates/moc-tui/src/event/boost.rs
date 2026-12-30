//! 单次接力沿用会话的进度、权限与操作回执；恢复操作只对弹窗打开时的任务有效。
use crate::app::App;
use crate::protocol::{AppEvent, EmbeddedConnection};
use crate::widgets::prompt::PromptState;
use moc_i18n::t;
use moc_protocol::methods::*;

pub enum Reply {
    Created(
        Result<String, moc_protocol::RpcCallError>,
        PromptState,
        Vec<InputPart>,
    ),
    Choose {
        session: String,
        task: String,
        action: Action,
    },
}

pub enum Action {
    Resume,
    Confirm,
    Abandon,
}

pub(crate) fn label(summary: &BoostSummary) -> String {
    let Some(kind) = summary.kind else {
        return "Boost · Route".into();
    };
    let mut round = summary.round.to_string();
    if summary.max_rounds > 0 {
        round.push_str(&format!("/{}", summary.max_rounds));
    }
    format!("Boost · {kind:?} · {round} · {:?}", summary.phase)
}

pub(super) fn update(app: &mut App, session: &str, summary: Option<BoostSummary>) {
    if let Some(summary) = summary {
        app.boost_drafts.remove(session);
        app.boosts.insert(session.into(), summary);
    } else {
        app.boosts.remove(session);
    }
}

pub(super) fn hint(app: &mut App) {
    if !app.read_only
        && let Some(summary) = app.boost().filter(|s| s.suspended.is_some())
    {
        app.set_notice(t!("tui.cmd.boost_paused", label = label(summary)).into_owned());
    }
}

pub(super) fn command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    if app.read_only {
        app.set_notice(t!("tui.queue.read_only"));
        return;
    }
    if app.boost().is_some_and(|s| s.suspended.is_some()) {
        if rest.is_empty() && !app.prompt.has_attached_images() {
            if app.prompt_text().trim() == "/boost" {
                app.prompt.take_draft();
            }
            menu(app, false);
        } else {
            hint(app);
        }
    } else if rest.is_empty() {
        app.set_notice(t!("tui.cmd.boost_usage"));
    } else if app.boost().is_some() || app.busy() {
        app.set_notice(t!("tui.cmd.busy_fmt", cmd = "boost"));
    } else {
        submit(app, connection, PromptState::from_text(rest.into()));
    }
}

pub(crate) fn restore(app: &mut App, mut draft: PromptState) {
    draft.replace_range(0..0, "/boost ", false);
    if app.prompt.is_empty() {
        app.prompt.restore_draft(draft);
    } else if app.prompt_stash.is_none() {
        app.prompt_stash = Some(draft);
    }
}

pub(super) fn submit(app: &mut App, connection: &EmbeddedConnection, draft: PromptState) {
    let input = draft.preview_parts();
    if !input
        .iter()
        .any(|p| matches!(p, InputPart::Text {text} if !text.trim().is_empty()))
    {
        restore(app, draft);
        app.set_notice(t!("tui.cmd.boost_usage"));
        return;
    }
    let Some(session) = app.session.as_ref().map(|s| s.id.clone()) else {
        let client = connection.client.clone();
        let events = app.events.clone();
        let yolo = app.preferences.yolo;
        app.prompt_running = true;
        moc_shared::task::spawn(async move {
            let result = super::bootstrap::create_attached(&client, &events, yolo).await;
            let _ = events.send(AppEvent::Boost(Box::new(Reply::Created(
                result, draft, input,
            ))));
        });
        return;
    };
    send(app, connection, session, draft, input);
}

fn send(
    app: &mut App,
    connection: &EmbeddedConnection,
    session: String,
    draft: PromptState,
    input: Vec<InputPart>,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    app.boost_drafts.insert(session.clone(), draft);
    app.inflight_prompts.insert(session.clone());
    app.prompt_running = true;
    moc_shared::task::spawn(async move {
        let result = client
            .call::<BoostStart>(BoostStartParams {
                session_id: session.clone(),
                input,
            })
            .await
            .map(|_| ())
            .map_err(Into::into);
        let _ = events.send(AppEvent::PromptReturned { session, result });
    });
}

fn menu(app: &mut App, confirm: bool) {
    let (Some(info), Some(summary)) = (app.session.as_ref(), app.boost()) else {
        return;
    };
    let session = info.id.clone();
    let task = summary.task_id.clone();
    let first = if confirm {
        t!("tui.cmd.boost_cancel")
    } else {
        t!("tui.cmd.boost_resume")
    };
    let abandon = t!("tui.cmd.boost_abandon");
    let question = if confirm {
        t!("tui.cmd.boost_confirm").into_owned()
    } else {
        label(summary)
    };
    let options = [&first, &abandon]
        .into_iter()
        .map(|label| AskOption {
            label: label.to_string(),
            description: None,
            preview: None,
            tag: None,
        })
        .collect();
    let params = AskParams {
        session_id: session.clone(),
        prompt_id: task.clone(),
        request_id: format!("boost-{task}"),
        questions: vec![AskQuestion {
            id: "boost".into(),
            question,
            header: Some("Boost".into()),
            multi: false,
            recommended: vec![],
            options,
        }],
    };
    let (reply, rx) = tokio::sync::oneshot::channel();
    let events = app.events.clone();
    super::apply_request_modal(app, AppEvent::Ask { params, reply });
    moc_shared::task::spawn(async move {
        let Ok(Ok(result)) = rx.await else { return };
        let Some(selected) = result.answers.first().and_then(|a| a.selected.first()) else {
            return;
        };
        let action = if selected == abandon.as_ref() {
            if confirm {
                Action::Abandon
            } else {
                Action::Confirm
            }
        } else if !confirm && selected == first.as_ref() {
            Action::Resume
        } else {
            return;
        };
        let _ = events.send(AppEvent::Boost(Box::new(Reply::Choose {
            session,
            task,
            action,
        })));
    });
}

pub(super) fn apply(app: &mut App, connection: &EmbeddedConnection, reply: Reply) {
    match reply {
        Reply::Created(result, draft, input) => {
            app.prompt_running = false;
            match result {
                Ok(session) if app.session.as_ref().is_some_and(|s| s.id == session) => {
                    send(app, connection, session, draft, input)
                }
                Ok(_) => restore(app, draft),
                Err(err) => {
                    restore(app, draft);
                    app.set_error_notice(err.to_string());
                }
            }
        }
        Reply::Choose {
            session,
            task,
            action,
        } => {
            if app.busy()
                || app.read_only
                || app.session.as_ref().is_none_or(|s| s.id != session)
                || app
                    .boost()
                    .is_none_or(|b| b.task_id != task || b.suspended.is_none())
            {
                return;
            }
            match action {
                Action::Resume => super::commands::retry(app, connection),
                Action::Confirm => menu(app, true),
                Action::Abandon => {
                    let events = app.events.clone();
                    let client = connection.client.clone();
                    moc_shared::task::spawn(async move {
                        if let Err(err) = client
                            .call::<BoostAbandon>(BoostAbandonParams {
                                session_id: session,
                                task_id: task,
                            })
                            .await
                        {
                            let _ = events.send(AppEvent::Notice(err.to_string()));
                        }
                    });
                }
            }
        }
    }
}
