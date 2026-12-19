use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::*;
use crate::modal::ModelTarget;

fn control(app: &mut App, c: &EmbeddedConnection, action: SwarmAction) {
    let s = &app.swarm;
    if s.read_only || s.flight || s.view.is_none() {
        return;
    }
    fetch(app, c, Fetch::View, Some(action));
}

fn edit(s: &mut Board, mode: Edit) {
    s.edit = Some(mode);
    s.text = match mode {
        Edit::Filter => s.filter.clone(),
        Edit::DefaultPreference => s
            .view
            .as_ref()
            .map(|b| b.preferences.clone())
            .unwrap_or_default(),
        _ => String::new(),
    };
}

fn submit_edit(app: &mut App, c: &EmbeddedConnection, mode: Edit) {
    let s = &mut app.swarm;
    let text = std::mem::take(&mut s.text);
    s.edit = None;
    match mode {
        Edit::Filter => {
            s.filter = text;
            s.follow = true;
            s.scroll = 0;
            s.tab = Tab::Messages;
            fetch(app, c, Fetch::Recent, None);
        }
        Edit::Jump => {
            if let Ok(n) = text.trim().trim_start_matches('#').parse::<u64>()
                && n > 0
            {
                s.tab = Tab::Messages;
                s.filter.clear();
                if let Ok(i) = s.posts.binary_search_by_key(&n, |m| m.seq) {
                    s.selected = i;
                    s.follow = false;
                    s.scroll = 0;
                } else {
                    fetch(app, c, Fetch::Jump(n), None);
                }
            }
        }
        Edit::Revise => control(app, c, SwarmAction::Revise { feedback: text }),
        Edit::DefaultPreference | Edit::Feedback => control(
            app,
            c,
            SwarmAction::Feedback {
                text,
                save_default: mode == Edit::DefaultPreference,
            },
        ),
        Edit::ConfirmKill => {
            if let Some(name) = s.member().map(|m| m.name.clone()) {
                control(app, c, SwarmAction::Kill { name });
            }
        }
        Edit::ConfirmCancel => control(app, c, SwarmAction::Cancel),
    }
}

pub(in crate::event) fn picked(app: &mut App, c: &EmbeddedConnection, selected: Option<String>) {
    if let Some(batch) = app.swarm.batch.as_mut() {
        if let Some(model) = selected {
            batch.model = (!model.is_empty()).then_some(model);
        }
        fetch(app, c, Fetch::View, None);
        return;
    }
    if let Some((name, kind, version)) = app.swarm.picker.take()
        && let Some(model) = selected
    {
        if app
            .swarm
            .summary
            .as_ref()
            .is_none_or(|s| s.version != version)
        {
            app.set_notice(t!("core.swarm.stale"));
            fetch(app, c, Fetch::View, None);
            return;
        }
        let action = if let Some(kind) = kind {
            SwarmAction::KindModel { kind, model }
        } else {
            SwarmAction::Model { name, model }
        };
        control(app, c, action);
    } else {
        fetch(app, c, Fetch::View, None);
    }
}

fn select_tab(app: &mut App, c: &EmbeddedConnection, index: usize) {
    let s = &mut app.swarm;
    s.tab = TABS[index % TABS.len()];
    s.scroll = 0;
    s.playing = false;
    s.step = None;
    if matches!(s.tab, Tab::Raw | Tab::Graph) {
        if s.tab == Tab::Raw {
            s.raw = s.raw();
        }
        fetch(app, c, Fetch::Full, None);
    } else if s.tab == Tab::Usage {
        super::super::refresh_usage(app, c, false);
    } else if s.tab == Tab::Messages && s.follow {
        fetch(app, c, Fetch::Recent, None);
    }
}

fn move_cursor(s: &mut Board, step: isize) {
    match s.tab {
        Tab::Members => {
            s.members_index = s
                .members_index
                .saturating_add_signed(step)
                .min(s.members().count().saturating_sub(1));
            s.scroll = 0;
        }
        Tab::Messages => {
            s.selected = s
                .selected
                .saturating_add_signed(step)
                .min(s.posts.len().saturating_sub(1));
            s.follow = s.selected + 1 >= s.posts.len();
            s.scroll = 0;
        }
        _ => s.scroll = s.scroll.saturating_add_signed(step).min(s.max_scroll),
    }
}

pub(in crate::event) fn key(
    app: &mut App,
    c: &EmbeddedConnection,
    modifiers: KeyModifiers,
    code: KeyCode,
) {
    let s = &mut app.swarm;
    if s.preview.is_some() {
        if matches!(code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('i')) {
            s.preview = None;
        }
        return;
    }
    if let Some(mode) = s.edit {
        match code {
            KeyCode::Esc => s.edit = None,
            KeyCode::Enter if !s.flight => submit_edit(app, c, mode),
            KeyCode::Backspace => {
                s.text.pop();
            }
            KeyCode::Char(ch) if !ch.is_control() && !modifiers.contains(KeyModifiers::CONTROL) => {
                s.text.push(ch)
            }
            _ => {}
        }
        return;
    }
    if s.batch.is_some()
        && (s.tab != Tab::Members
            || matches!(
                code,
                KeyCode::Char('1'..='6') | KeyCode::Tab | KeyCode::BackTab
            ))
        && let Some(batch) = s.batch.as_mut()
    {
        batch.confirm = None;
    }
    if matches!(
        code,
        KeyCode::Char(' ')
            | KeyCode::Char('a')
            | KeyCode::Char('f')
            | KeyCode::Char('=')
            | KeyCode::Char('c')
            | KeyCode::Char('m')
            | KeyCode::Char('s')
            | KeyCode::Char('p')
            | KeyCode::Char('x')
            | KeyCode::Enter
            | KeyCode::Esc
            | KeyCode::Char('q')
    ) && recovery::handle_key(app, c, code)
    {
        return;
    }
    let s = &mut app.swarm;
    if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
        s.playing = false;
        app.set_modal(None);
        app.show_next_pending_modal();
        crate::queue::dispatch(app, c);
        return;
    }
    let Some(b) = &s.view else {
        return;
    };
    let pending = b.summary.phase == SwarmPhase::Pending;
    let running = matches!(b.summary.phase, SwarmPhase::Running | SwarmPhase::Complete);
    match code {
        KeyCode::Char(n @ '1'..='6') => select_tab(app, c, n as usize - '1' as usize),
        KeyCode::Tab | KeyCode::BackTab => {
            let by = if code == KeyCode::Tab {
                1
            } else {
                TABS.len() - 1
            };
            let index = s.tab as usize + by;
            select_tab(app, c, index);
        }
        KeyCode::PageUp => s.scroll = s.scroll.saturating_sub(6),
        KeyCode::PageDown => s.scroll = (s.scroll + 6).min(s.max_scroll),
        KeyCode::Up | KeyCode::Char('k') => move_cursor(s, -1),
        KeyCode::Down | KeyCode::Char('j') => move_cursor(s, 1),
        KeyCode::Char('a') if pending => control(app, c, SwarmAction::Approve),
        KeyCode::Char('r') if pending && !s.read_only => edit(s, Edit::Revise),
        KeyCode::Char('r')
            if s.can_manage
                && !app.read_only
                && (b.summary.paused || b.summary.pulse.interrupted > 0) =>
        {
            s.tab = Tab::Members;
            s.batch = Some(recovery::Batch::interrupted(b));
            s.scroll = 0;
            s.playing = false;
        }
        KeyCode::Char('l') if s.tab == Tab::Usage => super::super::refresh_usage(app, c, false),
        KeyCode::Char('x') if pending && !s.read_only => edit(s, Edit::ConfirmCancel),
        KeyCode::Char('m' | 'b')
            if s.tab == Tab::Members && !s.read_only && (pending || running) =>
        {
            if let Some(m) = s.member()
                && let Some(kind) = m.kind
                && m.status != SwarmStatus::Killed
            {
                let group = code == KeyCode::Char('b');
                let current = if group {
                    b.models
                        .get(kind.key())
                        .cloned()
                        .unwrap_or_else(|| "inherit".into())
                } else {
                    m.next_model.as_ref().unwrap_or(&m.model).clone()
                };
                s.picker = Some((m.name.clone(), group.then_some(kind), b.summary.version));
                app.open_model_picker_for(
                    current,
                    &[("inherit", t!("tui.swarm.inherit").into_owned())],
                    ModelTarget::Swarm,
                );
            }
        }
        KeyCode::Char('h') if s.tab == Tab::Members => {
            s.show_killed = !s.show_killed;
            s.members_index = 0;
        }
        KeyCode::Char('x')
            if s.tab == Tab::Members
                && running
                && !s.read_only
                && s.member()
                    .is_some_and(|m| m.kind.is_some() && m.status != SwarmStatus::Killed) =>
        {
            edit(s, Edit::ConfirmKill)
        }
        KeyCode::Char('y' | 'n')
            if s.tab == Tab::Members && s.member().is_some_and(|m| m.proposed_model.is_some()) =>
        {
            let name = s.member().expect("已选中成员").name.clone();
            control(
                app,
                c,
                SwarmAction::DecideModel {
                    name,
                    accept: code == KeyCode::Char('y'),
                },
            );
        }
        KeyCode::Enter if s.tab == Tab::Members => {
            if let Some(m) = s.member()
                && let Some(id) = m.session_id.clone()
            {
                if m.kind.is_none() {
                    app.set_modal(None);
                    super::super::agents::leave_focus(app, c);
                } else {
                    super::super::agents::focus_agent(app, c, id);
                }
            }
        }
        KeyCode::Char('/') => edit(s, Edit::Filter),
        KeyCode::Char('#') => edit(s, Edit::Jump),
        KeyCode::Char('p') if s.older && s.tab == Tab::Messages => {
            s.follow = false;
            fetch(app, c, Fetch::Earlier, None);
        }
        KeyCode::End | KeyCode::Char('l') => {
            s.playing = false;
            s.step = None;
            s.follow = true;
            if s.tab == Tab::Messages {
                fetch(app, c, Fetch::Recent, None);
            }
        }
        KeyCode::Enter if s.tab == Tab::Messages => {
            if let Some(m) = s.posts.get(s.selected)
                && !s.expanded.remove(&m.seq)
            {
                s.expanded.insert(m.seq);
            }
            s.scroll = 0;
        }
        KeyCode::Char('i') => {
            let shot = if s.tab == Tab::Messages {
                s.posts.get(s.selected)
            } else {
                s.posts.iter().rev().find(|m| m.screenshot.is_some())
            };
            if let Some(m) = shot.filter(|m| m.screenshot.is_some()) {
                let seq = m.seq;
                fetch(app, c, Fetch::Preview(seq), None);
            }
        }
        KeyCode::Char('n') if s.tab == Tab::Overview && running => {
            let enabled = !b
                .members
                .iter()
                .any(|m| m.kind == Some(SwarmKind::Narrator) && m.status != SwarmStatus::Killed);
            control(app, c, SwarmAction::Narrator { enabled });
        }
        KeyCode::Char('f' | 'd')
            if s.tab == Tab::Overview
                && running
                && !s.read_only
                && b.members.iter().any(|m| {
                    m.kind == Some(SwarmKind::Narrator) && m.status != SwarmStatus::Killed
                }) =>
        {
            edit(
                s,
                if code == KeyCode::Char('d') {
                    Edit::DefaultPreference
                } else {
                    Edit::Feedback
                },
            );
        }
        KeyCode::Char('c') if s.tab == Tab::Raw => {
            let text = s.raw.clone();
            super::super::write_osc52(&text);
            tokio::spawn(async move {
                let _ = crate::clipboard::copy_text_to_clipboard(&text).await;
            });
            app.set_notice(t!("tui.event.copied_full"));
        }
        _ if s.tab == Tab::Graph => match code {
            KeyCode::Char(' ') => {
                s.playing = !s.playing;
                s.step.get_or_insert(0);
                s.due = None;
            }
            KeyCode::Left | KeyCode::Right => {
                let last = s.posts.len().saturating_sub(1);
                let inc = if code == KeyCode::Left { -1 } else { 1 };
                s.step = Some(s.step.unwrap_or(last).saturating_add_signed(inc).min(last));
                s.playing = false;
            }
            KeyCode::Char('g') => s.hive = !s.hive,
            KeyCode::Char('h') => s.hide_idle = !s.hide_idle,
            KeyCode::Char('b') => s.broadcast = !s.broadcast,
            KeyCode::Char('t') => s.realtime = !s.realtime,
            KeyCode::Char('+') => s.speed = if s.speed >= 8 { 1 } else { s.speed.max(1) * 2 },
            KeyCode::Char('e') if !s.posts.is_empty() => fetch(app, c, Fetch::Gif, None),
            _ => {}
        },
        _ => {}
    }
}

pub(in crate::event) fn mouse(app: &mut App, c: &EmbeddedConnection, event: MouseEvent) {
    let p = (event.column, event.row).into();
    let s = &mut app.swarm;
    match event.kind {
        MouseEventKind::ScrollUp => move_cursor(s, -1),
        MouseEventKind::ScrollDown => move_cursor(s, 1),
        MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
            if s.slider.contains(p) =>
        {
            s.playing = false;
            s.step = Some(
                usize::from(event.column - s.slider.x) * s.posts.len().saturating_sub(1)
                    / usize::from(s.slider.width.saturating_sub(1).max(1)),
            );
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some((_, code)) = s.hits.iter().find(|(r, _)| r.contains(p)).copied() {
                key(app, c, KeyModifiers::NONE, code);
            } else if let Some((_, i)) = s.rows.iter().find(|(r, _)| r.contains(p)) {
                if s.tab == Tab::Members {
                    s.members_index = *i;
                } else {
                    s.selected = *i;
                    s.follow = false;
                }
                s.scroll = 0;
            }
        }
        _ => {}
    }
}
