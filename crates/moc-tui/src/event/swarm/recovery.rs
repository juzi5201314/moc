//! 看板内的批量选择只存在前端；模型选择器返回时不能直接开工。

use super::*;

pub(super) fn eligible(m: &SwarmMember) -> bool {
    m.session_id.is_some() && m.status != SwarmStatus::Killed && (m.kind.is_some() || m.suspended)
}

pub(super) struct Batch {
    pub version: u64,
    pub selected: BTreeSet<String>,
    pub cursor: usize,
    pub model: Option<String>,
    pub confirm: bool,
}

impl Batch {
    pub fn new(b: &SwarmBoard) -> Self {
        let mut batch = Self {
            version: b.summary.version,
            selected: BTreeSet::new(),
            cursor: 0,
            model: None,
            confirm: false,
        };
        batch.select(b, |m| m.suspended);
        if batch.selected.is_empty() {
            batch.select(b, |m| m.kind.is_some());
        }
        batch
    }

    fn select(&mut self, b: &SwarmBoard, include: impl Fn(&SwarmMember) -> bool) {
        self.selected = b
            .members
            .iter()
            .filter(|m| eligible(m) && include(m))
            .map(|m| m.name.clone())
            .collect();
    }

    pub fn targets<'a>(&'a self, b: &'a SwarmBoard) -> impl Iterator<Item = &'a SwarmMember> {
        b.members
            .iter()
            .filter(|m| eligible(m) && self.selected.contains(&m.name))
    }

    pub fn can_stage(&self, b: &SwarmBoard) -> bool {
        self.model.is_some()
            && !self.selected.is_empty()
            && self.targets(b).all(|m| m.kind.is_some())
    }

    pub fn can_resume(&self, b: &SwarmBoard) -> bool {
        self.targets(b).any(|m| m.suspended)
            || (b.summary.paused && b.summary.pulse.interrupted == 0 && self.model.is_none())
    }

    pub fn toggle(&mut self, b: &SwarmBoard) {
        if let Some(m) = b.members.iter().filter(|m| eligible(m)).nth(self.cursor)
            && !self.selected.remove(&m.name)
        {
            self.selected.insert(m.name.clone());
        }
    }
}

pub(super) fn key(app: &mut App, c: &EmbeddedConnection, code: KeyCode) {
    use KeyCode::{Char, Down, Enter, Esc, Up};
    let s = &mut app.swarm;
    let (Some(batch), Some(b)) = (&mut s.batch, &s.view) else {
        return;
    };
    let mut members = b.members.iter().filter(|m| eligible(m));
    if matches!(code, Esc | Char('q')) {
        if batch.confirm {
            batch.confirm = false;
        } else {
            s.batch = None;
        }
        s.scroll = 0;
        return;
    }
    if matches!(code, KeyCode::PageUp | KeyCode::PageDown) {
        s.scroll = if code == KeyCode::PageUp {
            s.scroll.saturating_sub(5)
        } else {
            (s.scroll + 5).min(s.max_scroll)
        };
        return;
    }
    if batch.confirm && code != Enter {
        return;
    }
    s.scroll = 0;
    match code {
        Up | Char('k') => batch.cursor = batch.cursor.saturating_sub(1),
        Down | Char('j') => {
            batch.cursor = (batch.cursor + 1).min(members.count().saturating_sub(1))
        }
        Char(' ') => batch.toggle(b),
        Char('a') => batch.select(b, |m| m.kind.is_some()),
        Char('f') => batch.select(b, |m| m.suspended),
        Char('=') => {
            if let Some(current) = members.nth(batch.cursor) {
                batch.select(b, |m| m.kind.is_some() && m.model == current.model);
            }
        }
        Char('m') if !batch.selected.is_empty() => {
            let current = batch.model.clone().unwrap_or_default();
            app.open_model_picker_for(
                current,
                &[("", t!("tui.swarm.keep_models").into_owned())],
                crate::modal::ModelTarget::Swarm,
            );
        }
        Enter if batch.can_resume(b) && !batch.confirm => batch.confirm = true,
        Enter | Char('s') if !s.flight && s.can_manage && !app.read_only => {
            let resume = code == Enter;
            if (resume && !batch.can_resume(b)) || (!resume && !batch.can_stage(b)) {
                return;
            }
            let names = batch
                .targets(b)
                .filter(|m| batch.model.is_some() || m.suspended)
                .map(|m| m.name.clone())
                .collect();
            let action = SwarmAction::Batch {
                names,
                model: batch.model.clone(),
                resume,
            };
            batch.confirm = false;
            fetch(app, c, Fetch::Batch, Some(action));
        }
        _ => {}
    }
}
