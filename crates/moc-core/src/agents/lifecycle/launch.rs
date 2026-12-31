//! 所有子提示在这里接管已有预留或取得缺少的预留，提交后只有托管任务能收尾。
use super::{AgentFinishGuard, SwarmTurn, child_cancel, finish, record_fusion_anchor};
use crate::CoreError;
use crate::agents::{
    self, AgentRuntime, info_from_session, invalid, preset, roles, sidekick, spawn,
};
use crate::service::{
    CoreInner,
    operation::{ClientCapabilitySnapshot, OperationContext, Recovery},
    prompt::{self, LockedPrompt, PromptRun, review::Progress},
    to_rpc,
};
use crate::session::{SessionRecord, state::SessionState};
use moc_protocol::{
    AgentMessageMeta, AgentStatus, InputPart, PromptParams, PromptResult, RpcError, SessionInfo,
    SessionUpdate,
};
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::{Notify, OwnedMutexGuard, oneshot};
use tokio_util::sync::CancellationToken;

type Completion = oneshot::Sender<Result<PromptResult, RpcError>>;

pub(in crate::agents) enum Turn {
    First {
        task: String,
        parent: Box<SessionState>,
        awaited: bool,
    },
    Message {
        text: String,
        agent: Option<AgentMessageMeta>,
        awaited: bool,
        anchored: bool,
    },
    Retry {
        awaited: bool,
        recovery: Recovery,
    },
    Swarm(SwarmTurn),
    Managed {
        input: Option<moc_llm::Message>,
        cancel: CancellationToken,
        finished: Completion,
    },
    Review {
        input: Option<String>,
        cancel: CancellationToken,
        progress: Arc<Progress>,
        finished: Completion,
    },
}

/// 仅在本模块完成身份核验、登记后才能向提示循环交出凭据。
pub(crate) struct ChildPrompt(LockedPrompt);

impl ChildPrompt {
    pub(crate) fn into_locked(self) -> LockedPrompt {
        self.0
    }
}

async fn check_child(
    inner: &CoreInner,
    record: &SessionRecord,
    session: &SessionInfo,
) -> Result<(), CoreError> {
    if record.retired_actor() {
        return Err(CoreError::ArchivedActor);
    }
    let parent = session
        .parent_session_id
        .as_ref()
        .ok_or_else(|| invalid("Missing agent parent"))?;
    if !session.is_subagent()
        || inner
            .sessions
            .orphan_marks(parent)
            .await
            .contains(&session.id)
    {
        return Err(invalid("Inactive subagent branch"));
    }
    Ok(())
}

/// 两种重答都在改写前经过这里。调用者一直持有原提示锁和主操作槽。
pub(crate) async fn before_reask(
    inner: &CoreInner,
    record: &SessionRecord,
) -> Result<(), CoreError> {
    check_direct(inner, record).await?;
    if let Some(parent) = record.parent_id() {
        let id = record.state.lock().await.session.id.clone();
        agents::delivery::seal(inner, &id, record).await?;
        agents::delivery::deliver(inner, parent, record).await?;
    }
    Ok(())
}

async fn check_direct(inner: &CoreInner, record: &SessionRecord) -> Result<(), CoreError> {
    let session = record.state.lock().await.session_info();
    if !session.is_subagent() {
        return Ok(());
    }
    let runtime = inner.runtime(&session.id).await;
    runtime.wait_agent_finish().await;
    check_child(inner, record, &session).await?;
    if crate::swarm::is_member(&session)
        || roles::is_sidekick(session.agent_preset.as_deref())
        || session.agent_preset.as_deref() == Some(preset::PLAN_REVIEWER)
        || agents::managed::managed(session.agent_preset.as_deref())
    {
        return Err(invalid(
            "Managed subagents must be controlled by their owner",
        ));
    }
    Ok(())
}

/// RPC 已准入；保持请求、操作 ID、事件中心和取消令牌，等待托管任务收尾。
pub(crate) async fn run_direct(
    inner: Arc<CoreInner>,
    locked: LockedPrompt,
) -> Result<PromptResult, RpcError> {
    let id = &locked.params.session_id;
    inner
        .sessions
        .ensure_write_lease(id, &locked.record, &locked.op.capabilities.frontend)
        .await
        .map_err(to_rpc)?;
    check_direct(&inner, &locked.record).await.map_err(to_rpc)?;
    let session = locked.record.state.lock().await.session_info();
    if !matches!(locked.run, PromptRun::Normal | PromptRun::Retry)
        || locked.params.agent_message.is_some()
    {
        return Err(to_rpc(invalid("Invalid direct subagent prompt")));
    }
    let parent = session
        .parent_session_id
        .as_deref()
        .ok_or_else(|| to_rpc(invalid("Missing agent parent")))?;
    let cascade = child_cancel(&inner, parent).await;
    let (tx, rx) = oneshot::channel();
    commit(
        inner,
        locked,
        session,
        Route::Direct {
            cascade,
            finished: tx,
        },
    )
    .await
    .map_err(to_rpc)?;
    rx.await.map_err(|_| to_rpc(CoreError::Cancelled))?
}

/// 派发者只能决定输入和交付方式，不能覆盖真实的会话头或另行注册运行态。
/// 在此固定异步状态的大小，避免 Fusion 工具各分支把整套准入流程带进父提示的栈帧。
pub(in crate::agents) fn launch(
    inner: Arc<CoreInner>,
    caps: ClientCapabilitySnapshot,
    target: &SessionInfo,
    lock: Option<OwnedMutexGuard<()>>,
    turn: Turn,
) -> futures_util::future::BoxFuture<'_, Result<(), CoreError>> {
    Box::pin(async move {
        let id = &target.id;
        let record = inner.sessions.get(id).await?;
        let lock = match lock {
            Some(lock) => lock,
            None => record.try_prompt_lock()?,
        };
        let runtime = inner.runtime(id).await;
        let swarm = matches!(turn, Turn::Swarm(_));
        if swarm {
            // 看板锁内不能等还要调用 after_child 的旧任务。
            if runtime.agent_finishing.load(Ordering::Acquire) {
                return Err(CoreError::SessionBusy);
            }
        } else {
            runtime.wait_agent_finish().await;
        }
        let parent = target
            .parent_session_id
            .as_deref()
            .ok_or_else(|| invalid("Missing agent parent"))?;
        let cancel = match &turn {
            Turn::Review { cancel, .. } | Turn::Managed { cancel, .. } => cancel.clone(),
            Turn::Swarm(_) => inner.shutdown.child_token(),
            _ => child_cancel(&inner, parent).await,
        };
        let guard = inner
            .operations
            .try_admit_main_with_cancel(id.clone(), cancel.clone(), &inner.shutdown)
            .map_err(|_| CoreError::SessionBusy)?;
        inner
            .sessions
            .ensure_write_lease(id, &record, &caps.frontend)
            .await?;
        let session = record.state.lock().await.session_info();
        check_child(&inner, &record, &session).await?;
        if session.parent_session_id != target.parent_session_id
            || session.agent_preset != target.agent_preset
            || swarm != crate::swarm::is_member(&session)
            || matches!(turn, Turn::Managed { .. })
                != agents::managed::managed(session.agent_preset.as_deref())
            || matches!(turn, Turn::Review { .. })
                != (session.agent_preset.as_deref() == Some(preset::PLAN_REVIEWER))
        {
            return Err(invalid("Subagent owner mismatch"));
        }
        let mut op = OperationContext::new(
            guard.operation_id.clone(),
            id.clone(),
            cancel,
            caps,
            inner.session_hub(id),
        );
        let mut params = PromptParams {
            session_id: id.clone(),
            input: Vec::new(),
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        };
        let (input, run, route) = match turn {
            Turn::First {
                task,
                parent,
                awaited,
            } => {
                let task = spawn::prepare_first(&inner, &session, &parent, task).await?;
                (Some(task), PromptRun::Normal, Route::First { awaited })
            }
            Turn::Message {
                text,
                agent,
                awaited,
                anchored,
            } => {
                let run = if agent.is_some() {
                    PromptRun::Normal
                } else {
                    PromptRun::AgentUserWake
                };
                params.agent_message = agent;
                (Some(text), run, Route::Message { awaited, anchored })
            }
            Turn::Retry { awaited, recovery } => {
                op.recovery = recovery;
                (None, PromptRun::Retry, Route::Retry { awaited })
            }
            Turn::Swarm(SwarmTurn::Wake { text, meta }) => (
                (!text.is_empty()).then_some(text),
                PromptRun::SwarmWake(meta),
                Route::Swarm,
            ),
            Turn::Swarm(SwarmTurn::Retry(recovery)) => {
                op.recovery = recovery;
                (None, PromptRun::Retry, Route::Swarm)
            }
            Turn::Managed {
                input, finished, ..
            } => {
                let run = if input.is_some() {
                    PromptRun::Normal
                } else {
                    PromptRun::Retry
                };
                op.managed_input = input.map(Arc::new);
                (None, run, Route::Managed(finished))
            }
            Turn::Review {
                input,
                progress,
                finished,
                ..
            } => {
                op.review = Some(progress);
                let run = if input.is_none() {
                    PromptRun::Retry
                } else {
                    PromptRun::Normal
                };
                (input, run, Route::Managed(finished))
            }
        };
        if let Some(text) = input {
            params.input.push(InputPart::Text { text });
        }
        commit(
            inner,
            LockedPrompt {
                op,
                guard,
                params,
                record,
                lock,
                run,
            },
            session,
            route,
        )
        .await
    })
}

enum Route {
    First {
        awaited: bool,
    },
    Direct {
        cascade: CancellationToken,
        finished: Completion,
    },
    Message {
        awaited: bool,
        anchored: bool,
    },
    Retry {
        awaited: bool,
    },
    Swarm,
    Managed(Completion),
}

/// 重答已经截回被选调用，故从保留分支逆查，而不是读取上次运行的内存模式。
async fn apply_constraints(
    inner: &CoreInner,
    prompt: &mut LockedPrompt,
    session: &SessionInfo,
) -> Result<(), CoreError> {
    let state = prompt.record.state.lock().await;
    if prompt.run == PromptRun::Retry {
        if prompt::stored_turn_completed(&state.entries) {
            return Err(invalid(
                moc_i18n::t!("core.err.retry_turn_completed").into_owned(),
            ));
        }
        let managed = state.swarm_member().is_some()
            || roles::is_sidekick(session.agent_preset.as_deref())
            || agents::managed::managed(session.agent_preset.as_deref())
            || session.agent_preset.as_deref() == Some(preset::PLAN_REVIEWER);
        // 老日志只有专用调度者的角色可以证明没有直接 /ask 授权；普通会话降为只读。
        let (_, ask, limit) = state.child_turn().unwrap_or(("", !managed, None));
        if ask {
            prompt.params.mode = Some(moc_protocol::PromptMode::Ask);
        }
        prompt.params.max_turns = limit;
    }
    if state
        .agent
        .as_ref()
        .is_some_and(|role| role.output_schema.is_some())
    {
        let config = inner.project_config(std::path::Path::new(&session.cwd))?;
        let scope = crate::tools::ToolScope::for_session(&state, &config, Default::default());
        let mode = crate::service::mode::Mode::effective(state.plan_active, prompt.params.mode);
        let surface = crate::tools::catalog::Surface::new(
            inner.tools.all(),
            &scope,
            state.engine,
            false,
            &config,
        );
        if !surface.allows_in("yield", mode) {
            return Err(invalid(
                moc_i18n::t!("core.err.agent_output_conflict").into_owned(),
            ));
        }
    }
    Ok(())
}
async fn commit(
    inner: Arc<CoreInner>,
    mut locked: LockedPrompt,
    session: SessionInfo,
    route: Route,
) -> Result<(), CoreError> {
    let id = session.id.clone();
    let parent = session
        .parent_session_id
        .clone()
        .ok_or_else(|| invalid("Missing agent parent"))?;
    let runtime = inner.runtime(&id).await;
    let cancel = locked.op.cancel.clone();
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }
    agents::delivery::seal(&inner, &id, &locked.record).await?;
    apply_constraints(&inner, &mut locked, &session).await?;
    if locked.run == PromptRun::Retry {
        agents::delivery::restore_pending(&inner, &locked.record, &id).await?;
    }
    let swarm = matches!(route, Route::Swarm);
    let announce = matches!(
        route,
        Route::First { .. } | Route::Swarm | Route::Managed(_)
    );
    let partner = roles::is_sidekick(session.agent_preset.as_deref());
    let mut registered = false;
    if partner {
        if locked.run != PromptRun::Retry && !matches!(route, Route::Message { anchored: true, .. })
        {
            record_fusion_anchor(&inner, &parent, &id).await?;
        }
        registered = sidekick::collection::register(&inner, &parent, &id).await?;
    }
    let op_id = locked.op.operation_id.clone();
    let record = locked.record.clone();
    let recovery_key = if matches!(&locked.op.recovery, Recovery::Manual { .. }) {
        inner.recovery_key(&session.cwd, &session.model)
    } else {
        None
    };
    let mut inbox = runtime.agent_inbox.lock().await;
    let mut registry = inner.agents.lock().await;
    let old = registry.items.get(&id);
    let previous_notify = old.map(|r| r.notify.clone());
    let awaited = match &route {
        Route::First { awaited } | Route::Message { awaited, .. } => *awaited,
        Route::Retry { awaited } => {
            *awaited || old.is_some_and(|r| r.awaited && r.info.auto_recovering)
        }
        Route::Managed(_) => true,
        _ => false,
    };
    let mut tasks = inner.agent_tasks.lock().await;
    let stale_probe = matches!(&locked.op.recovery, Recovery::Probe { owner, .. }
        if !inner.supervisor.owns(&id, owner) || !old.is_some_and(|r| r.operation_id == *owner && r.info.auto_recovering && r.info.status == AgentStatus::Suspended));
    if stale_probe
        || cancel.is_cancelled()
        || inner.is_hibernating(&id)
        || inner.shutdown.is_cancelled()
    {
        drop(tasks);
        drop(registry);
        drop(inbox);
        if registered {
            if locked.run == PromptRun::Retry {
                sidekick::collection::suspend(&inner, &parent, &id).await?;
            } else {
                sidekick::collection::cancel(&inner, &parent, &id).await?;
            }
        }
        return Err(if stale_probe || cancel.is_cancelled() {
            CoreError::Cancelled
        } else {
            CoreError::SessionBusy
        });
    }
    if partner {
        let hub = inner.session_hub(&parent);
        hub.register_partner(&id);
        locked.op.tool_display = Some(hub);
    }
    if !matches!(&locked.op.recovery, Recovery::Probe { .. }) {
        // 直至提交前，旧队列项及其截止时间始终有效。
        inner.supervisor.remove(&id);
        if let Some(key) = recovery_key {
            locked.op.recovery.authorize(&inner, &key, false);
        }
    }
    while let Some(result) = tasks.try_join_next() {
        if let Err(error) = result {
            tracing::error!(%error, "子代理任务失败");
        }
    }
    // 提交区无 await：任务已托管但尚不能执行，先开收件箱，再发布本轮注册表和事件。
    let (start, ready) = oneshot::channel();
    let task_inner = inner.clone();
    let agent_id = id.clone();
    let parent_id = parent.clone();
    tasks.spawn(async move {
        let Ok(finishing) = ready.await else { return };
        let op = locked.op.clone();
        let mut running = prompt::run_child(task_inner.clone(), ChildPrompt(locked));
        let result = if let Route::Direct { cascade, .. } = &route {
            tokio::select! {
                biased;
                _ = cascade.cancelled() => { op.cancel.cancel(); running.await }
                result = &mut running => result,
            }
        } else {
            running.await
        };
        // 准备阶段也可能出错。不要让已确认的投递滞留在一个无人处理的收件箱里。
        let result = if result.is_err() {
            match agents::drain_inbox(&task_inner, &op, &agent_id, true).await {
                Ok(_) => result,
                Err(error) => Err(to_rpc(error)),
            }
        } else {
            result
        };
        let terminal = finish(
            task_inner.clone(),
            &op,
            parent_id.clone(),
            record.clone(),
            result.clone(),
        )
        .await;
        if swarm
            && let Err(error) =
                crate::swarm::after_child(&task_inner, &parent_id, &agent_id, &record).await
        {
            tracing::warn!(%agent_id, %error, "蜂群成员收尾失败");
        }
        drop(finishing);
        if let Route::Direct { finished, .. } | Route::Managed(finished) = route {
            let _ = finished.send(result);
        }
        if terminal {
            task_inner.evict_excess_terminal_subagents(&agent_id).await;
        }
    });
    runtime.agent_finishing.store(true, Ordering::Release);
    inbox.accepting = true;
    let mut info = info_from_session(&session, AgentStatus::Queued, None);
    let started = announce.then(|| SessionUpdate::AgentStarted {
        agent: info.clone(),
    });
    info.status = AgentStatus::Running;
    info.updated_at_ms = crate::session::store::now_ms();
    registry.items.insert(
        id.clone(),
        AgentRuntime {
            info,
            operation_id: op_id,
            cancel,
            user_cancelled: false,
            retired: false,
            notify: Arc::new(Notify::new()),
            message: None,
            finish_reason: None,
            yielded: None,
            structured: None,
            awaited,
            activity: None,
            active_tools: Default::default(),
            last_progress: None,
            last_swarm_activity: None,
        },
    );
    if let Some(event) = started {
        inner.publish_session_update(&parent, None, event);
    }
    inner.publish_session_update(
        &parent,
        None,
        SessionUpdate::AgentStatusChanged {
            agent_id: id,
            status: AgentStatus::Running,
            last_message: None,
            suspend_reason: None,
            auto_recovering: false,
            retry_at_ms: None,
        },
    );
    if let Some(notify) = previous_notify {
        notify.notify_waiters();
    }
    let _ = start.send(AgentFinishGuard(runtime.clone()));
    Ok(())
}
