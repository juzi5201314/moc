//! 邮箱是持久工作意图；running 是拿到提示锁前的进程内预留。两者都在同一个群锁下变更。

use std::path::Path;
use std::sync::Arc;

use moc_protocol::methods::{
    AgentStatus, InputPart, PromptParams, SessionAutonomy, SessionModelOverflowAction, SwarmPhase,
    SwarmStatus, SwarmWakeKind, SwarmWakeMeta,
};

use super::journal::{Delivery, Tx};
use super::{COORDINATOR, invalid, stale, supported};
use crate::CoreError;
use crate::service::CoreInner;
use crate::service::operation::OperationContext;
use crate::service::prompt::PromptRun;
use crate::session::SessionRecord;

pub(crate) fn kick(inner: &Arc<CoreInner>, root: &str, group: &str) {
    let inner = inner.clone();
    let (root, group) = (root.to_owned(), group.to_owned());
    moc_shared::task::spawn(async move {
        if let Err(error) = dispatch(&inner, &root, &group).await {
            tracing::warn!(%root, %error, "蜂群投递失败");
        }
    });
}

pub(super) async fn dispatch(
    inner: &Arc<CoreInner>,
    root: &str,
    group: &str,
) -> Result<(), CoreError> {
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
        let Ok(m) = tx.state.member(&name) else {
            // 已退役或不存在的残留邮箱项直接清理，避免中止其余成员投递。
            tx.state.mail.remove(&name);
            tx.state.delivering.remove(&name);
            changed = true;
            continue;
        };
        let Some(id) = m.session_id.clone() else {
            continue;
        };
        if m.suspended
            || m.status == SwarmStatus::Stopped
            || tx.store.running.contains(&id)
            || tx.store.recovering.contains(&id)
            || tx.store.blocked.contains(&id)
            || inner.is_hibernating(root)
        {
            continue;
        }
        if let Some(name) = &m.workspace {
            if tx.store.frozen.contains(name)
                || !tx.state.workspaces.get(name).is_some_and(|t| t.ready())
            {
                continue;
            }
            if let Err(error) = tx.attach_tree(m, &id).await {
                let name = name.clone();
                tx.block_workspace(&name, &error);
                changed = true;
                continue;
            }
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
        // 已写入的在途输入先续跑；并发到达的新投递仍留在邮箱，不能追加为重试输入。
        let retry = matches!(delivery, Delivery::Retry) || tx.state.delivering.contains_key(&name);
        if !retry
            && matches!(delivery, Delivery::Job)
            && !inner.runtime(&id).await.jobs.wants_wake()
        {
            // 重启或并发轮已消化后台通知时，直接清理过期 Job 投递，不再无故唤醒模型。
            tx.state.mail.remove(&name);
            changed = true;
            continue;
        }
        // 切换模型持久化与名册展示必须一起提交，不能只更新子会话。
        changed |= m.next_model.is_some();
        let (text, wake_meta) = if retry {
            (String::new(), None)
        } else {
            match delivery {
                Delivery::Brief => (
                    super::roster::worker_brief(m),
                    Some(SwarmWakeMeta {
                        swarm_id: group.to_owned(),
                        kind: SwarmWakeKind::Brief,
                        head: None,
                    }),
                ),
                Delivery::Task(text) => (
                    text,
                    Some(SwarmWakeMeta {
                        swarm_id: group.to_owned(),
                        kind: SwarmWakeKind::Task,
                        head: None,
                    }),
                ),
                Delivery::Board => {
                    let head = tx.state.view.summary.head;
                    (
                        format!(
                            "Board update through #{head}. Read relevant posts with read_board before responding.",
                        ),
                        Some(SwarmWakeMeta {
                            swarm_id: group.to_owned(),
                            kind: SwarmWakeKind::Board,
                            head: Some(head),
                        }),
                    )
                }
                Delivery::Job => (String::new(), None),
                Delivery::Retry => (String::new(), None),
            }
        };
        if let Err(e) = tx.switch_locked(&name, &record).await {
            let m = tx.state.member_mut(&name)?;
            m.suspended = true;
            m.reason = Some(crate::service::export::redact(&e.to_string()));
            changed = true;
            continue;
        }
        if name == COORDINATOR {
            let Ok(guard) = inner
                .operations
                .try_admit_main_internal(id.clone(), &inner.shutdown)
            else {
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
                    input: if retry || text.is_empty() {
                        Vec::new()
                    } else {
                        vec![InputPart::Text { text }]
                    },
                    mode: None,
                    enter_plan: false,
                    enter_goal: false,
                    grill: None,
                    agent_message: None,
                    goal_round: None,
                    max_turns: None,
                },
                record,
                lock,
                if retry {
                    PromptRun::SwarmRetry
                } else {
                    PromptRun::SwarmWake(wake_meta)
                },
            )
            .await;
        } else {
            let info = record.state.lock().await.session_info();
            if inner
                .runtime(&id)
                .await
                .agent_finishing
                .load(std::sync::atomic::Ordering::Acquire)
            {
                tx.defer(id, record, None);
                continue;
            }
            tx.store.running.insert(id.clone());
            if let Err(e) = crate::agents::activate_swarm(
                inner.clone(),
                caps.clone(),
                &info,
                lock,
                if retry {
                    crate::agents::SwarmTurn::Retry(crate::service::operation::Recovery::Internal)
                } else {
                    crate::agents::SwarmTurn::Wake {
                        text,
                        meta: wake_meta,
                    }
                },
            )
            .await
            {
                tx.store.running.remove(&id);
                if let Some(release) = inner.operations.main_release(&id) {
                    tx.defer(id, record, Some(release));
                    continue;
                }
                let m = tx.state.member_mut(&name)?;
                m.suspended = true;
                m.reason = Some(crate::service::export::redact(&e.to_string()));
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
        moc_shared::task::spawn(async move {
            if let Some(mut release) = release {
                let _ = release.changed().await;
            }
            drop(record.prompt_lock.lock().await);
            if let Some(inner) = inner.upgrade() {
                inner.runtime(&id).await.wait_agent_finish().await;
            }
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
        // 刚收尾尚未释放提示锁时保留 next_model，留待下次投递在 switch_locked 中切换。
        let Ok(_lock) = record.try_prompt_lock() else {
            return Ok(());
        };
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
        // 群锁下只持久化换模；必要的压缩由下轮提示在锁外处理，不能因换模本身向上游付费。
        crate::service::model::switch(
            &self.inner,
            caps,
            &self.inner.shutdown,
            id,
            &model,
            SessionModelOverflowAction::Switch,
            false,
        )
        .await?;
        let m = self.state.member_mut(name)?;
        m.model = model.selector;
        m.next_model = None;
        Ok(())
    }
}

/// 取得提示锁后再次核对身份，才允许进入供应商请求。普通会话不创建看板运行时。
pub(crate) async fn begin(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    record: &SessionRecord,
    run: &PromptRun,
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
            return if matches!(run, PromptRun::SwarmWake(_) | PromptRun::SwarmRetry) {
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
    let paused = tx.state.view.summary.paused
        || (tx.store.live.is_none() && tx.state.view.summary.phase == SwarmPhase::Running);
    if paused {
        if actor == COORDINATOR && *run == PromptRun::Normal {
            // 先按冷恢复投影，将上次退出/暂停前在途或排队的成员锁在 suspended 隔离态，
            // 再解除群级暂停锁，允许用户直接与协调者对话而不会擅自拉起中断工蜂。
            let was_paused = tx.state.view.summary.paused;
            tx.project_recovery();
            tx.state.view.summary.paused = false;
            if was_paused {
                tx.state.view.summary.version += 1;
            }
            tx.state.delivering.remove(COORDINATOR);
            if matches!(tx.state.mail.get(COORDINATOR), Some(Delivery::Retry)) {
                tx.state.mail.remove(COORDINATOR);
            }
        } else {
            return Err(invalid(moc_i18n::t!("core.swarm.paused")));
        }
    }
    if matches!(run, PromptRun::SwarmWake(_) | PromptRun::SwarmRetry)
        && (!tx.store.running.contains(id) || !tx.state.mail.contains_key(&actor))
    {
        return Err(stale());
    }
    if actor != COORDINATOR && !tx.store.running.contains(id) {
        return Err(invalid(moc_i18n::t!("core.swarm.member")));
    }
    if actor != COORDINATOR {
        tx.attach_tree(tx.state.member(&actor)?, id).await?;
        // 工蜂的简报和看板引用的是协调者的 local://，冷恢复时也要补齐本会话副本。
        let plan = {
            let parent = tx.record.state.lock().await;
            parent.executing_plan().and_then(|(plan, at)| {
                let run = crate::tools::acceptance::active(&parent)?;
                (run.strategy == moc_protocol::PlanStrategy::Swarm
                    && run.approval.contract.plan_id == plan.plan_id
                    && parent.transcript[at].message.text() == tx.state.view.goal)
                    .then(|| plan.clone())
            })
        };
        if let Some(plan) = plan {
            crate::service::mode::materialize_plan(record, &plan).await?;
        }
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
    if run.is_swarm_wake() {
        let delivery = tx.state.mail.remove(&actor).ok_or_else(stale)?;
        let before = record.state.lock().await.transcript.len();
        tx.state
            .delivering
            .insert(actor.clone(), (before, delivery));
    } else if matches!(run, PromptRun::Retry | PromptRun::SwarmRetry)
        && matches!(tx.state.mail.get(&actor), Some(Delivery::Retry))
    {
        tx.state.mail.remove(&actor);
    }
    tx.store.recovering.remove(id);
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
    let usage = if m.kind.is_none() {
        &state.swarm_usage
    } else {
        &state.model_usage
    };
    stats_from_usage(m, usage);
}

pub(super) fn stats_from_usage(
    m: &mut moc_protocol::methods::SwarmMember,
    usage: &std::collections::BTreeMap<String, crate::session::state::ModelUsage>,
) {
    m.steps = usage
        .values()
        .map(|u| u.calls.saturating_sub(u.cancelled_calls))
        .sum();
    m.tokens = usage
        .values()
        .map(|u| u.usage.input_tokens.saturating_add(u.usage.output_tokens))
        .sum();
}

pub(crate) async fn after_root(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    normal: bool,
    interrupted: bool,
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
    m.suspended = (paused || interrupted) && !normal;
    m.reason = error.as_deref().map(crate::service::export::redact);
    let unattended = {
        let state = tx.record.state.lock().await;
        stats(m, &state);
        if interrupted && m.reason.is_none() {
            m.reason = state
                .last_suspend
                .as_ref()
                .and_then(|s| s.detail.as_deref())
                .map(crate::service::export::redact);
        }
        state.session.autonomy == SessionAutonomy::Unattended
    };
    if !m.suspended || tx.state.view.summary.phase == SwarmPhase::Pending {
        tx.state.delivering.remove(COORDINATOR);
    }
    if tx.state.view.summary.phase == SwarmPhase::Pending {
        // 提交后只需人工处理草案，即便取消恰好发生在工具收尾窗口也不能卡死为待恢复。
        tx.state.member_mut(COORDINATOR)?.suspended = false;
        tx.state.view.summary.paused = false;
    }
    if !normal && !paused && !interrupted {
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
    let is_worker = {
        let Ok(m) = tx.state.member_mut(actor) else {
            return Ok(());
        };
        if m.session_id.as_deref() != Some(id) {
            return Ok(());
        }
        m.kind.is_some_and(|k| !k.auxiliary())
    };
    let (status, reason, auto_recovering) = {
        let agents = inner.agents.lock().await;
        let runtime = agents.items.get(id).ok_or_else(stale)?;
        (
            runtime.info.status,
            runtime.info.last_message.clone(),
            runtime.info.auto_recovering,
        )
    };
    let keep_paused = tx.state.member(actor)?.suspended;
    // 瞬态故障已交由 AgentSupervisor 后台静默自动恢复：保持工蜂为 Working（不标中断、不清空 delivering、不打扰协调者）。
    if status == AgentStatus::Suspended && auto_recovering && !keep_paused {
        tx.store.recovering.insert(id.to_owned());
        let state = record.state.lock().await;
        let m = tx.state.member_mut(actor)?;
        stats(m, &state);
        m.status = SwarmStatus::Working;
        m.suspended = false;
        m.activity = None;
        m.reason = None;
        return tx.commit().await;
    }
    tx.store.recovering.remove(id);
    let (next_reason, suspend_kind, worker_model, worker_cwd) = {
        let state = record.state.lock().await;
        let m = tx.state.member_mut(actor)?;
        stats(m, &state);
        m.activity = None;
        m.suspended = keep_paused || matches!(status, AgentStatus::Suspended | AgentStatus::Failed);
        m.status = if matches!(status, AgentStatus::Stopped | AgentStatus::Failed) {
            SwarmStatus::Stopped
        } else {
            SwarmStatus::Waiting
        };
        m.reason = if status == AgentStatus::Suspended {
            state
                .last_suspend
                .as_ref()
                .and_then(|s| s.detail.as_deref().map(crate::service::export::redact))
                .or_else(|| reason.as_deref().map(crate::service::export::redact))
        } else if m.status == SwarmStatus::Stopped {
            reason.as_deref().map(crate::service::export::redact)
        } else {
            None
        };
        (
            m.reason.clone(),
            state.last_suspend.as_ref().map(|s| s.reason),
            m.model.clone(),
            state.session.cwd.clone(),
        )
    };
    if status == AgentStatus::Completed {
        tx.state.notified_failed_members.remove(actor);
        tx.state.notified_failed_models.remove(&worker_model);
    }
    let stopped_unpaused =
        matches!(status, AgentStatus::Stopped | AgentStatus::Failed) && !keep_paused;
    if stopped_unpaused {
        tx.state.mail.remove(actor);
        if status == AgentStatus::Stopped {
            tx.state.delivering.remove(actor);
        }
    } else if !tx.state.member(actor)?.suspended {
        if tx.state.view.summary.phase == SwarmPhase::Running
            && inner.runtime(id).await.jobs.wants_wake()
        {
            tx.state.mail.entry(actor.clone()).or_insert(Delivery::Job);
        } else if matches!(tx.state.mail.get(actor), Some(Delivery::Job)) {
            // 当前轮已消费后台通知，不再为同一条作业结果请求模型。
            tx.state.mail.remove(actor);
        }
        tx.state.delivering.remove(actor);
    } else if status == AgentStatus::Completed {
        // 批量暂停与本轮正常收尾竞态时保留挂起态，同时清掉已完成的投递标记避免恢复时重复续跑。
        tx.state.delivering.remove(actor);
    }
    // 同属协调者自身限流域/模型的 Escalated 挂起（如配额/鉴权耗尽）保持静默等人工介入，
    // 避免自动唤醒协调者撞上同一限制或抢占会话锁。
    let same_scope_escalation = status == AgentStatus::Suspended
        && suspend_kind == Some(moc_protocol::methods::SuspendReasonKind::Escalated)
        && shares_coordinator_rate_scope(inner, &tx.state, &worker_cwd, &worker_model);
    let notify_coordinator = is_worker
        && !keep_paused
        && !same_scope_escalation
        && matches!(
            status,
            AgentStatus::Failed | AgentStatus::Stopped | AgentStatus::Suspended
        )
        && tx.state.view.summary.phase == SwarmPhase::Running
        && !tx.state.view.summary.paused
        && !inner.is_hibernating(root)
        && !inner.shutdown.is_cancelled()
        && tx
            .state
            .member(COORDINATOR)
            .is_ok_and(|lead| !lead.suspended && lead.status != SwarmStatus::Stopped);
    if notify_coordinator {
        notify_coordinator_worker_ended(
            &mut tx,
            actor,
            &worker_model,
            status,
            next_reason.as_deref(),
        );
    }
    tx.commit().await
}

/// 供 `AgentSupervisor` 在探针放行或健康信号触发时受控重入蜂群工蜂。
pub(crate) async fn supervisor_wake(
    inner: &Arc<CoreInner>,
    root: &str,
    id: &str,
    recovery: crate::service::operation::Recovery,
) -> Result<crate::agents::supervisor::WakeOutcome, CoreError> {
    use crate::agents::supervisor::WakeOutcome::*;
    if inner.shutdown.is_cancelled() {
        return Ok(Stale);
    }
    if inner.is_hibernating(root) || inner.is_hibernating(id) {
        return Ok(Busy);
    }
    let record = inner.sessions.get(id).await?;
    let Some(identity) = record.state.lock().await.swarm_member().cloned() else {
        return Ok(Stale);
    };
    let mut tx = Tx::open(inner, root).await?;
    if !tx.store.recovering.contains(id)
        || tx.state.view.summary.swarm_id != identity.swarm_id
        || tx.state.view.summary.phase != SwarmPhase::Running
    {
        return Ok(Stale);
    }
    let Some(caps) = tx.store.live.clone() else {
        return Ok(Stale);
    };
    let Ok(m) = tx.state.member(&identity.name) else {
        return Ok(Stale);
    };
    if tx.state.view.summary.paused
        || m.session_id.as_deref() != Some(id)
        || m.suspended
        || m.status == SwarmStatus::Stopped
        || tx.store.running.contains(id)
    {
        return Ok(Stale);
    }
    let Ok(lock) = record.try_prompt_lock() else {
        return Ok(Busy);
    };
    let switched = m.next_model.is_some();
    tx.switch_locked(&identity.name, &record).await?;
    let info = record.state.lock().await.session_info();
    crate::agents::activate_swarm(
        inner.clone(),
        caps,
        &info,
        lock,
        crate::agents::SwarmTurn::Retry(recovery),
    )
    .await?;
    tx.store.recovering.remove(id);
    tx.store.running.insert(id.to_owned());
    if switched {
        tx.commit().await?;
    }
    Ok(Started)
}

/// 供 `AgentSupervisor` 在恢复窗口耗尽或配额熔断时同步蜂群成员为挂起中断态，并按去重规则通知协调者。
pub(crate) async fn supervisor_escalate(
    inner: &Arc<CoreInner>,
    root: &str,
    id: &str,
    detail: Option<&str>,
) -> Result<(), CoreError> {
    let record = inner.sessions.get(id).await?;
    let Some(identity) = record.state.lock().await.swarm_member().cloned() else {
        return Ok(());
    };
    let mut tx = Tx::open(inner, root).await?;
    tx.store.recovering.remove(id);
    if tx.state.view.summary.swarm_id != identity.swarm_id
        || tx.state.view.summary.phase == SwarmPhase::Off
    {
        return Ok(());
    }
    let actor = &identity.name;
    let (is_worker, already_suspended, worker_model) = {
        let Ok(m) = tx.state.member(actor) else {
            return Ok(());
        };
        if m.session_id.as_deref() != Some(id) {
            return Ok(());
        }
        (
            m.kind.is_some_and(|k| !k.auxiliary()),
            m.suspended,
            m.model.clone(),
        )
    };
    let worker_cwd = {
        let state = record.state.lock().await;
        let m = tx.state.member_mut(actor)?;
        stats(m, &state);
        m.activity = None;
        m.status = SwarmStatus::Waiting;
        m.suspended = true;
        m.reason = detail.map(crate::service::export::redact);
        state.session.cwd.clone()
    };
    let next_reason = tx.state.member(actor)?.reason.clone();
    let same_scope_escalation =
        shares_coordinator_rate_scope(inner, &tx.state, &worker_cwd, &worker_model);
    let notify_coordinator = is_worker
        && !already_suspended
        && !same_scope_escalation
        && tx.state.view.summary.phase == SwarmPhase::Running
        && !tx.state.view.summary.paused
        && !inner.is_hibernating(root)
        && !inner.shutdown.is_cancelled()
        && tx
            .state
            .member(COORDINATOR)
            .is_ok_and(|lead| !lead.suspended && lead.status != SwarmStatus::Stopped);
    if notify_coordinator {
        notify_coordinator_worker_ended(
            &mut tx,
            actor,
            &worker_model,
            AgentStatus::Suspended,
            next_reason.as_deref(),
        );
    } else if is_worker && !already_suspended {
        let control_text = match next_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(text) => format!("suspended: {}", super::board::truncate_clean(text, 360)),
            None => "suspended".to_owned(),
        };
        tx.control_post(actor, control_text);
    }
    tx.commit().await
}

fn shares_coordinator_rate_scope(
    inner: &CoreInner,
    state: &super::journal::State,
    cwd: &str,
    worker_model: &str,
) -> bool {
    let Ok(lead) = state.member(COORDINATOR) else {
        return false;
    };
    if lead.model == worker_model {
        return true;
    }
    match (
        inner.recovery_key(cwd, &lead.model),
        inner.recovery_key(cwd, worker_model),
    ) {
        (Some(lead_key), Some(worker_key)) => lead_key == worker_key,
        _ => false,
    }
}

fn notify_coordinator_worker_ended(
    tx: &mut Tx,
    actor: &str,
    model: &str,
    status: AgentStatus,
    reason: Option<&str>,
) {
    let label = match status {
        AgentStatus::Failed => "failed",
        AgentStatus::Suspended => "suspended",
        AgentStatus::Stopped => "stopped",
        _ => return,
    };
    let detail = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| super::board::truncate_clean(s, 360));
    let control_text = match &detail {
        Some(text) => format!("{label}: {text}"),
        None => label.to_owned(),
    };
    tx.control_post(actor, control_text);
    let line = match &detail {
        Some(text) => format!("Worker @{actor} (model `{model}`) ended with {label}: {text}"),
        None => format!("Worker @{actor} (model `{model}`) ended with {label}."),
    };
    let already_notified = tx.state.notified_failed_members.contains(actor)
        || (!model.is_empty() && tx.state.notified_failed_models.contains(model));
    if already_notified {
        // 协调者尚未消费上一条待投递的故障通知时可顺手合并行，已通知过则绝不重复唤醒。
        if let Some(Delivery::Task(existing)) = tx.state.mail.get_mut(COORDINATOR)
            && !existing.contains(&format!("@{actor} "))
            && existing.len() < 1200
        {
            existing.push('\n');
            existing.push_str(&line);
        }
        return;
    }
    tx.state.notified_failed_members.insert(actor.to_owned());
    if !model.is_empty() {
        tx.state.notified_failed_models.insert(model.to_owned());
    }
    let note = format!(
        "{line} Kernel automatic retries have already stopped for this failure. Treat model `{model}` as unhealthy until user intervention: do NOT call swarm(action=\"resume\") or swarm(action=\"model\") on your own, and do NOT spawn a replacement worker on a different model. Inspect swarm(action=\"status\") once if needed, stop dispatching work dependent on this failing model, report the exact failure to the user, and end your turn to wait for user recovery."
    );
    match tx.state.mail.get_mut(COORDINATOR) {
        Some(Delivery::Task(existing)) => {
            if !existing.contains(&format!("@{actor} ")) && existing.len() < 1200 {
                existing.push('\n');
                existing.push_str(&line);
            }
        }
        Some(Delivery::Retry | Delivery::Brief) => {}
        Some(slot) => {
            *slot = Delivery::Task(note);
        }
        None => {
            tx.state
                .mail
                .insert(COORDINATOR.into(), Delivery::Task(note));
        }
    }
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

pub(super) async fn pause_sessions(
    inner: &Arc<CoreInner>,
    root: &str,
    ids: &[String],
) -> Result<(), CoreError> {
    let mut settled_auto_recovering = Vec::new();
    for id in ids {
        inner.operations.cancel_main(id, None);
        {
            let mut agents = inner.agents.lock().await;
            if let Some(agent) = agents.items.get_mut(id) {
                if agent.info.status == AgentStatus::Suspended && agent.info.auto_recovering {
                    settled_auto_recovering.push((id.clone(), agent.operation_id.clone()));
                } else {
                    agent.cancel.cancel();
                }
            }
        }
        inner.interactions.cancel_all_for_session(id);
    }
    for (id, owner) in settled_auto_recovering {
        crate::service::pause::pause_queued(
            inner,
            id,
            owner,
            moc_protocol::SuspendReasonKind::UserPaused,
            Vec::new(),
        )
        .await?;
    }
    let store = inner
        .runtimes
        .lock()
        .await
        .get(root)
        .and_then(|rt| rt.swarm.get().cloned());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut done = true;
        {
            let agents = inner.agents.lock().await;
            if ids.iter().any(|id| {
                agents
                    .items
                    .get(id)
                    .is_some_and(|rt| crate::agents::live(rt.info.status))
            }) {
                done = false;
            }
        }
        if done {
            let runtimes = inner.runtimes.lock().await;
            if ids.iter().any(|id| {
                runtimes.get(id).is_some_and(|rt| {
                    rt.agent_finishing
                        .load(std::sync::atomic::Ordering::Acquire)
                })
            }) {
                done = false;
            }
        }
        if done && let Some(store) = store.as_ref() {
            let running = &store.lock().await.running;
            if ids.iter().any(|id| running.contains(id)) {
                done = false;
            }
        }
        if done {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(%root, "等待蜂群成员挂起收尾超时");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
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

/// 淘汰已移除（`Killed`）或随蜂群退出归档的失败/中断成员：先在注册表中置位归档态并取消在途运行，
/// 再向根会话推送 `AgentStatusChanged(Archived)`，避免已死亡工蜂继续在子代理面板排在前列标红。
pub(super) async fn retire_sessions(inner: &CoreInner, root: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let now = crate::session::store::now_ms();
    {
        let mut registry = inner.agents.lock().await;
        for id in ids {
            if let Some(runtime) = registry.items.get_mut(id) {
                runtime.retired = true;
                runtime.user_cancelled = true;
                runtime.info.status = AgentStatus::Archived;
                runtime.info.suspend_reason = None;
                runtime.info.auto_recovering = false;
                runtime.info.retry_at_ms = None;
                runtime.info.updated_at_ms = now;
                runtime.active_tools.clear();
                runtime.notify.notify_waiters();
            }
        }
        crate::agents::prune_terminal_agents(&mut registry);
    }
    cancel_sessions(inner, ids).await;
    for id in ids {
        inner.publish_session_update(
            root,
            None,
            moc_protocol::methods::SessionUpdate::AgentStatusChanged {
                agent_id: id.clone(),
                status: AgentStatus::Archived,
                last_message: None,
                suspend_reason: None,
                auto_recovering: false,
                retry_at_ms: None,
            },
        );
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
    store.recovering.clear();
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
    // Running 态且仍有活跃非辅助工蜂时（即便全员停在 swarm_wait）仍持有进程内调度与监控定时器，停机时须持久化暂停态以便重启后提示恢复。
    let should_pause =
        (tx.state.view.summary.phase == SwarmPhase::Running && tx.state.has_active_workers())
            || !tx.store.running.is_empty()
            || !tx.store.recovering.is_empty()
            || !tx.state.mail.is_empty()
            || tx.state.view.members.iter().any(|m| {
                super::board::active(m) && (m.status == SwarmStatus::Working || m.suspended)
            });
    if should_pause {
        tx.store.submitted_by = None;
        tx.state.view.summary.paused = tx.state.view.summary.phase != SwarmPhase::Pending;
        tx.project_recovery();
        tx.commit().await?;
    } else {
        tx.store.disarm();
    }
    Ok(())
}
