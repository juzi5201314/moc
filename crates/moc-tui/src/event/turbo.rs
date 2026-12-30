//! 从会话快照恢复进度；打开对比和按需获取差异不向模型发请求。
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
    View(String, TurboViewResult),
    Menu(String, TurboSummary, Action),
}

pub enum Action {
    Resume,
    Control(TurboAction),
    Open(Option<String>),
    Close,
}

pub(crate) fn label(s: &TurboSummary) -> String {
    let selected = s
        .candidates
        .iter()
        .filter(|v| v.status == TurboStatus::Selected)
        .count();
    format!(
        "Turbo · {:?} · {selected}/{}",
        s.phase,
        s.candidates
            .iter()
            .map(|v| &v.group)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    )
}

pub(super) fn update(app: &mut App, session: &str, summary: Option<TurboSummary>) {
    if let Some(s) = summary {
        app.turbo_drafts.remove(session);
        if app
            .turbos
            .get(session)
            .is_some_and(|old| old.task_id == s.task_id && old.version > s.version)
        {
            return;
        }
        if matches!(s.phase, TurboPhase::Paused | TurboPhase::Choosing) {
            app.set_notice(format!("{} · /turbo", label(&s)));
        }
        app.turbos.insert(session.into(), s);
    } else {
        app.turbos.remove(session);
    }
}

pub(super) fn command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    if rest.is_empty() || rest == "off" {
        if app.prompt.has_attached_images() {
            app.set_notice(t!("tui.event.slash_no_images"));
            return;
        }
        if app.prompt_text().trim().starts_with("/turbo") {
            app.prompt.take_draft();
        }
        let Some(session) = app.session.as_ref().map(|s| s.id.clone()) else {
            app.set_notice(t!("tui.cmd.turbo_usage"));
            return;
        };
        if rest.is_empty() {
            open(app, connection, session, None);
        } else if let Some(s) = app.turbo().filter(|s| s.phase.active()).cloned() {
            apply(
                app,
                connection,
                Reply::Menu(session, s, Action::Control(TurboAction::Abandon)),
            );
        } else {
            app.set_notice(t!("tui.cmd.turbo_empty"));
        }
    } else if app.read_only {
        app.set_notice(t!("tui.queue.read_only"));
    } else if app.busy() || app.turbo().is_some_and(|s| s.phase.active()) {
        app.set_notice(t!("tui.cmd.busy_fmt", cmd = "turbo"));
    } else {
        submit(app, connection, PromptState::from_text(rest.into()));
    }
}

pub(crate) fn restore(app: &mut App, mut draft: PromptState) {
    draft.replace_range(0..0, "/turbo ", false);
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
        app.set_notice(t!("tui.cmd.turbo_usage"));
        return;
    }
    let Some(session) = app.session.as_ref().map(|s| s.id.clone()) else {
        let client = connection.client.clone();
        let events = app.events.clone();
        let yolo = app.preferences.yolo;
        app.prompt_running = true;
        moc_shared::task::spawn(async move {
            let result = super::bootstrap::create_attached(&client, &events, yolo).await;
            let _ = events.send(AppEvent::Turbo(Box::new(Reply::Created(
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
    app.turbo_drafts.insert(session.clone(), draft);
    app.inflight_prompts.insert(session.clone());
    app.prompt_running = true;
    moc_shared::task::spawn(async move {
        let result = client
            .call::<TurboStart>(TurboStartParams {
                session_id: session.clone(),
                input,
            })
            .await
            .map(|_| ())
            .map_err(Into::into);
        let _ = events.send(AppEvent::PromptReturned { session, result });
    });
}

fn open(app: &App, connection: &EmbeddedConnection, session: String, candidate: Option<String>) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let event = match client
            .call::<TurboView>(TurboViewParams {
                session_id: session.clone(),
                candidate,
            })
            .await
        {
            Ok(view) => AppEvent::Turbo(Box::new(Reply::View(session, view))),
            Err(e) => AppEvent::Notice(e.to_string()),
        };
        let _ = events.send(event);
    });
}

fn menu(app: &mut App, session: String, summary: TurboSummary, detail: Option<String>) {
    let mut options = Vec::new();
    let mut actions = Vec::new();
    let mut add = |label: String, description, preview, action| {
        options.push(AskOption {
            label: label.clone(),
            description,
            preview,
            tag: None,
        });
        actions.push((label, action));
    };
    if let Some(text) = detail {
        add(
            t!("tui.cmd.turbo_back").into_owned(),
            None,
            Some(text),
            Action::Open(None),
        );
    } else {
        for v in &summary.candidates {
            let info = t!(
                "tui.cmd.turbo_attempt",
                n = v.attempt,
                files = v.files,
                tests = v.tests
            );
            add(
                format!("{} · {:?}", v.id, v.status),
                Some(format!("{} · {}", v.model, v.direction)),
                Some(format!("{info}\n{}", v.reason)),
                Action::Open(Some(v.id.clone())),
            );
            let settled = summary
                .candidates
                .iter()
                .filter(|other| other.group == v.group)
                .all(|other| {
                    matches!(
                        other.status,
                        TurboStatus::Passed
                            | TurboStatus::Selected
                            | TurboStatus::Failed
                            | TurboStatus::Cancelled
                    )
                });
            if !app.read_only
                && summary.selection == TurboSelection::Manual
                && summary.phase == TurboPhase::Choosing
                && settled
                && v.status == TurboStatus::Passed
                && !v.id.ends_with(".test")
            {
                add(
                    t!("tui.cmd.turbo_pick", id = v.id.clone()).into_owned(),
                    None,
                    None,
                    Action::Control(TurboAction::Choose {
                        candidate: v.id.clone(),
                    }),
                );
            }
        }
        if summary.phase == TurboPhase::Paused && !app.read_only {
            add(
                t!("tui.cmd.boost_resume").into_owned(),
                None,
                None,
                Action::Resume,
            );
        }
        add(
            t!("tui.cmd.turbo_refresh").into_owned(),
            None,
            None,
            Action::Open(None),
        );
        if summary.phase.active() && !app.read_only {
            add(
                t!("tui.cmd.turbo_stop").into_owned(),
                None,
                None,
                Action::Control(TurboAction::Abandon),
            );
        }
    }
    add(
        t!("tui.cmd.turbo_close").into_owned(),
        None,
        None,
        Action::Close,
    );
    let metrics = t!(
        "tui.cmd.turbo_metrics",
        total = summary.elapsed_ms / 1000,
        wait = summary.wait_ms / 1000,
        check = summary.verification_ms / 1000,
        tokens = summary.tokens
    );
    let question = format!("{}\n{metrics}\n{}", label(&summary), summary.message);
    let params = AskParams {
        session_id: session.clone(),
        prompt_id: summary.task_id.clone(),
        request_id: format!("turbo-{}", summary.task_id),
        questions: vec![AskQuestion {
            id: "turbo".into(),
            header: Some("Turbo".into()),
            question,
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
        if let Some((_, action)) = actions.into_iter().find(|(label, _)| label == selected) {
            let _ = events.send(AppEvent::Turbo(Box::new(Reply::Menu(
                session, summary, action,
            ))));
        }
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
        Reply::View(session, view) if app.session.as_ref().is_some_and(|s| s.id == session) => {
            if let Some(summary) = view.turbo {
                update(app, &session, Some(summary.clone()));
                menu(app, session, summary, view.detail);
            } else {
                app.set_notice(t!("tui.cmd.turbo_empty"));
            }
        }
        Reply::Menu(session, summary, action)
            if app.session.as_ref().is_some_and(|s| s.id == session) =>
        {
            match action {
                Action::Open(id) => open(app, connection, session, id),
                Action::Resume
                    if !app.busy() && !app.read_only && app.turbo() == Some(&summary) =>
                {
                    super::commands::retry(app, connection)
                }
                Action::Control(action) if !app.read_only => {
                    let events = app.events.clone();
                    let client = connection.client.clone();
                    moc_shared::task::spawn(async move {
                        if let Err(e) = client
                            .call::<TurboControl>(TurboControlParams {
                                session_id: session,
                                task_id: summary.task_id,
                                version: summary.version,
                                action,
                            })
                            .await
                        {
                            let _ = events.send(AppEvent::Notice(e.to_string()));
                        }
                    });
                }
                _ => (),
            }
        }
        _ => (),
    }
}
