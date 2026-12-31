//! 分工随蜂群日志提交，慢速检出与核销在群锁外进行。审批前只有逻辑任务。
use super::board::{active, valid_name};
use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, invalid, stale};
use crate::service::CoreInner;
use crate::worktree::swarm::{self as trees, Binding};
use crate::{CoreError, ResolvedConfig};
use moc_protocol::methods::{SwarmKind, SwarmMember, SwarmPhase, SwarmStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Assignment {
    Shared,
    New { id: String, base: Option<String> },
    Each { id: String, base: Option<String> },
    Join { id: String },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Queued,
    Active,
    Blocked,
    Closing,
    Closed,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Task {
    pub binding: Binding,
    pub stage: Stage,
    pub error: Option<String>,
    #[serde(default)]
    pub retained_branch: Option<(String, String)>,
}
impl Task {
    pub fn ready(&self) -> bool {
        self.stage == Stage::Active
    }
}

impl State {
    pub fn assign_spaces(
        &mut self,
        actor: &str,
        assignment: Option<Assignment>,
        count: usize,
        cfg: &ResolvedConfig,
        kind: SwarmKind,
    ) -> Result<Vec<Option<String>>, CoreError> {
        if actor != COORDINATOR && assignment.is_some() {
            return Err(invalid("Only the coordinator can change task workspaces."));
        }
        let inherited = self.member(actor)?.workspace.clone();
        if kind == SwarmKind::Browser
            && (inherited.is_some() || !matches!(assignment, None | Some(Assignment::Shared)))
        {
            return Err(invalid("Browser workers require the shared workspace."));
        }
        let each = matches!(assignment, Some(Assignment::Each { .. }));
        let (name, base) = match assignment {
            None => return Ok(vec![inherited; count]),
            Some(Assignment::Shared) => return Ok(vec![None; count]),
            Some(Assignment::Join { id }) => {
                if !self
                    .workspaces
                    .get(&id)
                    .is_some_and(|t| matches!(t.stage, Stage::Active | Stage::Queued))
                {
                    return Err(invalid("Choose a live task workspace from status."));
                }
                return Ok(vec![Some(id); count]);
            }
            Some(Assignment::Each { id, base } | Assignment::New { id, base }) => (id, base),
        };
        if cfg.swarm.max_worktrees == 0 {
            return Err(invalid("swarm.max_worktrees disables new task worktrees."));
        }
        if base
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.trim() != s || s.len() > 255 || s.starts_with('-'))
        {
            return Err(invalid("Invalid branch base."));
        }
        let ids: Vec<_> = (1..=count)
            .map(|i| {
                if each {
                    format!("{name}-{i}")
                } else {
                    name.clone()
                }
            })
            .collect();
        if ids
            .iter()
            .any(|n| !valid_name(n) || self.workspaces.contains_key(n))
        {
            return Err(invalid(
                "Use a unique task id, not a path or an existing task.",
            ));
        }
        let summary = &self.view.summary;
        for id in ids.iter().take(if each { count } else { 1 }) {
            let binding = Binding::new(&summary.root_id, &summary.swarm_id, id, base.clone());
            self.workspaces.insert(
                id.clone(),
                Task {
                    binding,
                    stage: Stage::Queued,
                    error: None,
                    retained_branch: None,
                },
            );
        }
        Ok(ids.into_iter().map(Some).collect())
    }

    pub fn workspace_status(&self) -> Value {
        Value::Array(self.workspaces.values().map(|t| json!({"id":t.binding.task,"base":t.binding.base,"state":t.stage,"error":t.error,"retained_branch":t.retained_branch})).collect())
    }

    pub fn seal_tasks(&mut self) {
        let ending = matches!(
            self.view.summary.phase,
            SwarmPhase::Complete | SwarmPhase::Off
        );
        for (name, task) in &mut self.workspaces {
            if matches!(task.stage, Stage::Closing | Stage::Closed) {
                continue;
            }
            if ending
                || !self
                    .view
                    .members
                    .iter()
                    .any(|m| active(m) && m.workspace.as_ref() == Some(name))
            {
                task.stage = Stage::Closing;
            }
        }
    }

    pub fn retire_task(&mut self, name: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for m in &mut self.view.members {
            if m.workspace.as_deref() == Some(name) && active(m) {
                m.status = SwarmStatus::Killed;
                m.suspended = false;
                self.mail.remove(&m.name);
                self.delivering.remove(&m.name);
                ids.extend(m.session_id.clone());
            }
        }
        if let Some(t) = self.workspaces.get_mut(name) {
            t.stage = Stage::Closing;
        }
        ids
    }

    pub fn next_workspace(&self, max: usize) -> Option<Binding> {
        if let Some(t) = self.workspaces.values().find(|t| t.stage == Stage::Closing) {
            return Some(t.binding.clone());
        }
        if self.view.summary.paused
            || self.view.summary.phase != SwarmPhase::Running
            || self.workspaces.values().filter(|t| t.ready()).count() >= max
        {
            return None;
        }
        self.view
            .members
            .iter()
            .filter(|m| active(m) && !m.suspended && m.proposed_model.is_none())
            .find_map(|m| {
                let t = self.workspaces.get(m.workspace.as_ref()?)?;
                (t.stage == Stage::Queued).then(|| t.binding.clone())
            })
    }
}

impl Tx {
    pub async fn attach_tree(&self, m: &SwarmMember, id: &str) -> Result<(), CoreError> {
        let Some(name) = &m.workspace else {
            return Ok(());
        };
        let t = self
            .state
            .workspaces
            .get(name)
            .filter(|t| t.ready())
            .ok_or_else(stale)?;
        if !self.inner.sessions.holds_write_lease(&self.root) || self.store.frozen.contains(name) {
            return Err(stale());
        }
        let cwd = self.record.state.lock().await.session.cwd.clone();
        let cfg = self.inner.project_config(Path::new(&cwd))?;
        self.inner
            .check_session_policy(&cfg, moc_protocol::SessionPermission::WorkspaceOnly)?;
        if m.session_id.as_deref() != Some(id) || t.binding.retired(&cfg.home)? {
            return Err(stale());
        }
        let row = trees::activate(&cfg.home, &t.binding, id).await?;
        let boundary = trees::boundary(
            &cfg,
            &row,
            m.kind.is_some_and(crate::agents::preset::read_only_member),
        )?;
        *self.inner.runtime(id).await.turbo_boundary.write() = Some(boundary);
        Ok(())
    }

    pub fn block_workspace(&mut self, name: &str, error: &CoreError) {
        let message = format!(
            "Workspace {name} blocked: {error}. No shared-directory fallback. Inspect status before reassigning."
        );
        if let Some(t) = self.state.workspaces.get_mut(name) {
            t.stage = Stage::Blocked;
            t.error = Some(message.clone());
        }
        self.state.view.error = Some(message.clone());
        self.state
            .mail
            .insert(COORDINATOR.into(), Delivery::Task(message));
    }
}

pub(super) fn wake(inner: &Arc<CoreInner>, root: &str, group: &str) {
    let (inner, root, group) = (inner.clone(), root.to_owned(), group.to_owned());
    moc_shared::task::spawn(async move {
        if let Err(error) = drive(&inner, &root, &group).await {
            tracing::warn!(%root, %error, "蜂群工作树调度中断");
        }
    });
}

async fn drive(inner: &Arc<CoreInner>, root: &str, group: &str) -> Result<(), CoreError> {
    let mut tx = Tx::open(inner, root).await?;
    if tx.store.preparing
        || tx.state.view.summary.swarm_id != group
        || !inner.sessions.holds_write_lease(root)
    {
        return Ok(());
    }
    let state = tx.record.state.lock().await.metadata();
    if state.plan_active {
        return Ok(());
    }
    let cwd = state.session.cwd;
    let version = tx.state.view.summary.version;
    let cfg = inner.project_config(Path::new(&cwd))?;
    let Some(binding) = tx.state.next_workspace(cfg.swarm.max_worktrees) else {
        return Ok(());
    };
    let name = binding.task.clone();
    let closing = tx.state.workspaces[&name].stage == Stage::Closing;
    if tx.store.frozen.contains(&name)
        || !closing
            && (tx.store.live.is_none()
                || inner.shutdown.is_cancelled()
                || inner.is_hibernating(root))
    {
        return Ok(());
    }
    let ids: Vec<_> = tx
        .state
        .view
        .members
        .iter()
        .filter(|m| m.workspace.as_ref() == Some(&name))
        .filter_map(|m| m.session_id.clone())
        .collect();
    tx.store.preparing = true;
    drop(tx);
    let result = if closing {
        drain(inner, root, &binding, &ids).await
    } else {
        async {
            inner.check_session_policy(&cfg, moc_protocol::SessionPermission::WorkspaceOnly)?;
            trees::prepare(&cfg, &binding, None).await?;
            Ok(())
        }
        .await
    };
    let mut tx = Tx::open(inner, root).await?;
    tx.store.preparing = false;
    if !inner.sessions.holds_write_lease(root)
        || !tx
            .state
            .workspaces
            .get(&name)
            .is_some_and(|t| t.binding == binding)
    {
        drop(tx);
        if !closing && result.is_ok() && inner.sessions.holds_write_lease(root) {
            trees::close(&cfg.home, &binding).await?;
        }
        return Ok(());
    }
    let t = tx.state.workspaces.get_mut(&name).ok_or_else(stale)?;
    if closing {
        t.retained_branch = binding.retained_branch(&cfg.home)?;
        t.stage = Stage::Closed;
        t.error = result.err().map(|e| e.to_string());
        if let Ok(row) = binding.load(&cfg.home) {
            t.error = row.error.or_else(|| Some("Retained for inspection".into()));
        }
        tx.state.retire_task(&name);
        tx.state.workspaces.get_mut(&name).unwrap().stage = Stage::Closed;
    } else if t.stage == Stage::Closing {
        drop(tx);
        wake(inner, root, group);
        return Ok(());
    } else if let Err(err) = result {
        tx.block_workspace(&name, &err);
    } else if tx.store.live.is_none()
        || tx.state.view.summary.paused
        || inner.is_hibernating(root)
        || inner.shutdown.is_cancelled()
    {
        return Ok(());
    } else if tx.state.view.summary.version != version
        || tx.state.next_workspace(cfg.swarm.max_worktrees).as_ref() != Some(&binding)
    {
        drop(tx);
        wake(inner, root, group);
        return Ok(());
    } else {
        tx.state.workspaces.get_mut(&name).unwrap().stage = Stage::Active;
        if let Err(err) = tx.launch(None).await {
            drop(tx);
            let mut tx = Tx::open(inner, root).await?;
            if tx
                .state
                .workspaces
                .get(&name)
                .is_some_and(|t| t.binding == binding && t.stage == Stage::Queued)
            {
                tx.block_workspace(&name, &err);
                tx.commit().await?;
                if let Ok(row) = binding.load(&cfg.home)
                    && trees::owner(&row)?.phase == trees::Phase::Ready
                {
                    trees::close(&cfg.home, &binding).await?;
                }
            }
            return Err(err);
        }
    }
    tx.commit().await
}

async fn drain(
    inner: &CoreInner,
    root: &str,
    binding: &Binding,
    ids: &[String],
) -> Result<(), CoreError> {
    let home = &inner.config().home;
    let mut users = match binding.load(home) {
        Ok(row) => trees::owner(&row)?.sessions.clone(),
        Err(CoreError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound && ids.is_empty() => {
            return binding.retire_reservation(home);
        }
        Err(CoreError::Io(e))
            if e.kind() == std::io::ErrorKind::NotFound && binding.retired(home)? =>
        {
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    users.extend_from_slice(ids);
    users.sort();
    users.dedup();
    super::scheduler::retire_sessions(inner, root, &users).await;
    for id in &users {
        inner.runtime(id).await.jobs.kill_all().await;
        if let Some(mut release) = inner.operations.main_release(id) {
            let _ = release.changed().await;
        }
        if crate::worktree::session_busy(inner, id).await {
            return Err(stale());
        }
        *inner.runtime(id).await.turbo_boundary.write() = None;
    }
    if !inner.sessions.holds_write_lease(root) {
        return Err(stale());
    }
    trees::close(home, binding).await
}
