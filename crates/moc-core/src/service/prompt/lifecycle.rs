use super::PromptRun;
use super::guard::PromptGuard;
use super::tools::repair_pending_calls;
use crate::service::CoreInner;
use crate::service::operation::{ClientCapabilitySnapshot, OperationContext, OperationGuard};
use crate::service::to_rpc;
use crate::session::store::now_ms;
use moc_llm::FinishReason;
use moc_llm::Message;
use moc_llm::Usage;
use moc_protocol::RpcError;
use moc_protocol::methods::{
    GoalRoundMeta, InputPart, OperationKind, OperationOutcomeSummary, OperationPhase, PlanAction,
    PlanStatus, PromptParams, PromptResult, SessionAutonomy, SessionPlanApproveParams,
    SessionUpdate,
};
use std::sync::Arc;
use std::time::Instant;

/// 后台任务结果待送达时唤醒空闲主会话。
///
/// 子代理会话无空闲唤醒：notices 留在原地，下次提示自然送达。前台提示仍在运行时也不唤醒，
/// 一次提示结束后由收尾原子续跑路径直接接力。
pub(crate) async fn wake_for_jobs(
    inner: Arc<CoreInner>,
    capabilities: ClientCapabilitySnapshot,
    session_id: String,
) {
    let Ok(record) = inner.sessions.get(&session_id).await else {
        return;
    };
    if record
        .state
        .lock()
        .await
        .session
        .parent_session_id
        .is_some()
    {
        if let Err(error) = crate::swarm::job_done(&inner, &session_id).await {
            tracing::warn!(%session_id, %error, "蜂群后台任务唤醒失败");
        }
        return;
    }
    let runtime = inner.runtime(&session_id).await;
    if !runtime.jobs.wants_wake() {
        return;
    }
    let Ok(guard) = inner
        .operations
        .try_admit_main_internal(session_id.clone(), &inner.shutdown)
    else {
        return;
    };
    let Ok(prompt_lock) = record.try_prompt_lock() else {
        return;
    };
    if {
        let state = record.state.lock().await;
        state.boost.is_some() || state.turbo_active()
    } {
        return;
    }
    let hub = inner.session_hub(&session_id);
    let op_ctx = OperationContext::new(
        guard.operation_id.clone(),
        session_id.clone(),
        guard.cancel.clone(),
        capabilities,
        hub,
    );
    crate::service::CoreInner::spawn_detached_prompt(
        &inner,
        op_ctx,
        guard,
        PromptParams {
            session_id,
            input: Vec::new(),
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        },
        record,
        prompt_lock,
        PromptRun::Wake,
    )
    .await;
}

pub(crate) fn run_prompt_entry(
    inner: Arc<CoreInner>,
    op_ctx: OperationContext,
    guard: OperationGuard,
    params: PromptParams,
    run: PromptRun,
) -> futures_util::future::BoxFuture<'static, Result<PromptResult, RpcError>> {
    Box::pin(async move {
        let record = inner
            .sessions
            .get(&params.session_id)
            .await
            .map_err(to_rpc)?;
        let prompt = record.try_prompt_lock().map_err(to_rpc)?;
        run_prompt_with_lock(inner, op_ctx, guard, params, record, prompt, run).await
    })
}

pub(crate) struct LockedPrompt {
    pub op: OperationContext,
    pub guard: OperationGuard,
    pub params: PromptParams,
    pub record: Arc<crate::session::SessionRecord>,
    pub lock: tokio::sync::OwnedMutexGuard<()>,
    pub run: PromptRun,
}

/// RPC 和已经准入的后台续跑，都必须按真实会话身份分流。
pub(crate) fn run_prompt_with_lock(
    inner: Arc<CoreInner>,
    op: OperationContext,
    guard: OperationGuard,
    params: PromptParams,
    record: Arc<crate::session::SessionRecord>,
    lock: tokio::sync::OwnedMutexGuard<()>,
    run: PromptRun,
) -> futures_util::future::BoxFuture<'static, Result<PromptResult, RpcError>> {
    Box::pin(async move {
        let child = record.state.lock().await.session.is_subagent();
        let locked = LockedPrompt {
            op,
            guard,
            params,
            record,
            lock,
            run,
        };
        if child {
            crate::agents::run_direct(inner, locked).await
        } else {
            Box::pin(run_owned(inner, locked)).await
        }
    })
}

pub(crate) fn run_child(
    inner: Arc<CoreInner>,
    child: crate::agents::ChildPrompt,
) -> futures_util::future::BoxFuture<'static, Result<PromptResult, RpcError>> {
    Box::pin(run_owned(inner, child.into_locked()))
}

/// 只运行已核验根操作或生命周期签发的子回合。收尾前按优先级原子交接。
async fn run_owned(
    inner: Arc<CoreInner>,
    LockedPrompt {
        op: op_ctx,
        guard: mut op_guard,
        params,
        record,
        lock: prompt_lock,
        run,
    }: LockedPrompt,
) -> Result<PromptResult, RpcError> {
    if record.retired_actor() {
        return Err(to_rpc(crate::CoreError::ArchivedActor));
    }
    if let Some(wt) = record.state.lock().await.session.worktree.as_ref() {
        match wt.status {
            moc_protocol::SessionWorktreeStatus::PrepareFailed => {
                return Err(RpcError::new(
                    moc_protocol::RpcErrorCode::InvalidRequest.code(),
                    moc_i18n::t!("core.worktree.err_prepare_failed_block").into_owned(),
                ));
            }
            moc_protocol::SessionWorktreeStatus::Cleaned => {
                return Err(RpcError::new(
                    moc_protocol::RpcErrorCode::InvalidRequest.code(),
                    moc_i18n::t!("core.worktree.err_cleaned_block").into_owned(),
                ));
            }
            _ => {}
        }
    }
    let session_id = params.session_id.clone();
    let op_kind = if matches!(run, PromptRun::Retry | PromptRun::SwarmRetry) {
        OperationKind::Retry
    } else {
        OperationKind::Prompt
    };
    let _epoch = inner.config_epoch.read().await;
    let started = Instant::now();
    let started_at_ms = now_ms();
    op_ctx.emit(SessionUpdate::OperationStarted {
        operation_id: op_ctx.operation_id.clone(),
        kind: op_kind,
        prompt_id: None,
        started_at_ms,
    });
    let lease_result = inner
        .sessions
        .ensure_write_lease(&session_id, &record, &op_ctx.capabilities.frontend)
        .await
        .map_err(to_rpc);
    if let Err(error) = lease_result {
        emit_operation_finished(
            &op_ctx,
            op_kind,
            None,
            OperationPhase::Failed,
            None,
            Some(error.message.clone()),
        );
        return Err(mark_pre_start_error(error));
    }
    op_ctx.emit(SessionUpdate::LockChanged {
        lock: inner.sessions.lease_info(&session_id, &record),
    });

    if let Err(error) = repair_pending_calls(&inner, &session_id, &record)
        .await
        .map_err(to_rpc)
    {
        emit_operation_finished(
            &op_ctx,
            op_kind,
            None,
            OperationPhase::Failed,
            None,
            Some(error.message.clone()),
        );
        return Err(mark_pre_start_error(error));
    }
    let runtime = inner.runtime(&session_id).await;
    *runtime.pending_suspend.lock() = None;
    let is_turbo = run == PromptRun::Turbo
        || (run == PromptRun::Retry && record.state.lock().await.turbo_active());
    inner.user_cancelled_sessions.write().remove(&session_id);
    {
        let mut steering = runtime.steering.lock().await;
        steering.messages.clear();
        steering.accepting = (!is_turbo).then(|| op_ctx.operation_id.clone());
    }
    runtime.agent_inbox.lock().await.accepting = true;
    let (parent_id, partner) = {
        let state = record.state.lock().await;
        (
            state.session.parent_session_id.clone(),
            crate::agents::roles::is_sidekick(state.session.agent_preset.as_deref()),
        )
    };
    let parent_guard = match parent_id {
        Some(parent_id) => inner.runtime(&parent_id).await.guard.lock().clone(),
        None => None,
    };
    let guard = PromptGuard::new(op_ctx.cancel.child_token(), parent_guard.clone());
    *runtime.guard.lock() = Some(Arc::clone(&guard));
    // `/goal pause` 按这个标记识别该不该中止当前提示；续跑轮立即置位，
    // `/goal <objective>` 首轮则在 `input::prepare` 创建目标时写入。
    *runtime.goal_active_id.lock() = params.goal_round.as_ref().map(|meta| meta.goal_id.clone());
    let goal_round = params.goal_round.clone();
    // 本轮期间的 armed 代际：收尾摘 armed 只在没别的目标动作插过手时生效，
    // 否则 pause 取消后轮还没收完就 resume，会被晚到的摘位盖掉续跑状态。
    guard.set_goal_armed_snapshot(runtime.goal_armed.snapshot());
    let scoped_op = op_ctx.with_cancel(guard.cancel.clone());
    let is_swarm_start = run == PromptRun::Swarm;
    let is_boost = run == PromptRun::Boost
        || (run == PromptRun::Retry && record.state.lock().await.boost.is_some());
    let sequence_before = record.state.lock().await.prompt_sequence;
    let mut result = Box::pin(super::review::run(&inner, &scoped_op, &record, params, run)).await;
    if !op_ctx.cancel.is_cancelled() {
        if partner
            && let Err(error) = &result
            && error.model_failure
        {
            // API 故障属于主回合。执行侧仅保存可重试的现场，绝不生成失败报告。
            let (model_selector, parent_id, prompt_sequence) = {
                let state = record.state.lock().await;
                (
                    state.model.clone(),
                    state.session.parent_session_id.clone(),
                    state.prompt_sequence,
                )
            };
            let live_parent = match parent_id.as_deref() {
                Some(parent_id) => inner.runtime(parent_id).await.guard.lock().clone(),
                None => None,
            };
            // 必须先持久化挂起状态再唤醒/取消父回合，避免父回合读不到挂起交接而跳过等待收尾。
            if let Some(parent_id) = &parent_id
                && let Err(suspend_err) =
                    crate::agents::sidekick::collection::suspend(&inner, parent_id, &session_id)
                        .await
            {
                tracing::warn!(%suspend_err, "持久化 Fusion 搭档挂起状态失败");
            }
            if let Some(parent) = live_parent {
                parent.fail_fusion(error.clone(), &model_selector);
            } else {
                let _ = inner
                    .sessions
                    .append(
                        &session_id,
                        crate::session::entries::EntryPayload::SessionSuspend {
                            reason: moc_protocol::methods::SuspendReasonKind::Escalated,
                            detail: Some(error.rpc.message.clone()),
                            terminated_jobs: Vec::new(),
                        },
                    )
                    .await;
            }
            result = Ok(PromptResult {
                session_id: session_id.clone(),
                prompt_id: crate::ids::prompt_id(prompt_sequence),
                message: Message::default(),
                finish_reason: FinishReason::Other(super::FINISH_SUSPENDED.into()),
                usage: Usage::default(),
            });
        } else if let Some(error) = guard.take_partner_failure() {
            result = Err(error);
            let pending = record.state.lock().await.pending_sidekick.clone();
            if let Some(id) = pending {
                inner.runtime(&id).await.wait_agent_finish().await;
            }
        } else if let Err(error) = &mut result {
            let pending = {
                let state = record.state.lock().await;
                if error.model_failure && crate::config::model::is_fusion_selector(&state.model) {
                    error.identify_model(crate::config::model::request_selector(&state.model));
                }
                state.pending_sidekick.clone()
            };
            if let Some(id) = pending {
                crate::agents::sidekick::settle_failure(&inner, &session_id, &id).await;
            }
        }
    }
    // 用户取消 lead 的提示时，后台（block=false）仍在跑的 sidekick 一并停掉；
    // 休眠期间不主动停杀，让 sidekick 按 `Suspended` 保留进度。
    if op_ctx.cancel.is_cancelled() && !inner.is_hibernating(&session_id) {
        let pending = record.state.lock().await.pending_sidekick.clone();
        if let Some(id) = pending
            && let Err(error) =
                crate::agents::sidekick::stop_running(&inner, &session_id, &id).await
        {
            tracing::warn!(%error, "停止 Fusion 搭档失败");
        }
    }
    let mut result = if let Some(violation) = guard.violation() {
        async {
            let prompt_id = match &result {
                Ok(result) => result.prompt_id.clone(),
                Err(_) => crate::ids::prompt_id(record.state.lock().await.prompt_sequence),
            };
            let reason = FinishReason::LoopDetected;
            let message = Message::assistant_text(format!(
                "已停止本次提示：{violation}。已完成的工具操作会保留，不会自动重试。"
            ));
            inner
                .sessions
                .append_message(&session_id, message.clone(), None, Some(reason.clone()))
                .await
                .map_err(super::failure::PromptError::from)?;
            op_ctx.emit(SessionUpdate::GuardNotice {
                prompt_id: prompt_id.clone(),
                message: message.text(),
                terminal: true,
                transient: false,
            });
            let usage = result
                .as_ref()
                .map_or(Usage::default(), |result| result.usage);
            Ok(PromptResult {
                session_id: session_id.clone(),
                prompt_id,
                message,
                finish_reason: reason,
                usage,
            })
        }
        .await
    } else {
        result
    };
    // Lead 在非收回出口（compacted / LoopDetected / MaxTurns / Length / 自身挂起）结束时，
    // 冻结仍在运行的后台搭档，避免其脱离主回合后丢失失败通知或悬挂。
    if !partner
        && !op_ctx.cancel.is_cancelled()
        && matches!(
            result.as_ref().map(|outcome| &outcome.finish_reason),
            Ok(FinishReason::LoopDetected
                | FinishReason::MaxTurns
                | FinishReason::Length
                | FinishReason::Other(_))
        )
        && let Some(id) = record.state.lock().await.pending_sidekick.clone()
    {
        crate::agents::sidekick::settle_failure(&inner, &session_id, &id).await;
    }
    *runtime.guard.lock() = None;
    *runtime.goal_active_id.lock() = None;
    if record.state.lock().await.session.is_subagent()
        && let Err(error) = crate::agents::delivery::seal(&inner, &session_id, &record).await
    {
        result = Err(error.into());
    }
    let finish_reason = match &result {
        Ok(outcome) => outcome.finish_reason.clone(),
        Err(_) if op_ctx.cancel.is_cancelled() => FinishReason::Cancelled,
        Err(_) => FinishReason::Other("error".into()),
    };
    let sequence_after = record.state.lock().await.prompt_sequence;
    let prompt_started = result.is_ok() || sequence_after != sequence_before;
    let final_prompt_id = match &result {
        Ok(result) => result.prompt_id.clone(),
        Err(_) => crate::ids::prompt_id(sequence_after),
    };
    if prompt_started {
        if let Err(error) = &result
            && finish_reason != FinishReason::Cancelled
        {
            let message = error.rpc.message.trim();
            if !message.is_empty() {
                super::warnings::emit_fatal(&op_ctx, &final_prompt_id, message);
            }
        }
        match &result {
            Ok(result) => {
                op_ctx.emit(SessionUpdate::PromptFinished {
                    prompt_id: result.prompt_id.clone(),
                    message: result.message.clone(),
                    finish_reason: result.finish_reason.clone(),
                    usage: result.usage,
                });
            }
            Err(_) => {
                op_ctx.emit(SessionUpdate::PromptFinished {
                    prompt_id: final_prompt_id.clone(),
                    message: Message::default(),
                    finish_reason: finish_reason.clone(),
                    usage: Usage::default(),
                });
            }
        }
    }
    runtime.steering.lock().await.accepting = None;
    repair_pending_calls(&inner, &session_id, &record)
        .await
        .map_err(to_rpc)?;
    // 模型响应的结束原因不一定等于提示终态：等待请求、工具执行及守卫阶段都可能停止。
    // 仅为真正启动过的提示补齐缺失终态，避免输入校验失败或拒绝重试改写先前回合的状态。
    let needs_finish = {
        let state = record.state.lock().await;
        prompt_started
            && (result.is_err()
                || state
                    .transcript
                    .last()
                    .and_then(|entry| entry.finish_reason.as_ref())
                    != Some(&finish_reason))
    };
    if needs_finish {
        inner
            .sessions
            .append(
                &session_id,
                crate::session::entries::EntryPayload::PromptEnd {
                    finish_reason: finish_reason.clone(),
                    failure: result
                        .as_ref()
                        .err()
                        .filter(|_| finish_reason != FinishReason::Cancelled)
                        .map(|error| error.failure),
                    error: result
                        .as_ref()
                        .err()
                        .filter(|_| finish_reason != FinishReason::Cancelled)
                        .map(|error| error.rpc.message.clone())
                        .filter(|msg| !msg.trim().is_empty()),
                },
            )
            .await
            .map_err(to_rpc)?;
    }
    let boost_allows_completion = if is_boost && prompt_started {
        super::boost::settle(&inner, &op_ctx, &record, &finish_reason).await?
    } else {
        record.state.lock().await.boost.is_none()
    };
    let result = result.map_err(|error| {
        if prompt_started {
            error.rpc
        } else {
            mark_pre_start_error(error.rpc)
        }
    });
    let drained =
        super::super::management::drain_steering(&inner, &session_id, &op_ctx.operation_id, true)
            .await;
    if is_turbo {
        crate::turbo::settle(&inner, &op_ctx, &record).await?;
    }
    for entry in drained.map_err(to_rpc)? {
        guard.goal_evidence.lock().interrupt();
        op_ctx.emit(SessionUpdate::SteeringApplied {
            id: entry.id,
            text: entry.text,
            entry_id: Some(entry.entry_id),
        });
    }
    // 结束阶段收到的代理消息照样写入会话：模型这轮看不到，但界面和下次唤醒要能看到。
    if crate::agents::drain_inbox(&inner, &op_ctx, &session_id, true)
        .await
        .map_err(to_rpc)?
        > 0
    {
        guard.goal_evidence.lock().interrupt();
    }
    // `afterPrompt` 在清理之后触发：失败、取消与循环终止的路径同样能被插件观察到。
    let plugin_state = record.state.lock().await.metadata();
    if !session_id.starts_with(crate::ids::REVIEW_PREFIX)
        && let Some(host) = crate::service::plugin_events::host_for(
            &inner,
            std::path::Path::new(&plugin_state.session.cwd),
        )
        .await
    {
        let mut context = crate::service::plugin_events::context(
            &session_id,
            &plugin_state.session.cwd,
            plugin_state.engine,
            crate::service::mode::Mode::effective(plugin_state.plan_active, None),
            plugin_state.permission,
            &plugin_state.model,
            plugin_state.session.is_subagent(),
        );
        context.writable &= !plugin_state.read_only_agent;
        let (prompt_id, finish_reason_opt, usage, error) = match &result {
            Ok(outcome) => (
                outcome.prompt_id.clone(),
                Some(outcome.finish_reason.clone()),
                outcome.usage,
                None,
            ),
            Err(error) => (
                final_prompt_id.clone(),
                None,
                Usage::default(),
                Some(format!("{error}")),
            ),
        };
        let loop_detected = matches!(finish_reason_opt, Some(FinishReason::LoopDetected));
        crate::service::plugin_events::after_prompt(
            &host,
            &context,
            &prompt_id,
            finish_reason_opt.as_ref(),
            usage,
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            loop_detected,
            error.as_deref(),
        )
        .await;
    }
    let (phase, error_text) = match &result {
        Ok(outcome) if outcome.finish_reason == FinishReason::Cancelled => {
            (OperationPhase::Cancelled, None)
        }
        Ok(_) => (OperationPhase::Completed, None),
        Err(error) if op_ctx.cancel.is_cancelled() => {
            (OperationPhase::Cancelled, Some(error.message.clone()))
        }
        Err(error) => (OperationPhase::Failed, Some(error.message.clone())),
    };
    emit_operation_finished(
        &op_ctx,
        op_kind,
        prompt_started.then_some(final_prompt_id),
        phase,
        prompt_started.then_some(finish_reason.clone()),
        error_text,
    );

    if !plugin_state.session.is_subagent() {
        crate::worktree::gc::schedule(&inner, plugin_state.session.cwd.clone());
    }
    inner.user_cancelled_sessions.write().remove(&session_id);
    // 后台命令完成不能替用户重试失败的 Fusion，也不能在只读查询后唤醒待恢复的搭档。
    let hold_fusion = crate::config::model::is_fusion_selector(&plugin_state.model)
        && (result.is_err() || record.state.lock().await.pending_sidekick.is_some());
    if hold_fusion || (result.is_ok() && op_ctx.cancel.is_cancelled()) {
        runtime.jobs.suppress_wake(true);
    } else if result.is_ok() {
        runtime.jobs.suppress_wake(false);
    }
    let finished_normally = result.as_ref().is_ok_and(|outcome| {
        !op_ctx.cancel.is_cancelled()
            && !super::is_suspended_reason(Some(&outcome.finish_reason))
            && !matches!(
                outcome.finish_reason,
                FinishReason::Cancelled | FinishReason::LoopDetected | FinishReason::Length
            )
    });
    // 在所有重试、压缩与子调用结束后只结算一次；观察结果不参与下面的续跑判定。
    if let Some(meta) = &goal_round {
        let state = record.state.lock().await;
        if let Some(goal) = state.goal.as_ref()
            && goal.phase == moc_protocol::methods::GoalPhase::Active
            && runtime.goal_armed.snapshot() == guard.goal_armed_snapshot()
        {
            let live = GoalRoundMeta {
                goal_id: goal.id.clone(),
                revision: goal.revision,
                round: state.goal_rounds_started,
            };
            let mut evidence = std::mem::take(&mut *guard.goal_evidence.lock());
            if !finished_normally
                || guard.progress() != 0
                || state.notices.iter().any(crate::goal::progress::is_delivery)
            {
                evidence.interrupt();
            }
            let diagnostic = runtime.goal_progress.settle(meta, &live, evidence);
            drop(state);
            if let Some(diagnostic) = diagnostic {
                diagnostic.emit(meta);
            }
        }
    } else if prompt_started {
        runtime.goal_progress.reset();
    }
    if !finished_normally {
        // pause 后立即 resume 会推进代际并保留 armed；旧轮仍须把主操作交给恢复后的目标。
        runtime
            .goal_armed
            .disarm_if_unchanged(guard.goal_armed_snapshot());
    }

    // 固定优先级原子续跑（不释放 prompt_lock 与主操作槽，避免空闲窗口被外部插队）：
    // 1. Unattended 待审计划自动批准与执行
    // 2. 已有完成证明的队首
    // 3. 后台任务完成唤醒
    // 4. 目标自动续跑
    let is_subagent = plugin_state.session.is_subagent();
    let effective_caps = inner
        .effective_session_capabilities(&session_id, &op_ctx.capabilities)
        .await;

    if !is_subagent
        && (plugin_state.swarm.is_some() || is_swarm_start)
        && crate::swarm::supported(&op_ctx.capabilities.frontend)
        && record.state.lock().await.swarm.is_some()
    {
        let failure = result.as_ref().err().map(|error| error.message.clone());
        let interrupted = !op_ctx.cancel.is_cancelled()
            && (failure.is_some() || super::is_suspended_reason(Some(&finish_reason)));
        crate::swarm::after_root(&inner, &op_ctx, finished_normally, interrupted, failure)
            .await
            .map_err(to_rpc)?;
        let bound = crate::tools::acceptance::active(&*record.state.lock().await)
            .is_some_and(|r| r.strategy == moc_protocol::PlanStrategy::Swarm);
        if bound
            && crate::swarm::summary(&inner, &session_id)
                .await
                .is_some_and(|s| s.phase == moc_protocol::SwarmPhase::Complete)
        {
            let ok = crate::tools::acceptance::settle(
                &inner,
                &record,
                finished_normally && !op_ctx.cancel.is_cancelled(),
            )
            .await?;
            let _ = crate::service::queue::finish(
                &inner,
                &record,
                &op_ctx,
                &mut op_guard,
                prompt_lock,
                ok,
                effective_caps,
            )
            .await?;
            return result;
        }
        // 释放旧操作后复查邮箱；交叉发帖可能恰好落在旧锁的最后一个窗口中。
        drop(prompt_lock);
        drop(op_guard);
        if let Some(summary) = crate::swarm::summary(&inner, &session_id).await {
            crate::swarm::kick(&inner, &session_id, &summary.swarm_id);
        }
        return result;
    }

    // 优先级 1：Unattended 自动批准最新待审计划并原子衔接执行。
    // 恢复审查会合成 Stop；只有真实启动的生成轮才有普通提示完成证明。
    let normal_stop = result.is_ok()
        && !op_ctx.cancel.is_cancelled()
        && !inner.shutdown.is_cancelled()
        && !hold_fusion
        && matches!(
            finish_reason,
            FinishReason::Stop | FinishReason::StopSequence
        );
    let queue_success = normal_stop
        && sequence_after != sequence_before
        && boost_allows_completion
        && !record.state.lock().await.turbo_active();
    let queue_success = crate::tools::acceptance::settle(&inner, &record, queue_success).await?;
    if finished_normally
        && !is_subagent
        && plugin_state.session.autonomy == SessionAutonomy::Unattended
    {
        let config = inner
            .project_config(std::path::Path::new(&plugin_state.session.cwd))
            .map_err(to_rpc)?;
        let require_review = config.auto_plan_review;
        let submitted_plan_id = {
            let state = record.state.lock().await;
            state
                .plans
                .last()
                .filter(|plan| state.plan_active && plan.status == PlanStatus::Submitted)
                .filter(|plan| {
                    state
                        .reviews
                        .iter()
                        .rev()
                        .find(|review| {
                            review.plan_id.as_ref() == Some(&plan.plan_id)
                                || review.base_plan_id.as_ref() == Some(&plan.plan_id)
                        })
                        .map_or(!require_review, |review| {
                            review.phase == moc_protocol::PlanReviewPhase::Passed
                        })
                })
                .and_then(|plan| {
                    let a = crate::service::contract::approval(&state, plan);
                    let strategy = config.unattended_strategy.resolve(
                        a.as_ref()
                            .map(|x| x.contract.recommended_execution_strategy),
                    )?;
                    Some((plan.plan_id.clone(), strategy, a.map(|x| x.snapshot)))
                })
        };
        if let Some((plan_id, strategy, approval_snapshot)) = submitted_plan_id
            && let Some(next_guard) = crate::service::queue::approval(
                &inner,
                &record,
                &op_ctx,
                &mut op_guard,
                &plan_id,
                normal_stop,
            )
            .await?
        {
            let next_op = OperationContext::new(
                next_guard.operation_id.clone(),
                session_id.clone(),
                next_guard.cancel.clone(),
                effective_caps.clone(),
                Arc::clone(&op_ctx.events),
            );
            let task_inner = Arc::clone(&inner);
            let cancel = next_guard.cancel.clone();
            let task = async move {
                let outcome = crate::service::mode::run_plan_approve_with_lock(
                    task_inner,
                    next_op,
                    next_guard,
                    SessionPlanApproveParams {
                        execution_strategy: Some(strategy),
                        approval_snapshot,
                        session_id: session_id.clone(),
                        plan_id,
                        action: PlanAction::ExecuteCompacted,
                        execution_engine: None,
                        execution_model: None,
                        auto_execute: true,
                        accept_risk: None,
                    },
                    record,
                    prompt_lock,
                )
                .await;
                if let Err(error) = outcome {
                    tracing::warn!(%session_id, %error, "Unattended 自动批准并执行计划失败");
                }
            };
            inner.spawn_operation(cancel, Box::pin(task)).await;
            return result;
        }
    }

    // 先领取已验证前置任务的队首，不能让后台唤醒或 Goal 抢占这次交接。
    let Some(prompt_lock) = crate::service::queue::finish(
        &inner,
        &record,
        &op_ctx,
        &mut op_guard,
        prompt_lock,
        queue_success,
        effective_caps.clone(),
    )
    .await?
    else {
        return result;
    };

    // 后台任务完成唤醒。
    if finished_normally
        && !is_subagent
        && runtime.jobs.wants_wake()
        && {
            let state = record.state.lock().await;
            state.boost.is_none() && !state.turbo_active()
        }
        && let Ok(next_guard) =
            inner
                .operations
                .handoff_main_op(session_id.clone(), &mut op_guard, &inner.shutdown)
    {
        let next_op = OperationContext::new(
            next_guard.operation_id.clone(),
            session_id.clone(),
            next_guard.cancel.clone(),
            effective_caps.clone(),
            Arc::clone(&op_ctx.events),
        );
        CoreInner::spawn_detached_prompt(
            &inner,
            next_op,
            next_guard,
            PromptParams {
                session_id,
                input: Vec::new(),
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            },
            record,
            prompt_lock,
            PromptRun::Wake,
        )
        .await;
        return result;
    }

    // 优先级 3：目标自动续跑（受统一控制面门控与控制端排队让位约束）。
    if runtime.goal_armed.is_armed() && !inner.operations.has_continuation_hold(&session_id) {
        let next_goal = {
            let state = record.state.lock().await;
            let snapshot = crate::service::control::SessionControlSnapshot::from_state(&state);
            snapshot
                .can_continue_goal()
                .then(|| {
                    state.goal.as_ref().map(|goal| {
                        (
                            GoalRoundMeta {
                                goal_id: goal.id.clone(),
                                revision: goal.revision,
                                round: state.goal_rounds_started.saturating_add(1),
                            },
                            goal.objective.clone(),
                        )
                    })
                })
                .flatten()
        };
        if let Some((meta, objective)) = next_goal
            && let Ok(next_guard) =
                inner
                    .operations
                    .handoff_main_op(session_id.clone(), &mut op_guard, &inner.shutdown)
        {
            let next_op = OperationContext::new(
                next_guard.operation_id.clone(),
                session_id.clone(),
                next_guard.cancel.clone(),
                effective_caps.clone(),
                Arc::clone(&op_ctx.events),
            );
            CoreInner::spawn_detached_prompt(
                &inner,
                next_op,
                next_guard,
                PromptParams {
                    session_id,
                    input: vec![InputPart::Text {
                        text: crate::goal::round_prompt(&objective, meta.round),
                    }],
                    mode: None,
                    enter_plan: false,
                    enter_goal: false,
                    grill: None,
                    agent_message: None,
                    goal_round: Some(meta),
                    max_turns: None,
                },
                record,
                prompt_lock,
                PromptRun::Normal,
            )
            .await;
            return result;
        }
    }

    result
}

fn mark_pre_start_error(mut error: RpcError) -> RpcError {
    if error.data.is_none() {
        error.data = Some(serde_json::json!({ "prompt_started": false }));
    }
    error
}

fn emit_operation_finished(
    op_ctx: &OperationContext,
    kind: OperationKind,
    prompt_id: Option<String>,
    phase: OperationPhase,
    finish_reason: Option<FinishReason>,
    error: Option<String>,
) {
    op_ctx.emit(SessionUpdate::OperationFinished {
        outcome: OperationOutcomeSummary {
            operation_id: op_ctx.operation_id.clone(),
            kind,
            phase,
            prompt_id,
            finish_reason,
            error,
            finished_at_ms: now_ms(),
        },
    });
}
