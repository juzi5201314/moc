//! 会话协议通知到界面状态的投影。

use moc_i18n::t;

use super::agents::load_subagents;
use super::context::refresh_context;
use super::plan::open_plan_review;
use super::plan::request_plan_diff;
use super::plugins::plugin_notice_note;
use super::usage::refresh_usage;
use crate::app::App;
use crate::event::cancel_prompt;
use crate::modal::Modal;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use crate::transcript::Block;
use crate::transcript::NoteTone;
use crate::transcript::ToolCallFinish;
use crate::transcript::ToolCallStart;
use moc_protocol::FinishReason;
use moc_protocol::InputPart;
use moc_protocol::InteractionAnswer;
use moc_protocol::InteractionPayload;
use moc_protocol::InteractionResolution;
use moc_protocol::Message;
use moc_protocol::PendingInteraction;
use moc_protocol::SessionEngine;
use moc_protocol::SessionInteractionReply;
use moc_protocol::SessionInteractionReplyParams;
use moc_protocol::SessionUpdate;
use moc_protocol::UpstreamField;
use tokio_util::sync::CancellationToken;

/// 把一条会话更新折进界面；只接受当前会话与已知子代理的更新。
///
/// - 当前会话：正常折叠进转写与状态；
/// - 已知子代理（其会话 ID 就是代理 ID）：折进侧栏的子代理视图；
/// - 其余来源（运行中切走后的旧会话、别的会话）：内容一律丢弃，只按
///   `PromptFinished` 回收本前端的在飞记账——旧会话的 delta/工具块写进新会话就是串台。
pub(super) fn apply_ui_update(
    app: &mut App,
    connection: &EmbeddedConnection,
    update: crate::protocol::UiUpdate,
) {
    match update {
        crate::protocol::UiUpdate::Session(params) => {
            // 若已登记该会话的有效订阅 ID，过滤切会话重叠期内迟到的旧订阅事件。
            if !params.subscription_id.is_empty()
                && let Some(expected) = app.attached_sessions.get(&params.session_id)
                && expected != &params.subscription_id
            {
                return;
            }
            apply_update_and_refresh(app, connection, params.session_id, params.update);
        }
    }
}

/// 登记一条 Core 待处理交互并弹出对应模态，同时在后台桥接 `session/interaction_reply`。
pub(super) fn enqueue_interaction(
    app: &mut App,
    connection: &EmbeddedConnection,
    interaction: PendingInteraction,
) {
    if app
        .active_interactions
        .contains_key(&interaction.interaction_id)
    {
        return;
    }
    let interaction_id = interaction.interaction_id.clone();
    let session_id = interaction.session_id.clone();
    let operation_id = interaction.operation_id.clone();
    match interaction.payload {
        InteractionPayload::Permission { params } => {
            let request_id = params.request_id.clone();
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let resolved_cancel = CancellationToken::new();
            app.active_interactions.insert(
                interaction_id.clone(),
                (request_id, resolved_cancel.clone()),
            );
            super::apply_request_modal(
                app,
                AppEvent::Permission {
                    params,
                    reply: reply_tx,
                },
            );
            let client = connection.client.clone();
            moc_shared::task::spawn(async move {
                let resolution = tokio::select! {
                    biased;
                    _ = resolved_cancel.cancelled() => return,
                    answer = reply_rx => match answer {
                        Ok(Ok(result)) => InteractionResolution::Answered {
                            answer: InteractionAnswer::Permission { result },
                        },
                        Ok(Err(_)) => InteractionResolution::Cancelled,
                        // 切会话或本地关闭模态时不取消 Core 待决交互，留待重连/重切后继续作答。
                        Err(_) => return,
                    }
                };
                let _ = client
                    .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                        session_id,
                        operation_id: Some(operation_id),
                        interaction_id,
                        resolution,
                    })
                    .await;
            });
        }
        InteractionPayload::Ask { params } => {
            let request_id = params.request_id.clone();
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let resolved_cancel = CancellationToken::new();
            app.active_interactions.insert(
                interaction_id.clone(),
                (request_id, resolved_cancel.clone()),
            );
            super::apply_request_modal(
                app,
                AppEvent::Ask {
                    params,
                    reply: reply_tx,
                },
            );
            let client = connection.client.clone();
            moc_shared::task::spawn(async move {
                let resolution = tokio::select! {
                    biased;
                    _ = resolved_cancel.cancelled() => return,
                    answer = reply_rx => match answer {
                        Ok(Ok(result)) if result.answers.is_empty() => {
                            InteractionResolution::Dismissed
                        }
                        Ok(Ok(result)) => InteractionResolution::Answered {
                            answer: InteractionAnswer::Ask { result },
                        },
                        Ok(Err(_)) => InteractionResolution::Cancelled,
                        Err(_) => return,
                    }
                };
                let _ = client
                    .call::<SessionInteractionReply>(SessionInteractionReplyParams {
                        session_id,
                        operation_id: Some(operation_id),
                        interaction_id,
                        resolution,
                    })
                    .await;
            });
        } // 通过按 request_id 去重的入口接管：实时事件已弹时自动忽略，attach 恢复时补弹防死锁。
    }
}

/// Core 通知交互已原子结算：撤销桥接任务并关闭对应模态（避免回发冗余取消）。
fn resolve_interaction(app: &mut App, interaction_id: &str) {
    let Some((request_id, cancel)) = app.active_interactions.remove(interaction_id) else {
        return;
    };
    cancel.cancel();
    app.pending_modals
        .retain(|modal| modal.request_id() != Some(request_id.as_str()));
    if app.modal.as_ref().and_then(Modal::request_id) == Some(request_id.as_str()) {
        app.set_modal(None);
        app.show_next_pending_modal();
    }
}

pub(super) fn apply_update_and_refresh(
    app: &mut App,
    connection: &EmbeddedConnection,
    session_id: String,
    update: SessionUpdate,
) {
    if let Some(Modal::ContextContent { state }) = app.modal.as_mut()
        && state.session_id == session_id
    {
        state.stale = true;
    }
    let is_current = app
        .session
        .as_ref()
        .is_some_and(|session| session.id == session_id);
    match &update {
        SessionUpdate::MainSlotChanged { operation_id } => {
            // Core 接手排队的 Bash 后不会再有本地 PromptReturned，主槽释放即为收尾。
            if is_current
                && operation_id.is_none()
                && app.prompt_running
                && !app.inflight_prompts.contains(&session_id)
            {
                app.finish_prompt();
            }
            app.queue_views.entry(session_id).or_default().operation = operation_id.clone();
            return;
        }
        SessionUpdate::QueueChanged { queue } => {
            crate::queue::changed(app, connection, &session_id, queue.clone());
            return;
        }
        SessionUpdate::OperationStarted { operation_id, .. } => {
            app.queue_views
                .entry(session_id.clone())
                .or_default()
                .operation = Some(operation_id.clone());
        }
        _ => {}
    }
    if let SessionUpdate::SwarmChanged { summary } = &update {
        if is_current {
            super::swarm::changed(app, connection, summary.clone());
        }
        return;
    }
    if let SessionUpdate::SwarmActivityChanged {
        swarm_id,
        member,
        activity,
    } = update
    {
        if is_current {
            super::swarm::activity_changed(app, &swarm_id, &member, activity);
        }
        return;
    }
    // 旁路问答事件不区分是否当前会话：切走后仍需更新在飞 flight 与取消握手。
    if let SessionUpdate::BtwEvent {
        operation_id,
        request_id,
        update,
        ..
    } = update
    {
        app.btw
            .apply_update(&session_id, &operation_id, request_id, update);
        crate::btw::flush_cancel(app, connection);
        return;
    }
    // 统一交互事件：主会话与当前聚焦子代理的根会话交互均需展示与同步撤销。
    if let SessionUpdate::InteractionRequested { interaction } = update {
        if is_current || app.agents_root_id().as_deref() == Some(interaction.session_id.as_str()) {
            enqueue_interaction(app, connection, *interaction);
        }
        return;
    }
    if let SessionUpdate::InteractionResolved { interaction_id, .. } = update {
        resolve_interaction(app, &interaction_id);
        return;
    }
    if matches!(update, SessionUpdate::SessionUnloaded) {
        app.attached_sessions.remove(&session_id);
        return;
    }
    // 补充消息的落位事件对所有会话都要处理，否则切走期间回来的回执会留下幽灵项。
    if let SessionUpdate::SteeringApplied { id, text, entry_id } = &update {
        crate::queue::steering_applied_with_entry(
            app,
            &session_id,
            *id,
            text,
            entry_id.as_deref(),
            is_current,
        );
        if is_current {
            refresh_context(app, connection);
        }
        return;
    }
    if !is_current {
        // 聚焦子代理时主会话不再是当前会话，但代理面仍挂靠在它上面：
        // 主会话发出的状态事件与新建代理照旧更新名册，避免侧栏在聚焦期间僵住。
        if app.agents_root_id().as_deref() == Some(session_id.as_str()) {
            if let SessionUpdate::AgentStatusChanged {
                agent_id,
                status,
                last_message,
                suspend_reason,
                auto_recovering,
                retry_at_ms,
            } = &update
                && let Some(view) = app.subagents.get_mut(agent_id)
            {
                view.set_status(
                    *status,
                    last_message.clone(),
                    *suspend_reason,
                    *auto_recovering,
                    *retry_at_ms,
                );
                app.subagent_generation = app.subagent_generation.wrapping_add(1);
                app.sync_subagent_sidebar();
            }
            if matches!(&update, SessionUpdate::AgentStarted { .. }) {
                load_subagents(app, connection);
            }
            if matches!(&update, SessionUpdate::PromptFinished { .. }) {
                app.inflight_prompts.remove(&session_id);
            }
            return;
        }
        // 子代理自身的流：TUI 不再另存一份转写（聚焦时它才是当前会话），
        // 只按在飞记账收尾。
        if matches!(&update, SessionUpdate::PromptFinished { .. }) {
            app.inflight_prompts.remove(&session_id);
        }
        return;
    }
    if let SessionUpdate::AgentStarted { agent } = &update {
        app.subagents
            .entry(agent.id.clone())
            .or_insert_with(|| crate::subagent::SubagentView::new(agent.clone()));
        app.subagent_generation = app.subagent_generation.wrapping_add(1);
        app.sync_subagent_sidebar();
    }
    if let SessionUpdate::AgentStatusChanged {
        agent_id,
        status,
        last_message,
        suspend_reason,
        auto_recovering,
        retry_at_ms,
    } = &update
        && let Some(view) = app.subagents.get_mut(agent_id)
    {
        view.set_status(
            *status,
            last_message.clone(),
            *suspend_reason,
            *auto_recovering,
            *retry_at_ms,
        );
        app.subagent_generation = app.subagent_generation.wrapping_add(1);
        app.sync_subagent_sidebar();
    }
    let prompt_started = matches!(
        &update,
        SessionUpdate::PromptStarted { .. } | SessionUpdate::BashStarted { .. }
    );
    // 改变上下文组成或窗口的事件：每次模型请求结束（usage）、消息与工具结果写入、
    // 压缩、回退、模式与模型切换；与 WebUI 圆环同一口径，流式文本不触发。
    let refresh = matches!(
        &update,
        SessionUpdate::PromptStarted { .. }
            | SessionUpdate::ToolFinished { .. }
            | SessionUpdate::PromptFinished { .. }
            | SessionUpdate::PromptRewound { .. }
            | SessionUpdate::EngineChanged { .. }
            | SessionUpdate::AutonomyChanged { .. }
            | SessionUpdate::PlanModeChanged { .. }
            | SessionUpdate::GrillChanged { .. }
            | SessionUpdate::ModelChanged { .. }
            | SessionUpdate::PermissionChanged { .. }
            | SessionUpdate::ContextCompacted { .. }
            | SessionUpdate::AssistantDelta {
                delta: moc_protocol::methods::AssistantDelta::Usage { .. },
                ..
            }
    );
    // 用量只在这些事件后变化：一次提示（含工具轮次）结束，或压缩本身花掉一次调用；
    // 普通子代理的用量在终态时刷新；Fusion 则在统一提示收尾后按整个会话汇总。
    let usage_changed = matches!(
        &update,
        SessionUpdate::PromptFinished { .. } | SessionUpdate::ContextCompacted { .. }
    ) || (is_current
        && matches!(
            &update,
            SessionUpdate::AgentStatusChanged { status, .. }
                if matches!(
                    status,
                    moc_protocol::methods::AgentStatus::Completed
                        | moc_protocol::methods::AgentStatus::Stopped
                        | moc_protocol::methods::AgentStatus::Failed
                        | moc_protocol::methods::AgentStatus::Idle
                        | moc_protocol::methods::AgentStatus::Suspended
                )
        ));
    // unattended 自主程度下计划由 Core 自动原子批准并执行，TUI 不弹审阅也不再代发审批 RPC。
    let is_unattended = app
        .session
        .as_ref()
        .is_some_and(|session| session.autonomy == moc_protocol::SessionAutonomy::Unattended);
    // 有上一版时，提交后立刻把「本版改动」拉下来；审阅窗口默认展示它。
    let revised_plan = match &update {
        SessionUpdate::PlanSubmitted { plan }
            if !is_unattended && plan.previous_plan_id.is_some() =>
        {
            Some(plan.plan_id.clone())
        }
        _ => None,
    };
    // 工具和用量只刷新当前摘要；阶段或轮次变化才需要重新拉取整份历史。
    let review_update = match (&update, app.modal.as_ref()) {
        (SessionUpdate::PlanReviewUpdated { review }, Some(Modal::Plan { state })) => {
            state.audits.last().is_none_or(|r| {
                r.summary.review_id != review.review_id
                    || r.summary.phase != review.phase
                    || r.summary.round != review.round
            })
        }
        (SessionUpdate::PlanUpdated { plan }, Some(Modal::Plan { state })) => {
            state.plan_id == plan.plan_id
        }
        _ => false,
    };
    let prompt_finished = matches!(&update, SessionUpdate::PromptFinished { .. });
    // core 在用户主动切换模型时更新最近使用列表；重读配置让选择器的 Recent 分组跟上。
    let model_changed = matches!(&update, SessionUpdate::ModelChanged { .. });
    apply_update(app, update);
    if prompt_finished
        && matches!(&app.modal,Some(Modal::Plan{state}) if state.contract.is_none()&&state.status.can_approve())
    {
        super::plan::request_audits(app, connection, None);
    }
    if review_update {
        super::plan::request_audits(app, connection, None);
        if let Some(Modal::Plan { state }) = &app.modal
            && !state.review_busy
            && state.previous_plan_id.is_some()
        {
            request_plan_diff(app, connection, state.plan_id.clone());
        }
    }
    if prompt_finished {
        app.inflight_prompts.remove(&session_id);
    }
    if model_changed {
        crate::interaction::reload_configuration(app, connection);
    }
    if let Some(plan_id) = revised_plan {
        request_plan_diff(app, connection, plan_id);
    }
    if prompt_started {
        app.startup_tip = None;
        if app.cancel_requested {
            cancel_prompt(&connection.client, app);
        }
    }
    if refresh {
        refresh_context(app, connection);
    }
    if usage_changed {
        refresh_usage(app, connection, false);
    }
}

/// 压缩完成提示：全量摘要与仅裁剪用不同措辞，避免把裁剪说成完整压缩。
///
/// 多阶段压缩按执行顺序串起各段终点，先裁剪后摘要时是三段。
pub(super) fn compaction_done_note(
    full: bool,
    model: Option<&str>,
    session_model: Option<&str>,
    tokens_before: u64,
    tokens_after: u64,
    stages: &[moc_protocol::CompactStage],
) -> String {
    let chain = moc_protocol::CompactStage::trail(tokens_before, tokens_after, stages)
        .into_iter()
        .map(crate::render::format_tokens)
        .collect::<Vec<_>>()
        .join(" → ");
    if full {
        if let Some(model) = model
            && session_model.is_some_and(|current| current != model)
        {
            return t!(
                "tui.event.compacted_with_model_fmt",
                model = model,
                chain = chain
            )
            .into_owned();
        }
        t!("tui.event.compacted_fmt", chain = chain).into_owned()
    } else {
        t!("tui.event.trimmed_fmt", chain = chain).into_owned()
    }
}

/// 把协议更新折叠进块序列：流式增量续写活动块，工具调用按 ID 归组。
pub(super) fn restore_review(app: &mut App, review: moc_protocol::PlanReviewSummary) {
    if let Some(conclusion) = review.impossible {
        apply_update(
            app,
            SessionUpdate::PlanImpossible {
                conclusion: Box::new(conclusion),
            },
        );
    } else if review.plan_id.is_none()
        || review.phase.running()
        || matches!(
            review.phase,
            moc_protocol::PlanReviewPhase::NeedsInput
                | moc_protocol::PlanReviewPhase::Failed
                | moc_protocol::PlanReviewPhase::Suspended
        )
    {
        apply_update(
            app,
            SessionUpdate::PlanReviewUpdated {
                review: Box::new(review),
            },
        );
    }
}

pub(super) fn apply_update(app: &mut App, update: SessionUpdate) {
    use crate::transcript::Block;
    match update {
        SessionUpdate::AgentStarted { .. } | SessionUpdate::AgentStatusChanged { .. } => {}
        SessionUpdate::BoostChanged { boost } => {
            if let Some(session) = app.session.as_ref().map(|s| s.id.clone()) {
                super::boost::update(app, &session, boost);
                super::boost::hint(app);
            }
        }
        SessionUpdate::TurboChanged { turbo } => {
            if let Some(session) = app.session.as_ref().map(|s| s.id.clone()) {
                super::turbo::update(app, &session, Some(turbo));
            }
        }
        SessionUpdate::SwarmChanged { .. } | SessionUpdate::SwarmActivityChanged { .. } => {}
        SessionUpdate::WorktreePrepareProgress {
            phase,
            detail,
            done: _,
            error,
        } => {
            let msg = error.or(detail).unwrap_or_default();
            app.set_notice(
                t!(
                    "tui.worktree.status_preparing_fmt",
                    stage = phase,
                    msg = msg
                )
                .into_owned(),
            );
        }
        SessionUpdate::WorktreeChanged { worktree, cwd } => {
            if let Some(session) = app.session.as_mut() {
                session.worktree = worktree;
                session.cwd = cwd.clone();
            }
            super::bootstrap::refresh_git_branch(app, &cwd);
        }
        // 在主循环的 apply_update_and_refresh 里单独处理（需要会话上下文）。
        SessionUpdate::SteeringApplied { .. } => {}
        SessionUpdate::AgentMessage { meta, body } => {
            app.push_block(Block::AgentMessage { meta, body })
        }
        SessionUpdate::AgentResult {
            meta, body, at_ms, ..
        } => {
            app.blocks.push(crate::transcript::Entry {
                at_ms: Some(at_ms),
                ..crate::transcript::Entry::new(Block::AgentResult { meta, body })
            });
        }
        // 任务通知真正写进历史、随本轮提示送达模型时才落卡片：进程结束由
        // `JobFinished` 的便签回告，这里留痕的是投递内容本身。
        SessionUpdate::JobNotified {
            at_ms, job, body, ..
        } => {
            app.blocks.push(crate::transcript::Entry {
                at_ms: Some(at_ms),
                ..crate::transcript::Entry::new(Block::job_notice(job, body))
            });
        }
        SessionUpdate::GoalRoundMessage { meta, body } => {
            app.push_block(Block::GoalRound { meta, body })
        }
        SessionUpdate::SwarmWake {
            entry_id,
            at_ms,
            meta,
            body,
        } => {
            if !app.blocks.iter().any(|existing| {
                matches!(
                    &existing.block,
                    Block::SwarmWake { entry_id: Some(id), .. } if id == &entry_id
                )
            }) {
                app.blocks.push(crate::transcript::Entry {
                    at_ms: Some(at_ms),
                    ..crate::transcript::Entry::new(Block::SwarmWake {
                        entry_id: Some(entry_id),
                        meta,
                        body,
                    })
                });
            }
        }
        SessionUpdate::GoalChanged { goal } => {
            app.goal = goal;
        }
        SessionUpdate::FusionPendingChanged { pending } => {
            app.fusion_pending = pending;
        }

        SessionUpdate::ToolPreview {
            preview_id,
            name,
            preview,
            ..
        } => {
            app.clear_transient_notice();
            app.preview_tool(preview_id, name, preview);
        }
        SessionUpdate::ToolPreviewsResolved { calls, .. } => app.resolve_tool_previews(calls),
        SessionUpdate::ToolProgress {
            tool_call_id, rows, ..
        } => app.set_tool_progress(&tool_call_id, rows),
        SessionUpdate::ToolBatchStarted {
            batch_id, calls, ..
        } => {
            app.register_tool_batch(batch_id, calls.into_iter().map(|call| call.tool_call_id));
        }
        SessionUpdate::McpConnecting { servers, .. } => app.mcp_connecting = servers,
        SessionUpdate::ProviderWaiting { wait, .. } => {
            let had_cooldown = app
                .provider_wait
                .as_ref()
                .is_some_and(|prev| prev.wait_ms.is_some());
            app.provider_wait = wait.clone();
            match wait {
                Some(wait) => {
                    if let Some(delay_ms) = wait.wait_ms {
                        app.start_retry_wait(wait.message.clone(), delay_ms);
                    } else {
                        if had_cooldown {
                            app.finish_retry_wait();
                        }
                        app.push_note(wait.message.clone(), NoteTone::Warn);
                    }
                    app.set_warning(wait.message);
                }
                None if had_cooldown => app.finish_retry_wait(),
                None => {}
            }
        }
        SessionUpdate::FusionWait { .. } => {}
        SessionUpdate::GenerationStarted { .. } => {
            // 新一轮尝试开始：重试倒数便签定稿回 core 原文，瞬态告警清除。
            app.provider_wait = None;
            app.clear_transient_notice();
            app.finish_retry_wait();
            app.start_generation();
        }
        SessionUpdate::GenerationDiscarded { .. } => {
            app.provider_wait = None;
            app.clear_transient_notice();
            app.finish_retry_wait();
            app.discard_generation();
        }
        SessionUpdate::GenerationRetry {
            message,
            retry_in_ms,
            ..
        } => {
            app.provider_wait = None;
            app.clear_transient_notice();
            app.discard_generation();
            app.start_retry_wait(message.clone(), retry_in_ms);
            app.set_warning(message);
        }
        SessionUpdate::GuardNotice {
            message,
            terminal,
            transient,
            ..
        } => {
            if terminal {
                app.clear_transient_notice();
                app.discard_generation();
            }
            if transient && !terminal {
                app.set_transient_notice(message);
            } else {
                // 非终态是「已自动纠正/仍在等待」一类的干预提醒：不是失败，但值得留意。
                let tone = if terminal {
                    NoteTone::Error
                } else {
                    NoteTone::Warn
                };
                app.push_note(message.clone(), tone);
                app.set_warning(message);
            }
        }
        // 插件失败即在本进程内停用：转写留下原因与恢复方式，状态栏给一行摘要。
        SessionUpdate::PluginNotice {
            plugin,
            code,
            message,
        } => {
            app.push_note(
                plugin_notice_note(&plugin, &code, &message),
                NoteTone::Error,
            );
            app.set_warning(
                t!(
                    "tui.event.plugin_disabled_fmt",
                    plugin = plugin.as_str(),
                    code = code.as_str()
                )
                .into_owned(),
            );
        }
        SessionUpdate::AssistantDelta { delta, .. } => match delta {
            moc_protocol::methods::AssistantDelta::Text { delta } => {
                app.clear_transient_notice();
                app.finish_thinking();
                if !delta.is_empty()
                    && !app.has_streaming(|block| matches!(block, Block::Assistant { .. }))
                {
                    app.push_block(Block::Assistant {
                        text: String::new(),
                    });
                }
                app.append_streaming(
                    |block| match block {
                        Block::Assistant { text } => Some(text),
                        _ => None,
                    },
                    &delta,
                );
            }
            moc_protocol::methods::AssistantDelta::Reasoning { delta } => {
                app.clear_transient_notice();
                // 只有仍在流式中的思考块才续写：已定稿的块属于上一响应，
                // 新响应要另起一块并重新计时。
                if !delta.is_empty()
                    && !app.has_streaming(|block| {
                        matches!(
                            block,
                            Block::Thinking {
                                duration_ms: None,
                                ..
                            }
                        )
                    })
                {
                    app.start_thinking();
                }
                app.append_streaming_limited(
                    |block| match block {
                        Block::Thinking { text, .. } => Some(text),
                        _ => None,
                    },
                    &delta,
                    128 * 1024,
                    &t!("tui.event.thinking_truncated").into_owned(),
                );
            }
            moc_protocol::methods::AssistantDelta::Usage { usage } => app.apply_usage(usage),
        },
        SessionUpdate::BashStarted {
            tool_call_id,
            command,
        } => app.start_tool_block(ToolCallStart {
            id: tool_call_id,
            name: "bash".into(),
            parent_id: None,
            arguments: serde_json::to_string(&command).expect("Bash 参数可序列化"),
        }),
        SessionUpdate::ToolStarted {
            tool_call_id,
            name,
            parent_tool_call_id,
            arguments,
            prompt_id: _,
        } => {
            app.clear_transient_notice();
            if !moc_shared::model::is_projected_id(&tool_call_id) {
                app.commit_generation();
            }
            app.start_tool_block(ToolCallStart {
                id: tool_call_id,
                name,
                parent_id: parent_tool_call_id,
                arguments,
            });
        }
        SessionUpdate::ToolFinished {
            approval: _,
            tool_call_id,
            name,
            parent_tool_call_id,
            arguments,
            status,
            result,
            duration_ms,
            diff,
            prompt_id: _,
            // TUI 不解析 ANSI，直接展示清理后的结果。
            display: _,
        } => {
            if name == "swarm"
                && !result.is_error
                && app.modal.is_none()
                && result.content.contains("\"open_board\":")
            {
                app.set_notice(t!("tui.swarm.open_board"));
            }
            app.finish_tool_block(ToolCallFinish {
                id: tool_call_id,
                name,
                parent_id: parent_tool_call_id,
                arguments,
                status,
                result,
                duration_ms,
                diff,
            });
        }
        SessionUpdate::PromptStarted { .. } => {
            app.entering_plan = None;
            app.plan_submitted = false;
            app.persistent_deadline = None;
            app.prompt_running = true;
            app.ctrl_c_pending = None;
            app.prompt_started_at = Some(std::time::Instant::now());
            if !app.cancel_requested {
                app.notice = None;
                app.warning = None;
            }
        }
        SessionUpdate::PromptFinished {
            finish_reason,
            message,
            ..
        } => {
            app.finish_prompt();
            notify_abnormal_finish(app, &finish_reason, &message);
            super::boost::hint(app);
        }
        SessionUpdate::TitleChanged { title } => {
            if let Some(session) = app.session.as_mut() {
                session.title = title;
            }
        }
        SessionUpdate::EngineChanged { engine } => {
            if let Some(session) = app.session.as_mut() {
                session.engine = engine;
            }
            if engine == SessionEngine::ClmExperimental {
                app.set_notice(t!("tui.event.clm_enabled").into_owned());
            }
        }
        SessionUpdate::AutonomyChanged { autonomy } => {
            if let Some(session) = app.session.as_mut() {
                session.autonomy = autonomy;
            }
        }
        SessionUpdate::FastModeChanged { enabled } => {
            if let Some(session) = app.session.as_mut() {
                session.fast_mode = enabled;
            }
        }
        SessionUpdate::PlanModeChanged { active } => {
            app.plan_submitted = false;
            // 预选非关闭档时还有紧随其后的 GrillChanged，避免中途闪回 off。
            if !active || app.entering_plan == Some(moc_protocol::GrillIntensity::Off) {
                app.entering_plan = None;
            }
            if let Some(session) = app.session.as_mut() {
                session.plan_active = active;
                if !active {
                    session.grill = moc_protocol::GrillIntensity::Off;
                }
            }
            if !active {
                app.grill_decisions.clear();
                app.grill_decisions_overlay = None;
            }
        }
        SessionUpdate::GrillChanged { intensity } => {
            app.entering_plan = None;
            if let Some(session) = app.session.as_mut() {
                session.grill = intensity;
            }
        }
        SessionUpdate::GrillDecisionsUpdated { decisions } => {
            if decisions.is_empty() {
                app.grill_decisions_overlay = None;
            }
            app.grill_decisions = decisions;
        }
        SessionUpdate::ModelChanged { model } => {
            let reset_usage = app.session.as_ref().is_none_or(|session| {
                let prev = crate::modal::parse_fusion(&session.model);
                let next = crate::modal::parse_fusion(&model);
                prev.is_some() != next.is_some()
                    || prev.map_or(session.model.as_str(), |(lead, _)| lead)
                        != next.map_or(model.as_str(), |(lead, _)| lead)
            });
            if let Some(session) = app.session.as_mut() {
                session.model = model;
            }
            if reset_usage {
                app.usage = moc_protocol::Usage::default();
            }
        }
        SessionUpdate::PermissionChanged { permission } => {
            if let Some(session) = app.session.as_mut() {
                session.permission = permission;
            }
        }
        SessionUpdate::TodoChanged { phases } => app.update_todos(phases),
        SessionUpdate::TodoReminder { .. } => app.push_todo_reminder(),
        // unattended 时不弹审阅；自动批准由 apply_update_and_refresh 发起。
        SessionUpdate::PlanSubmitted { plan } => {
            app.plan_submitted = true;
            if !app.session.as_ref().is_some_and(|session| {
                session.autonomy == moc_protocol::SessionAutonomy::Unattended
            }) {
                open_plan_review(app, plan);
            }
        }
        SessionUpdate::PlanReviewUpdated { review } => {
            if let Some(Modal::Plan { state }) = app.modal.as_mut()
                && review.plan_id.as_ref() == Some(&state.plan_id)
            {
                state.invalidate_review_actions();
                if !state.review_busy && review.phase.running()
                    || matches!(
                        review.phase,
                        moc_protocol::PlanReviewPhase::NeedsInput
                            | moc_protocol::PlanReviewPhase::Failed
                    )
                {
                    state.review_model = None;
                    state.tab = crate::modal::PlanTab::Review;
                }
                state.review_busy = review.phase.running();
                if let Some(last) = state
                    .audits
                    .last_mut()
                    .filter(|r| r.summary.review_id == review.review_id)
                {
                    last.summary = *review;
                } else {
                    state.audits.push(moc_protocol::PlanReview {
                        summary: *review,
                        focus: None,
                        rounds: Vec::new(),
                        action: None,
                        recovery: None,
                        can_resume: false,
                    });
                }
            } else if review.impossible.is_none() && !review.phase.running() {
                app.push_note(
                    format!(
                        "{} · {} {}",
                        t!("tui.plan.tab_review"),
                        crate::modal::review_label(review.phase),
                        if review.phase == moc_protocol::PlanReviewPhase::NeedsInput {
                            t!("tui.plan.review_next").into_owned()
                        } else {
                            review.detail
                        }
                    ),
                    NoteTone::Info,
                );
            }
        }
        SessionUpdate::PlanImpossible { conclusion } => {
            app.plan_submitted = true;
            if matches!(&app.modal, Some(Modal::Plan { .. })) {
                app.set_modal(None);
            }
            app.push_note(
                format!(
                    "{} · {}\n{}\n{}\n{}\n{}",
                    t!("tui.plan.impossible"),
                    conclusion.planner.goal,
                    conclusion.planner.proof,
                    conclusion.reviewer.proof,
                    conclusion.planner.alternatives,
                    conclusion.reviewer.alternatives
                ),
                NoteTone::Warn,
            );
        }
        SessionUpdate::PlanUpdated { plan } => {
            // 同一次审阅里计划被改写（收到批注、被取代、批准）：只更新投影，保留草稿。
            if let Some(Modal::Plan { state }) = app.modal.as_mut()
                && state.plan_id == plan.plan_id
            {
                state.invalidate_review_actions();
                state.status = plan.status;
                state.version = plan.version;
                state.previous_plan_id = plan.previous_plan_id;
                state.submitted = plan.annotations;
            }
        }
        SessionUpdate::ContextCompactionStarted => app.start_compaction(),
        SessionUpdate::ContextCompacted {
            method: _,
            model,
            tokens_before,
            tokens_after,
            full,
            stages,
            ..
        } => {
            let session_model = app.session.as_ref().map(|s| s.model.as_str());
            let text = compaction_done_note(
                full,
                model.as_deref(),
                session_model,
                tokens_before,
                tokens_after,
                &stages,
            );
            app.usage = moc_protocol::Usage::default();
            app.finish_compaction(text, NoteTone::Info);
        }
        SessionUpdate::ContextCompactionFailed { message } => {
            app.finish_compaction(
                t!("tui.steer.compact_failed_fmt", err = message.as_str()).into_owned(),
                NoteTone::Error,
            );
        }
        SessionUpdate::JobStarted { job } | SessionUpdate::JobUpdated { job } => {
            // 前台 bash 任务会同时发送 JobStarted 和 ToolStarted；
            // 后台任务（explicit、自动或手动转后台）只发任务更新。
            // job_id 只在任务确为后台来源时挂上：前台命令不挂「后台」徽标，
            // 转后台时 origin 已在 core 侧改写，这里直接按当前值判断。
            if job.origin.is_background()
                && let Some(entry) = app.tool_entry_mut(&job.tool_call_id)
                && let Block::Tool(tool) = &mut entry.block
            {
                tool.job_id = Some(job.job_id.clone());
                entry.touch();
            }
        }
        SessionUpdate::JobOutput {
            job_id: _,
            tool_call_id,
            tail,
        } => {
            // 更新前台任务的实时输出
            if let Some(entry) = app.tool_entry_mut(&tool_call_id)
                && let Block::Tool(tool) = &mut entry.block
            {
                tool.live_output = Some(tail);
                entry.touch();
            }
        }
        SessionUpdate::JobFinished { job } => {
            // 任务脱离「后台运行中」：摘除徽标。只有后台任务结束才推便签——
            // 前台命令的结果已经随工具卡片落地，再提示就是把前台误报成后台。
            if let Some(entry) = app.tool_entry_mut(&job.tool_call_id)
                && let Block::Tool(tool) = &mut entry.block
            {
                tool.job_id = None;
                entry.touch();
            }
            if job.origin.is_background() {
                let (text, tone) = background_job_finish_note(&job);
                app.push_note(text, tone);
            }
        }
        SessionUpdate::PermissionRequested { .. } => {}
        SessionUpdate::PermissionResolved { .. } => {}
        SessionUpdate::LockChanged { .. } => {}
        SessionUpdate::PersistentDeadline {
            deadline, local, ..
        } => {
            app.persistent_deadline =
                chrono::DateTime::parse_from_rfc3339(&deadline)
                    .ok()
                    .map(|date| {
                        let local_time = date.with_timezone(&chrono::Local);
                        let source = if local { " · Local" } else { "" };
                        format!("{}{source}", local_time.format("%m-%d %H:%M"))
                    });
        }
        SessionUpdate::UpstreamMismatch { fields, .. } => {
            let detail = fields
                .iter()
                .map(|mismatch| match mismatch.field {
                    UpstreamField::Model => {
                        format!("model {} → {}", mismatch.requested, mismatch.reported)
                    }
                    UpstreamField::Effort => {
                        format!("effort {} → {}", mismatch.requested, mismatch.reported)
                    }
                })
                .collect::<Vec<_>>()
                .join(" | ");
            app.set_warning(detail);
        }
        SessionUpdate::DegradationNotice { notice, .. } => {
            if notice.dismissed {
                app.dismiss_degradation_note(&notice.wave_id);
            } else {
                let text = crate::transcript_restore::format_degradation_note(&notice);
                app.upsert_degradation_note(&notice.wave_id, text);
                app.set_warning(
                    t!(
                        "tui.event.degradation_warn",
                        summary = notice.summary.as_str()
                    )
                    .into_owned(),
                );
            }
        }
        SessionUpdate::DegradationDismissed { wave_id } => {
            app.dismiss_degradation_note(&wave_id);
        }
        SessionUpdate::Error {
            message, retryable, ..
        } => {
            // 请求失败了：这段没落库的流式预览不属于任何一次对话，撤掉；
            // 瞬态告警一并清除，在途的重试倒数同样定稿——错误便签才是这次失败的终态。
            app.clear_transient_notice();
            app.finish_retry_wait();
            app.discard_generation();
            let trimmed = message.trim();
            let text = if trimmed.is_empty() {
                t!("tui.event.incomplete_error").into_owned()
            } else {
                t!(
                    "tui.event.error_fmt",
                    message = trimmed,
                    retryable = if retryable {
                        t!("tui.event.retryable")
                    } else {
                        "".into()
                    }
                )
                .into_owned()
            };
            app.push_note(text, NoteTone::Error);
        }
        SessionUpdate::PromptRewound { replayed_tools } => {
            app.rewind_failed_turn(replayed_tools);
        }
        SessionUpdate::BrowserStateChanged { state } => {
            if state.control_mode == moc_protocol::BrowserControlMode::WaitingForUser {
                let reason = state.pause_reason.as_deref().unwrap_or("");
                app.push_note(
                    t!("tui.event.browser_pause_fmt", reason = reason).into_owned(),
                    NoteTone::Info,
                );
            }
        }
        SessionUpdate::BrowserActionHint { .. } => {}
        SessionUpdate::OperationStarted { kind, .. } => {
            if let Some(id) = app.session.as_ref().map(|s| s.id.as_str()) {
                app.attached_last_outcome.remove(id);
            }
            if matches!(
                kind,
                moc_protocol::OperationKind::Prompt
                    | moc_protocol::OperationKind::Retry
                    | moc_protocol::OperationKind::Bash
            ) && !app.prompt_running
            {
                app.prompt_running = true;
                app.prompt_started_at = Some(std::time::Instant::now());
            }
        }
        SessionUpdate::AssistantResponseCommitted { .. } => app.commit_generation(),
        SessionUpdate::OperationFinished { outcome } => {
            apply_failed_outcome_note(app, &outcome);
        }
        SessionUpdate::MainSlotChanged { .. }
        | SessionUpdate::QueueChanged { .. }
        | SessionUpdate::HistoryReset { .. }
        | SessionUpdate::InteractionRequested { .. }
        | SessionUpdate::InteractionResolved { .. }
        | SessionUpdate::BtwEvent { .. }
        | SessionUpdate::SessionUnloaded => {}
        SessionUpdate::UserMessageCommitted { entry } => {
            if app.seen_user_entries.contains(&entry.id) {
                return;
            }
            let session_id = app.session.as_ref().map(|s| s.id.as_str()).unwrap_or("");
            let text = crate::transcript_restore::content_text(&entry.message.content);
            if let Some(last) = entry
                .message
                .content
                .windows(2)
                .rev()
                .find_map(|parts| match parts {
                    [
                        moc_protocol::ContentPart::Text(text),
                        moc_protocol::ContentPart::Image { .. },
                    ] => moc_shared::attach::image_number(text),
                    _ => None,
                })
            {
                app.prompt.set_image_base(app.prompt.image_base.max(last));
            }
            let queued = app
                .queue_views
                .get(session_id)
                .and_then(|v| v.snapshot.submitting_entry_id.as_deref())
                == Some(entry.id.as_str());
            // 已提交补充同样按历史条目 ID 去重，不能用同文匹配在飞请求。
            let already_optimistic = !queued
                && app
                    .blocks
                    .iter()
                    .rev()
                    .take_while(|e| !matches!(e.block, Block::Assistant { .. } | Block::Tool(_)))
                    .any(
                        |e| matches!(&e.block, Block::User { text: existing } if existing == &text),
                    );
            app.seen_user_entries.insert(entry.id.clone());
            if !already_optimistic {
                for block in crate::transcript_restore::blocks_from_entries(&[*entry]) {
                    app.blocks.push(block);
                }
            }
        }
    }
}

/// 后台任务结束时的便签文案与语气（与任务通知卡、WebUI 保持同一语义口径）。
///
/// - `Killed`：中性已停止（`Info`）
/// - `monitored` 带退出码（0 或非 0）：普通结果信息（`Info`）
/// - `monitored` 信号终止（无退出码）：温和告警（`Warn`），优先展示 `job.signal`
/// - `TimedOut` 或 `persistent` 未经主动停止意外退出（即使 `exit 0`）：故障（`Error`）
fn background_job_finish_note(job: &moc_protocol::methods::JobInfo) -> (String, NoteTone) {
    use moc_protocol::methods::{JobLifecycle, JobStatus};

    let cmd = job.command.as_str();
    let signal = job
        .signal
        .as_deref()
        .map(str::trim)
        .filter(|signal| !signal.is_empty());
    match job.status {
        JobStatus::Killed => (
            t!("tui.event.job_stopped_fmt", cmd = cmd).into_owned(),
            NoteTone::Info,
        ),
        JobStatus::TimedOut => (
            t!("tui.event.job_timed_out_fmt", cmd = cmd).into_owned(),
            NoteTone::Error,
        ),
        JobStatus::Exited if job.lifecycle == JobLifecycle::Persistent => {
            let detail = job.exit_code.map_or_else(
                || {
                    signal
                        .map(|signal| format!(" ({signal})"))
                        .unwrap_or_default()
                },
                |code| t!("tui.event.exit_code_fmt", code = code).into_owned(),
            );
            (
                t!(
                    "tui.event.job_persistent_exited_fmt",
                    cmd = cmd,
                    detail = detail.as_str()
                )
                .into_owned(),
                NoteTone::Error,
            )
        }
        JobStatus::Exited => match job.exit_code {
            Some(code) => {
                let detail = t!("tui.event.exit_code_fmt", code = code).into_owned();
                (
                    t!("tui.event.job_done_fmt", cmd = cmd, code = detail.as_str()).into_owned(),
                    NoteTone::Info,
                )
            }
            None => {
                let detail = signal
                    .map(|signal| format!(" ({signal})"))
                    .unwrap_or_else(|| t!("tui.event.job_no_exit_code").into_owned());
                (
                    t!("tui.event.job_done_fmt", cmd = cmd, code = detail.as_str()).into_owned(),
                    NoteTone::Warn,
                )
            }
        },
        JobStatus::Running | JobStatus::Killing => (
            t!("tui.event.job_done_fmt", cmd = cmd, code = "").into_owned(),
            NoteTone::Info,
        ),
    }
}

/// 失败的提示/重试操作结束或会话重连附着时，若当前轮次尚未展示错误便签，则补写返回的报错详情。
pub(super) fn apply_failed_outcome_note(
    app: &mut App,
    outcome: &moc_protocol::methods::OperationOutcomeSummary,
) {
    use moc_protocol::methods::{OperationKind, OperationPhase};
    if outcome.phase != OperationPhase::Failed
        || !matches!(outcome.kind, OperationKind::Prompt | OperationKind::Retry)
    {
        return;
    }
    let Some(message) = outcome
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let already_notified = app
        .blocks
        .iter()
        .rev()
        .take_while(|entry| !matches!(entry.block, Block::User { .. }))
        .any(|entry| {
            matches!(
                entry.block,
                Block::Note {
                    tone: NoteTone::Error,
                    ..
                }
            )
        });
    if already_notified {
        return;
    }
    app.push_note(
        t!("tui.event.error_fmt", message = message, retryable = "").into_owned(),
        NoteTone::Error,
    );
}

/// 本轮以非正常终态收尾且尚未展示错误/告警便签时，补写一条可见提示，避免静默停机。
fn notify_abnormal_finish(app: &mut App, finish_reason: &FinishReason, message: &Message) {
    let already_notified = app
        .blocks
        .iter()
        .rev()
        .take_while(|entry| !matches!(entry.block, Block::User { .. }))
        .any(|entry| {
            matches!(
                entry.block,
                Block::Note {
                    tone: NoteTone::Error | NoteTone::Warn,
                    ..
                }
            )
        });
    if already_notified {
        return;
    }
    let tone = match finish_reason {
        FinishReason::Stop
        | FinishReason::StopSequence
        | FinishReason::ToolCalls
        | FinishReason::Cancelled
        | FinishReason::LoopDetected
        | FinishReason::PauseTurn => return,
        FinishReason::Other(reason) if reason == "error" || reason == "compacted" => return,
        FinishReason::Refusal | FinishReason::ContentFilter | FinishReason::Other(_) => {
            NoteTone::Error
        }
        FinishReason::Length | FinishReason::Interrupted | FinishReason::MaxTurns => NoteTone::Warn,
    };
    let has_output = message.content.iter().any(|part| match part {
        moc_protocol::ContentPart::Text(text) => !text.trim().is_empty(),
        moc_protocol::ContentPart::ToolCall(_) => true,
        _ => false,
    });
    let reason = finish_reason.to_string();
    let text = if !has_output {
        t!("tui.event.empty_finish_reason_fmt", reason = reason).into_owned()
    } else {
        t!("tui.event.finish_reason_fmt", reason = reason).into_owned()
    };
    app.push_note(text, tone);
}

pub(super) fn start_auto_prompt(
    app: &mut App,
    connection: &EmbeddedConnection,
    auto_prompt: Option<String>,
) {
    let Some(prompt) = auto_prompt else {
        return;
    };
    let Some(session_id) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    app.inflight_prompts.insert(session_id.clone());
    app.prompt_running = true;
    crate::queue::send_prompt(
        &connection.client,
        session_id,
        vec![InputPart::Text { text: prompt }],
        None,
        app.events.clone(),
    );
}
