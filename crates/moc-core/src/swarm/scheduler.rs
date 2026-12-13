//! 邮箱是持久工作意图；running 是拿到提示锁前的进程内预留。两者都在同一个群锁下变更。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use moc_protocol::methods::{
    AgentStatus, InputPart, OperationKind, PromptParams, SessionAutonomy,
    SessionModelOverflowAction, SwarmPhase, SwarmStatus,
};

use super::board::active;
use super::journal::{Delivery, Tx};
use super::{COORDINATOR, invalid, stale, supported};
use crate::CoreError;
use crate::service::CoreInner;
use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
use crate::service::prompt::PromptRun;
use crate::session::SessionRecord;

pub(crate) fn kick(inner: &Arc<CoreInner>, root: &str, group: &str) {
    let inner = inner.clone();
    let (root, group) = (root.to_owned(), group.to_owned());
    tokio::spawn(async move {
        if let Err(error) = dispatch(&inner, &root, &group).await {
            tracing::warn!(%root, %error, "蜂群投递失败");
        }
    });
}

async fn dispatch(inner: &Arc<CoreInner>, root: &str, group: &str) -> Result<(), CoreError> {
    if inner.shutdown.is_cancelled() || inner.is_hibernating(root) {
        return Ok(());
    }
    let mut tx = Tx::open(inner, root).await?;
    let Some(caps) = tx.store.live.clone() else {
        return Ok(());
    };
    if tx.state.view.summary.swarm_id != group
        || tx.state.view.summary.paused
        || matches!(
            tx.state.view.summary.phase,
            SwarmPhase::Off | SwarmPhase::Pending
        )
    {
        return Ok(());
    }
    if tx.state.view.summary.phase == SwarmPhase::Running {
        tx.start_monitor();
    }
    let mut changed = false;
    for (name, delivery) in tx.state.mail.clone() {
        let m = tx.state.member(&name)?;
        let Some(id) = m.session_id.clone() else {
            continue;
        };
        if m.suspended
            || m.status == SwarmStatus::Stopped
            || tx.store.running.contains(&id)
            || tx.store.blocked.contains(&id)
            || inner.is_hibernating(root)
        {
            continue;
        }
        let record = inner.sessions.get(&id).await?;
        if let Some(release) = inner.operations.main_release(&id) {
            tx.defer(id, record, Some(release));
            continue;
        }
        let Ok(lock) = record.try_prompt_lock() else {
            tx.defer(id, record, None);
            continue;
        };
        // 切换模型落盘和名册展示必须一起提交，不能只更新子会话。
        changed |= m.next_model.is_some();
        let text = match delivery {
            Delivery::Brief => super::roster::brief(m),
            Delivery::Task(text) => text,
            Delivery::Board => format!(
                "Board update through #{}. Read relevant posts with read_board before responding.",
                tx.state.view.summary.head
            ),
            Delivery::Job => "A background job finished. Inspect the job notification.".into(),
            Delivery::Retry => String::new(),
        };
        let retry = text.is_empty();
        if let Err(e) = tx.switch_locked(&name, &record).await {
            let m = tx.state.member_mut(&name)?;
            m.suspended = true;
            m.reason = Some(e.to_string());
            changed = true;
            continue;
        }
        if name == COORDINATOR {
            let Ok(guard) = inner.operations.try_admit_main_internal(
                id.clone(),
                OperationKind::Prompt,
                &inner.shutdown,
            ) else {
                tx.defer(id.clone(), record, inner.operations.main_release(&id));
                continue;
            };
            let op = OperationContext::new(
                guard.operation_id.clone(),
                id.clone(),
                guard.cancel.clone(),
                caps.clone(),
                inner.session_hub(&id),
            );
            tx.store.running.insert(id.clone());
            CoreInner::spawn_detached_prompt(
                inner,
                op,
                guard,
                PromptParams {
                    session_id: id,
                    input: vec![InputPart::Text { text }],
                    mode: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                },
                record,
                lock,
                PromptRun::SwarmWake,
            )
            .await;
        } else {
            let info = record.state.lock().await.session_info();
            tx.store.running.insert(id.clone());
            if let Err(e) =
                crate::agents::activate_swarm(inner.clone(), caps.clone(), &info, text, retry, lock)
                    .await
            {
                tx.store.running.remove(&id);
                if let Some(release) = inner.operations.main_release(&id) {
                    tx.defer(id, record, Some(release));
                    continue;
                }
                let m = tx.state.member_mut(&name)?;
                m.suspended = true;
                m.reason = Some(e.to_string());
                changed = true;
            }
        }
    }
    if changed {
        tx.commit().await?;
    }
    Ok(())
}

impl Tx {
    /// 遇到压缩、切模等非提示操作时在群锁外等释放；每个收件人至多一个等待者。
    fn defer(
        &mut self,
        id: String,
        record: Arc<SessionRecord>,
        release: Option<tokio::sync::watch::Receiver<()>>,
    ) {
        self.store.blocked.insert(id.clone());
        let store = Arc::downgrade(tokio::sync::OwnedMutexGuard::mutex(&self.store));
        let inner = Arc::downgrade(&self.inner);
        let root = self.root.clone();
        let group = self.state.view.summary.swarm_id.clone();
        tokio::spawn(async move {
            if let Some(mut release) = release {
                let _ = release.changed().await;
            }
            drop(record.prompt_lock.lock().await);
            let (Some(inner), Some(store)) = (inner.upgrade(), store.upgrade()) else {
                return;
            };
            if store.lock().await.blocked.remove(&id) {
                kick(&inner, &root, &group);
            }
        });
    }
    pub(super) async fn switch_idle(&mut self, name: &str) -> Result<(), CoreError> {
        let Some(id) = self.state.member(name)?.session_id.clone() else {
            return Ok(());
        };
        if self.store.running.contains(&id) {
            return Ok(());
        }
        let record = self.inner.sessions.get(&id).await?;
        let _lock = record.try_prompt_lock()?;
        self.switch_locked(name, &record).await
    }

    async fn switch_locked(
        &mut self,
        name: &str,
        record: &Arc<SessionRecord>,
    ) -> Result<(), CoreError> {
        let m = self.state.member(name)?;
        let Some(selector) = &m.next_model else {
            return Ok(());
        };
        let id = m.session_id.as_deref().ok_or_else(stale)?;
        let caps = self.store.live.as_ref().ok_or_else(stale)?;
        let cwd = record.state.lock().await.session.cwd.clone();
        let model = self
            .inner
            .project_config(Path::new(&cwd))?
            .resolve_model(selector)?;
        self.inner
            .sessions
            .ensure_write_lease(id, record, &caps.frontend)
            .await?;
        let outcome = crate::service::model::switch(
            &self.inner,
            caps,
            &self.inner.shutdown,
            id,
            &model,
            SessionModelOverflowAction::Compact,
            false,
        )
        .await?;
        let m = self.state.member_mut(name)?;
        m.model = model.selector;
        m.next_model = None;
        if let Some(error) = outcome.compaction_error {
            m.reason = Some(error);
        }
        Ok(())
    }
}

/// 取得提示锁后再次核对身份，才允许进入供应商请求。普通会话不创建看板运行时。
pub(crate) async fn begin(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    record: &SessionRecord,
    run: PromptRun,
) -> Result<(), CoreError> {
    let id = &op.session_id;
    let (root, actor, group) = {
        let state = record.state.lock().await;
        if let Some(m) = state.swarm_member() {
            (
                state.session.parent_session_id.clone().ok_or_else(stale)?,
                m.name.clone(),
                m.swarm_id.clone(),
            )
        } else if let Some(c) = &state.swarm
            && c.summary.phase != SwarmPhase::Off
        {
            (id.clone(), COORDINATOR.into(), c.summary.swarm_id.clone())
        } else {
            return if run == PromptRun::SwarmWake {
                Err(stale())
            } else {
                Ok(())
            };
        }
    };
    if !supported(&op.capabilities.frontend) {
        return Err(invalid(moc_i18n::t!("core.swarm.unsupported")));
    }
    let mut tx = Tx::open(inner, &root).await?;
    if tx.state.view.summary.swarm_id != group
        || tx.state.view.summary.phase == SwarmPhase::Off
        || tx.state.member(&actor)?.session_id.as_ref() != Some(id)
        || inner.is_hibernating(&root)
    {
        return Err(stale());
    }
    if tx.state.view.summary.paused
        || (tx.store.live.is_none() && tx.state.view.summary.phase == SwarmPhase::Running)
    {
        return Err(invalid(moc_i18n::t!("core.swarm.paused")));
    }
    if run == PromptRun::SwarmWake
        && (!tx.store.running.contains(id) || !tx.state.mail.contains_key(&actor))
    {
        return Err(stale());
    }
    if actor != COORDINATOR && !tx.store.running.contains(id) {
        return Err(invalid(moc_i18n::t!("core.swarm.member")));
    }
    if actor == COORDINATOR {
        let state = record.state.lock().await;
        tx.state.member_mut(COORDINATOR)?.model = inner
            .project_config(Path::new(&state.session.cwd))?
            .resolve_model(&state.model)?
            .actual_selector()
            .into();
        tx.arm(op.capabilities.clone());
    }
    if run == PromptRun::SwarmWake {
        let delivery = tx.state.mail.remove(&actor).ok_or_else(stale)?;
        let before = record.state.lock().await.transcript.len();
        tx.state
            .delivering
            .insert(actor.clone(), (before, delivery));
    } else if run == PromptRun::Retry && matches!(tx.state.mail.get(&actor), Some(Delivery::Retry))
    {
        tx.state.mail.remove(&actor);
    }
    tx.store.running.insert(id.clone());
    let m = tx.state.member_mut(&actor)?;
    m.status = SwarmStatus::Working;
    m.suspended = false;
    m.reason = None;
    tx.commit().await
}

pub(super) fn stats(
    m: &mut moc_protocol::methods::SwarmMember,
    state: &crate::session::state::SessionState,
) {
    m.steps = state.model_usage.values().map(|u| u.calls).sum();
    m.tokens = state
        .model_usage
        .values()
        .map(|u| u64::from(u.usage.input_tokens) + u64::from(u.usage.output_tokens))
        .sum();
}

pub(crate) async fn after_root(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    normal: bool,
    error: Option<String>,
) -> Result<(), CoreError> {
    let root = &op.session_id;
    let mut tx = Tx::open(inner, root).await?;
    if !tx.store.running.remove(root) || tx.state.view.summary.phase == SwarmPhase::Off {
        return Ok(());
    }
    let paused = inner.is_hibernating(root) || tx.state.view.summary.paused;
    let m = tx.state.member_mut(COORDINATOR)?;
    m.status = if normal || paused {
        SwarmStatus::Waiting
    } else {
        SwarmStatus::Stopped
    };
    m.suspended = paused && !normal;
    m.reason = error.as_deref().map(crate::service::export::redact);
    let unattended = {
        let state = tx.record.state.lock().await;
        stats(m, &state);
        state.session.autonomy == SessionAutonomy::Unattended
    };
    if !paused || normal {
        tx.state.delivering.remove(COORDINATOR);
    }
    if tx.state.view.summary.phase == SwarmPhase::Pending {
        // 提交后只需人工处理草案，即便取消恰好发生在工具收尾窗口也不能卡死为待恢复。
        tx.state.view.summary.paused = false;
    }
    if !normal && !paused {
        tx.state.mail.remove(COORDINATOR);
    }
    let submitted = tx.store.submitted_by.take().as_deref() == Some(&op.operation_id);
    if normal
        && submitted
        && unattended
        && !paused
        && !op.cancel.is_cancelled()
        && tx.state.view.summary.phase == SwarmPhase::Pending
    {
        let draft = tx.state.clone();
        let launch = tx.launch(Some(true)).await;
        if op.cancel.is_cancelled() || inner.is_hibernating(root) || inner.shutdown.is_cancelled() {
            tx.state = draft;
            tx.posts.clear();
        } else if let Err(error) = launch {
            tx.state = draft;
            tx.posts.clear();
            tx.state.view.error = Some(error.to_string());
        }
    }
    if tx.state.view.summary.phase == SwarmPhase::Running {
        tx.start_monitor();
    }
    tx.commit().await
}

pub(super) async fn approval_error(
    inner: &Arc<CoreInner>,
    root: &str,
    group: &str,
    version: u64,
    error: &CoreError,
) {
    if let Ok(mut tx) = Tx::open(inner, root).await
        && tx.state.view.summary.swarm_id == group
        && tx.state.view.summary.version == version
        && tx.state.view.summary.phase == SwarmPhase::Pending
    {
        tx.state.view.error = Some(error.to_string());
        if let Err(e) = tx.commit().await {
            tracing::warn!(%e, "记录蜂群校验错误失败");
        }
    }
}

pub(crate) async fn after_child(
    inner: &Arc<CoreInner>,
    root: &str,
    id: &str,
    record: &SessionRecord,
) -> Result<(), CoreError> {
    let Some(identity) = record.state.lock().await.swarm_member().cloned() else {
        return Ok(());
    };
    let mut tx = Tx::open(inner, root).await?;
    if !tx.store.running.remove(id)
        || tx.state.view.summary.swarm_id != identity.swarm_id
        || tx.state.view.summary.phase == SwarmPhase::Off
    {
        return Ok(());
    }
    let actor = &identity.name;
    let Ok(m) = tx.state.member_mut(actor) else {
        return Ok(());
    };
    if m.session_id.as_deref() != Some(id) {
        return Ok(());
    }
    let (status, reason) = {
        let agents = inner.agents.lock().await;
        let runtime = agents.items.get(id).ok_or_else(stale)?;
        (runtime.info.status, runtime.info.last_message.clone())
    };
    let state = record.state.lock().await;
    stats(m, &state);
    m.activity = None;
    m.suspended = status == AgentStatus::Suspended;
    m.status = if matches!(status, AgentStatus::Stopped | AgentStatus::Failed) {
        SwarmStatus::Stopped
    } else {
        SwarmStatus::Waiting
    };
    m.reason = if m.suspended {
        state
            .last_suspend
            .as_ref()
            .and_then(|s| s.detail.as_deref().map(crate::service::export::redact))
            .or(reason)
    } else if m.status == SwarmStatus::Stopped {
        reason.as_deref().map(crate::service::export::redact)
    } else {
        None
    };
    drop(state);
    if m.status == SwarmStatus::Stopped {
        tx.state.mail.remove(actor);
        tx.state.delivering.remove(actor);
        if status == AgentStatus::Failed && tx.state.view.summary.phase == SwarmPhase::Running {
            tx.state.mail.entry(COORDINATOR.into()).or_insert_with(|| {
                Delivery::Task(format!(
                    "@{actor} stopped with an error. Check swarm status before reassigning work."
                ))
            });
        }
    } else if !m.suspended {
        if tx.state.view.summary.phase == SwarmPhase::Running
            && inner.runtime(id).await.jobs.wants_wake()
        {
            tx.state.mail.entry(actor.clone()).or_insert(Delivery::Job);
        } else if matches!(tx.state.mail.get(actor), Some(Delivery::Job)) {
            // 当前轮已消费后台通知，不再为同一条作业结果请求模型。
            tx.state.mail.remove(actor);
        }
        tx.state.delivering.remove(actor);
    }
    tx.commit().await
}

pub(crate) async fn job_done(inner: &Arc<CoreInner>, id: &str) -> Result<(), CoreError> {
    let record = inner.sessions.get(id).await?;
    let (root, name) = {
        let state = record.state.lock().await;
        let Some(m) = state.swarm_member() else {
            return Ok(());
        };
        (
            state.session.parent_session_id.clone().ok_or_else(stale)?,
            m.name.clone(),
        )
    };
    let mut tx = Tx::open(inner, &root).await?;
    if tx.store.live.is_some()
        && tx.state.view.summary.phase == SwarmPhase::Running
        && tx.state.member(&name)?.session_id.as_deref() == Some(id)
        && inner.runtime(id).await.jobs.wants_wake()
    {
        tx.state.mail.entry(name).or_insert(Delivery::Job);
        tx.commit().await?;
    }
    Ok(())
}

pub(super) async fn cancel_sessions(inner: &CoreInner, ids: &[String]) {
    for id in ids {
        inner.supervisor.remove(id);
        inner.operations.cancel_main(id, None);
        if let Some(agent) = inner.agents.lock().await.items.get(id) {
            // 尚未进入主操作槽的排队任务也必须立即取消。
            agent.cancel.cancel();
        }
        inner.interactions.cancel_all_for_session(id);
        let runtime = inner.runtimes.lock().await.get(id).cloned();
        if let Some(rt) = runtime {
            rt.jobs.suppress_wake(true);
            rt.jobs.kill_all().await;
        }
    }
}

pub(crate) async fn stop_runtime(inner: &Arc<CoreInner>, root: &str) {
    let runtime = inner.runtimes.lock().await.get(root).cloned();
    let Some(store) = runtime.as_ref().and_then(|rt| rt.swarm.get()) else {
        return;
    };
    let mut store = store.lock().await;
    store.disarm();
    let ids: Vec<_> = store
        .session_ids()
        .filter(|id| id.as_str() != root)
        .cloned()
        .collect();
    store.running.clear();
    drop(store);
    cancel_sessions(inner, &ids).await;
}

pub(crate) async fn pause(inner: &Arc<CoreInner>, root: &str) -> Result<(), CoreError> {
    let runtime = inner.runtimes.lock().await.get(root).cloned();
    if !runtime.is_some_and(|rt| rt.swarm.get().is_some()) {
        return Ok(());
    }
    // 回退到首次建群之前，运行时缓存仍可能存在，但当前分支已没有蜂群。
    if inner
        .sessions
        .get(root)
        .await?
        .state
        .lock()
        .await
        .swarm
        .is_none()
    {
        return Ok(());
    }
    let mut tx = Tx::open(inner, root).await?;
    if tx.store.live.is_none() {
        return Ok(());
    }
    if tx.state.view.summary.phase == SwarmPhase::Running || !tx.store.running.is_empty() {
        tx.store.submitted_by = None;
        tx.state.view.summary.paused = tx.state.view.summary.phase != SwarmPhase::Pending;
        for m in tx.state.view.members.iter_mut().filter(|m| active(m)) {
            if m.status == SwarmStatus::Working {
                m.suspended = true;
            }
        }
        tx.commit().await?;
    } else {
        tx.store.disarm();
    }
    Ok(())
}

/// 统一恢复只唤醒真正中断的工作；已停驻的成员仍在等待，绝不重发首批简报。
pub(crate) async fn resume(
    inner: &Arc<CoreInner>,
    root: &str,
    caps: &ClientCapabilitySnapshot,
) -> Result<usize, CoreError> {
    if !supported(&caps.frontend) {
        return Ok(0);
    }
    let record = inner.sessions.get(root).await?;
    if record
        .state
        .lock()
        .await
        .swarm
        .as_ref()
        .is_none_or(|c| c.summary.phase == SwarmPhase::Off)
    {
        return Ok(0);
    }
    let mut tx = Tx::open(inner, root).await?;
    let restarted = tx.store.live.is_none();
    let was_paused = tx.state.view.summary.paused
        || (restarted && tx.state.view.summary.phase == SwarmPhase::Running);
    tx.arm(caps.clone());
    tx.state.view.summary.paused = false;
    tx.store.submitted_by = None;
    let mut count = 0;
    for m in &mut tx.state.view.members {
        if !active(m) || m.status == SwarmStatus::Stopped {
            continue;
        }
        if m.suspended || (restarted && m.status == SwarmStatus::Working) {
            if let Some((before, delivery)) = tx.state.delivering.remove(&m.name) {
                let record = inner
                    .sessions
                    .get(m.session_id.as_deref().ok_or_else(stale)?)
                    .await?;
                if record.state.lock().await.transcript.len() == before {
                    tx.state.mail.insert(m.name.clone(), delivery);
                }
            }
            m.suspended = false;
            if m.kind.is_some() {
                let provider = m.model.split('/').next().unwrap_or_default();
                let gate = inner.provider_gate(provider);
                gate.clear_quota_block();
                gate.enable_burst_pacing(Duration::from_secs(10));
                tx.state
                    .mail
                    .entry(m.name.clone())
                    .or_insert(Delivery::Retry);
                count += 1;
            }
        }
    }
    if was_paused || count != 0 || !tx.state.mail.is_empty() {
        if tx.state.view.summary.phase == SwarmPhase::Running {
            tx.start_monitor();
        }
        tx.commit().await?;
        return Ok(count.max(1));
    }
    Ok(0)
}
