//! 看板 Members 页内的批量选择只存在前端；模型选择器返回时不能直接开工。

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Confirm {
    Resume,
    Kill,
}

pub(super) fn eligible(m: &SwarmMember) -> bool {
    m.session_id.is_some() && m.status != SwarmStatus::Killed && (m.kind.is_some() || m.suspended)
}

pub(super) fn pausable(m: &SwarmMember, phase: SwarmPhase) -> bool {
    m.kind.is_some()
        && m.session_id.is_some()
        && !matches!(m.status, SwarmStatus::Killed | SwarmStatus::Stopped)
        && !m.suspended
        && (phase == SwarmPhase::Running
            || (phase == SwarmPhase::Complete && m.kind == Some(SwarmKind::Narrator)))
}

pub(super) struct Batch {
    pub version: u64,
    pub selected: BTreeSet<String>,
    pub model: Option<String>,
    pub confirm: Option<Confirm>,
}

impl Batch {
    pub fn interrupted(b: &SwarmBoard) -> Self {
        let mut batch = Self {
            version: b.summary.version,
            selected: BTreeSet::new(),
            model: None,
            confirm: None,
        };
        batch.select(b, |m| m.suspended);
        if batch.selected.is_empty() && b.summary.paused && b.summary.pulse.interrupted == 0 {
            batch.confirm = Some(Confirm::Resume);
        }
        batch
    }

    pub fn from_select(b: &SwarmBoard, include: impl Fn(&SwarmMember) -> bool) -> Option<Self> {
        let mut batch = Self {
            version: b.summary.version,
            selected: BTreeSet::new(),
            model: None,
            confirm: None,
        };
        batch.select(b, include);
        (!batch.selected.is_empty()).then_some(batch)
    }

    pub fn select(&mut self, b: &SwarmBoard, include: impl Fn(&SwarmMember) -> bool) {
        self.version = b.summary.version;
        self.confirm = None;
        self.selected = b
            .members
            .iter()
            .filter(|m| eligible(m) && include(m))
            .map(|m| m.name.clone())
            .collect();
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.confirm.is_none()
    }

    pub fn targets<'a>(&'a self, b: &'a SwarmBoard) -> impl Iterator<Item = &'a SwarmMember> {
        b.members
            .iter()
            .filter(|m| eligible(m) && self.selected.contains(&m.name))
    }

    pub fn pausable_names(&self, b: &SwarmBoard) -> Vec<String> {
        self.targets(b)
            .filter(|m| pausable(m, b.summary.phase))
            .map(|m| m.name.clone())
            .collect()
    }

    pub fn can_stage(&self, b: &SwarmBoard) -> bool {
        self.model.is_some()
            && !self.selected.is_empty()
            && self.targets(b).all(|m| m.kind.is_some())
    }

    pub fn can_pause(&self, b: &SwarmBoard) -> bool {
        !b.summary.paused
            && !self.selected.is_empty()
            && self.targets(b).all(|m| m.kind.is_some())
            && self.targets(b).any(|m| pausable(m, b.summary.phase))
    }

    pub fn can_kill(&self, b: &SwarmBoard) -> bool {
        !b.summary.paused
            && !self.selected.is_empty()
            && self.targets(b).all(|m| m.kind.is_some())
    }

    pub fn can_resume(&self, b: &SwarmBoard) -> bool {
        self.targets(b).any(|m| m.suspended)
            || (b.summary.paused && b.summary.pulse.interrupted == 0 && self.model.is_none())
    }

    pub fn toggle(&mut self, b: &SwarmBoard, member: &SwarmMember) {
        if !eligible(member) {
            return;
        }
        self.version = b.summary.version;
        self.confirm = None;
        if !self.selected.remove(&member.name) {
            self.selected.insert(member.name.clone());
        }
        if self.selected.is_empty() {
            self.model = None;
        }
    }
}

pub(super) fn handle_key(app: &mut App, c: &EmbeddedConnection, code: KeyCode) -> bool {
    use KeyCode::{Char, Enter, Esc};
    let s = &mut app.swarm;
    let Some(b) = s.view.as_ref() else {
        return false;
    };
    if s.tab != Tab::Members || !s.can_manage || b.summary.phase == SwarmPhase::Pending {
        return false;
    }
    let current = s.member().cloned();
    let Some(batch) = s.batch.as_mut() else {
        match code {
            Char(' ') => {
                if let Some(m) = current.filter(eligible) {
                    s.batch = Batch::from_select(b, |x| x.name == m.name);
                }
                return true;
            }
            Char('a') => {
                s.batch = Batch::from_select(b, |m| m.kind.is_some());
                return true;
            }
            Char('f') => {
                s.batch = Batch::from_select(b, |m| m.suspended);
                return true;
            }
            Char('=') => {
                if let Some(model) = current.map(|m| m.model) {
                    s.batch = Batch::from_select(b, |m| m.kind.is_some() && m.model == model);
                }
                return true;
            }
            _ => return false,
        }
    };
    if let Some(confirm) = batch.confirm {
        match code {
            Esc | Char('q') | Char('c') => {
                if batch.selected.is_empty() {
                    s.batch = None;
                } else {
                    batch.confirm = None;
                }
                return true;
            }
            Enter if !s.flight && s.can_manage && !app.read_only => {
                let action = match confirm {
                    Confirm::Resume => {
                        if !batch.can_resume(b) {
                            batch.confirm = None;
                            return true;
                        }
                        let names = batch
                            .targets(b)
                            .filter(|m| batch.model.is_some() || m.suspended)
                            .map(|m| m.name.clone())
                            .collect();
                        SwarmAction::Batch {
                            names,
                            model: batch.model.clone(),
                            resume: true,
                        }
                    }
                    Confirm::Kill => {
                        if !batch.can_kill(b) {
                            batch.confirm = None;
                            return true;
                        }
                        SwarmAction::BatchKill {
                            names: batch.targets(b).map(|m| m.name.clone()).collect(),
                        }
                    }
                };
                batch.confirm = None;
                fetch(app, c, Fetch::Batch, Some(action));
                return true;
            }
            _ => return true,
        }
    }
    match code {
        Esc | Char('q') | Char('c') => {
            s.batch = None;
            true
        }
        Char(' ') => {
            if let Some(m) = current.as_ref() {
                batch.toggle(b, m);
                if batch.is_empty() {
                    s.batch = None;
                }
            }
            true
        }
        Char('a') => {
            batch.select(b, |m| m.kind.is_some());
            if batch.is_empty() {
                s.batch = None;
            }
            true
        }
        Char('f') => {
            batch.select(b, |m| m.suspended);
            if batch.is_empty() {
                s.batch = None;
            }
            true
        }
        Char('=') => {
            if let Some(model) = current.as_ref().map(|m| m.model.as_str()) {
                batch.select(b, |m| m.kind.is_some() && m.model == model);
                if batch.is_empty() {
                    s.batch = None;
                }
            }
            true
        }
        Char('m') if !batch.selected.is_empty() => {
            let current = batch.model.clone().unwrap_or_default();
            app.open_model_picker_for(
                current,
                &[("", t!("tui.swarm.keep_models").into_owned())],
                crate::modal::ModelTarget::Swarm,
            );
            true
        }
        Char('s') if !s.flight && s.can_manage && !app.read_only && batch.can_stage(b) => {
            let action = SwarmAction::Batch {
                names: batch.targets(b).map(|m| m.name.clone()).collect(),
                model: batch.model.clone(),
                resume: false,
            };
            fetch(app, c, Fetch::Batch, Some(action));
            true
        }
        Char('p') if !s.flight && s.can_manage && !app.read_only && batch.can_pause(b) => {
            let action = SwarmAction::BatchPause {
                names: batch.pausable_names(b),
            };
            fetch(app, c, Fetch::Batch, Some(action));
            true
        }
        Char('x') if !s.flight && s.can_manage && !app.read_only && batch.can_kill(b) => {
            batch.confirm = Some(Confirm::Kill);
            true
        }
        Enter if batch.can_resume(b) => {
            batch.confirm = Some(Confirm::Resume);
            true
        }
        _ => false,
    }
}
