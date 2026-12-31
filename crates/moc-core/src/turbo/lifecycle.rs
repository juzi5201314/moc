//! 根操作独占写租约；浏览面板只读，控制请求校验任务与快照版本。
use super::{
    Result,
    delivery::Journal,
    snapshot::Store,
    task::{Live, Task},
};
use crate::service::{
    CoreInner,
    control::{self, SessionAction, SessionControlSnapshot},
    invalid_params,
    operation::OperationContext,
    prompt::boost,
    queue, to_rpc,
};
use crate::session::{
    SessionRecord,
    entries::{EntryPayload, TurnCommit, UserInput},
    state::SessionState,
    store::now_ms,
};
use moc_llm::Message;
use moc_protocol::{
    InputPart, RequestContext, RpcError, SessionUpdate, TurboAction, TurboControlParams,
    TurboPhase, TurboSelection, TurboSummary, TurboViewParams, TurboViewResult,
};
use std::sync::Arc;

fn stale() -> RpcError {
    invalid_params(moc_i18n::t!("core.turbo.stale").into_owned())
}

pub(crate) fn validate_input(input: &[InputPart]) -> std::result::Result<(), RpcError> {
    boost::validate_input(input)
        .map_err(|_| invalid_params(moc_i18n::t!("core.turbo.usage").into_owned()))
}

pub(crate) fn tokens(state: &SessionState) -> u64 {
    state
        .model_usage
        .values()
        .map(|u| {
            u.usage
                .total_tokens
                .unwrap_or(u.usage.input_tokens + u.usage.output_tokens)
        })
        .sum()
}

pub(crate) async fn start(
    inner: &CoreInner,
    record: &SessionRecord,
    op: &OperationContext,
    config: &crate::ResolvedConfig,
    message: Message,
    source: UserInput,
) -> std::result::Result<String, RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    let _lock = runtime.goal_op.lock().await;
    let (parent, root_tokens) = {
        let state = record.state.lock().await;
        control::check_action(
            &SessionControlSnapshot::from_state(&state),
            SessionAction::TurboStart,
        )
        .map_err(control::ControlConflict::into_rpc)?;
        (state.model.clone(), tokens(&state))
    };
    if config.agents.max_depth == 0 {
        return Err(invalid_params("Turbo requires agents.max_depth >= 1"));
    }
    inner
        .check_session_policy(config, moc_protocol::SessionPermission::WorkspaceOnly)
        .map_err(to_rpc)?;
    let resolve = |selector: &str| {
        let name =
            crate::agents::plan_review::resolve_model(config, &parent, selector).map_err(to_rpc)?;
        boost::compatible(
            &message,
            config.resolve_model(&name).map_err(to_rpc)?.capabilities,
        )?;
        Ok::<_, RpcError>(name)
    };
    let mut pool = Vec::new();
    for selector in &config.turbo.models {
        let model = resolve(selector)?;
        if !pool.contains(&model) {
            pool.push(model);
        }
    }
    if config.turbo.strategy == crate::config::TurboStrategy::SameDirection && pool.len() < 2 {
        return Err(invalid_params(
            moc_i18n::t!("core.turbo.models").into_owned(),
        ));
    }
    let id = crate::ids::entry_id();
    let dir = Task::dir(record, &id).map_err(to_rpc)?;
    let store = Store::new(&dir).map_err(to_rpc)?;
    let summary = TurboSummary {
        task_id: id.clone(),
        selection: config.turbo.selection,
        started_ms: now_ms(),
        revision: 1,
        ..Default::default()
    };
    let task = Task {
        prepared: None,
        session: op.session_id.clone(),
        summary,
        config: config.turbo.clone(),
        parent: resolve("inherit")?,
        pool,
        repo: None,
        groups: Vec::new(),
        receipts: Vec::new(),
        writing: false,
        root_tokens,
        checks: Vec::new(),
    };
    let mut live = Live::new(task, store, op, config.cwd.clone());
    live.flush().map_err(to_rpc)?;
    let summary = live.task.summary.clone();
    queue::append_task(
        inner,
        record,
        op,
        message,
        source,
        None,
        Some((
            id.clone(),
            TurnCommit::Turbo {
                summary: Box::new(summary.clone()),
            },
        )),
    )
    .await?;
    op.emit(SessionUpdate::TurboChanged { turbo: summary });
    bind(&runtime, live).await.map_err(to_rpc)?;
    Ok(id)
}

async fn bind(runtime: &crate::service::SessionRuntime, live: Live) -> Result<()> {
    let mut steering = runtime.steering.lock().await;
    live.restore(&mut steering)?;
    steering.accepting = Some(live.op.operation_id.clone());
    *runtime.turbo_boundary.write() = Some(live.boundary.clone());
    *runtime.turbo.gate.lock().await = Some(live);
    Ok(())
}

pub(crate) async fn resume(
    inner: &CoreInner,
    op: &OperationContext,
    record: &SessionRecord,
) -> std::result::Result<(), RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    let _lock = runtime.goal_op.lock().await;
    let (task, store) = Task::read(record)
        .await
        .map_err(to_rpc)?
        .ok_or_else(stale)?;
    let cwd = {
        let state = record.state.lock().await;
        let mut check = SessionControlSnapshot::from_state(&state);
        check.turbo = false;
        control::check_action(&check, SessionAction::TurboStart)
            .map_err(control::ControlConflict::into_rpc)?;
        if !state
            .transcript
            .iter()
            .any(|m| m.id == task.summary.task_id)
        {
            return Err(stale());
        }
        std::path::PathBuf::from(&state.session.cwd)
    };
    let config = inner.project_config(&cwd).map_err(to_rpc)?;
    inner
        .check_session_policy(&config, moc_protocol::SessionPermission::WorkspaceOnly)
        .map_err(to_rpc)?;
    if !task.summary.phase.active() && task.summary.phase != TurboPhase::Delivered {
        return Err(stale());
    }
    let parent = record.state.lock().await.model.clone();
    let resolve = |selector: &str| {
        crate::agents::plan_review::resolve_model(&config, &parent, selector).map_err(to_rpc)
    };
    let mut pool = Vec::new();
    for selector in &config.turbo.models {
        let model = resolve(selector)?;
        if !pool.contains(&model) {
            pool.push(model);
        }
    }
    if task.pool != pool || task.parent != resolve("inherit")? {
        return Err(stale());
    }
    let mut live = Live::new(task, store, op, cwd);
    if live.task.summary.phase.active() {
        live.pause(&moc_i18n::t!("core.turbo.interrupted"));
        live.task.summary.phase = if live.task.groups.is_empty() {
            TurboPhase::Planning
        } else {
            TurboPhase::Running
        };
        if let Some(repo) = &live.task.repo {
            repo.recheck().await.map_err(to_rpc)?;
            live.store =
                super::workspace::restrict_config(&live.store, repo, &config).map_err(to_rpc)?;
            if live.task.writing
                && Journal::resume(&live.store, repo, &config)
                    .await
                    .map_err(to_rpc)?
            {
                live.task.summary.phase = TurboPhase::Delivered;
                live.task.summary.message =
                    "Recovered a completed delivery; no changes reapplied.".into();
            }
            super::checkouts::reclaim(&config, &live.task, &live.store)
                .await
                .map_err(to_rpc)?;
        }
        live.task.writing = false;
        if live.task.summary.phase.active() {
            live.validate_inputs(&config, record)
                .await
                .map_err(to_rpc)?;
        }
    }
    live.save(inner).await.map_err(to_rpc)?;
    bind(&runtime, live).await.map_err(to_rpc)
}

pub(crate) async fn settle(
    inner: &CoreInner,
    op: &OperationContext,
    record: &SessionRecord,
) -> std::result::Result<(), RpcError> {
    let runtime = inner.runtime(&op.session_id).await;
    *runtime.turbo_boundary.write() = None;
    let Some(mut live) = runtime.turbo.gate.lock().await.take() else {
        return Ok(());
    };
    live.stop();
    let mut work = runtime.turbo.work.lock().await;
    while work.join_next().await.is_some() {}
    runtime.turbo.cancel_final().await;
    if live.fault {
        return Err(stale());
    }
    if live.task.summary.phase.active() && live.task.summary.phase != TurboPhase::Paused {
        live.pause("任务中断，可继续或放弃");
    }
    let state = record.state.lock().await;
    let current = tokens(&state);
    drop(state);
    live.task.summary.tokens += current.saturating_sub(live.task.root_tokens);
    live.task.root_tokens = current;
    let compact = match live.task.summary.phase {
        TurboPhase::Abandoned => {
            queue::abandon_managed(inner, record, &op.session_id, &live.task.summary.task_id)
                .await?;
            let config = inner
                .project_config(&live.boundary.source)
                .map_err(to_rpc)?;
            super::checkouts::abandon(&config, &mut live.task, &live.store).await
        }
        TurboPhase::Delivered => {
            let config = inner
                .project_config(&live.boundary.source)
                .map_err(to_rpc)?;
            super::checkouts::reclaim(&config, &live.task, &live.store)
                .await
                .map_err(to_rpc)?;
            true
        }
        _ => false,
    };
    live.save(inner).await.map_err(to_rpc)?;
    if compact {
        live.store.compact(&live.task).map_err(to_rpc)?;
    }
    Ok(())
}

pub(crate) async fn view(
    inner: &Arc<CoreInner>,
    _ctx: &RequestContext,
    params: TurboViewParams,
) -> std::result::Result<TurboViewResult, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let Some((mut task, store)) = Task::read(&record).await.map_err(to_rpc)? else {
        return Ok(TurboViewResult {
            turbo: None,
            detail: None,
        });
    };
    if task.summary.phase.active()
        && inner
            .operations
            .active_main_operation_id(&params.session_id)
            .is_none()
    {
        task.summary.phase = TurboPhase::Paused;
    }
    let detail = params
        .candidate
        .map(|id| super::workspace::detail(&task, &store, &id))
        .transpose()
        .map_err(to_rpc)?;
    Ok(TurboViewResult {
        turbo: Some(task.summary),
        detail,
    })
}

pub(crate) async fn control(
    inner: &Arc<CoreInner>,
    params: TurboControlParams,
) -> std::result::Result<(), RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let runtime = inner.runtime(&params.session_id).await;
    let same = |t: &Task| {
        t.summary.task_id == params.task_id
            && t.summary.version == params.version
            && t.summary.phase.active()
    };
    let mut gate = runtime.turbo.gate.lock().await;
    if let Some(live) = gate.as_mut() {
        if !same(&live.task) || live.validate(&live.op.operation_id).is_err() {
            return Err(stale());
        }
        match params.action {
            TurboAction::Choose { candidate } => {
                if live.task.config.selection != TurboSelection::Manual
                    || live.task.summary.phase != TurboPhase::Choosing
                {
                    return Err(stale());
                }
                live.choose(&candidate, "用户选定", false).map_err(to_rpc)?;
            }
            TurboAction::Abandon => {
                live.pause("用户已终止");
                live.task.summary.phase = TurboPhase::Abandoned;
            }
        }
        live.save(inner).await.map_err(to_rpc)?;
        runtime.turbo.wake.notify_one();
        if live.task.summary.phase == TurboPhase::Abandoned {
            live.op.cancel.cancel();
        }
        return Ok(());
    }
    drop(gate);
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    if !matches!(params.action, TurboAction::Abandon) {
        return Err(stale());
    }
    inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, "moc-core")
        .await
        .map_err(to_rpc)?;
    let (mut task, store) = Task::read(&record)
        .await
        .map_err(to_rpc)?
        .ok_or_else(stale)?;
    if !same(&task) || task.writing {
        return Err(stale());
    }
    let cwd = std::path::PathBuf::from(&record.state.lock().await.session.cwd);
    let config = inner.project_config(&cwd).map_err(to_rpc)?;
    let compact = super::checkouts::abandon(&config, &mut task, &store).await;
    task.refresh();
    super::persist(&store.dir.join("task.json"), &task).map_err(to_rpc)?;
    queue::abandon_managed(inner, &record, &task.session, &params.task_id).await?;
    inner
        .sessions
        .append(
            &task.session,
            EntryPayload::Turbo {
                summary: Box::new(task.summary.clone()),
            },
        )
        .await
        .map_err(to_rpc)?;
    if compact {
        store.compact(&task).map_err(to_rpc)?;
    }
    inner.session_hub(&task.session).publish(
        None,
        SessionUpdate::TurboChanged {
            turbo: task.summary,
        },
    );
    Ok(())
}
