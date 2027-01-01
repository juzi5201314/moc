use super::FINISH_SUSPENDED;
use super::PromptRun;
use super::ReplayCall;
use super::RequestWarning;
use super::attempt::{AttemptError, Attempts, Generation, Transport};
use super::failure::PromptError;
use super::flush_reminders;
use super::guard::CycleAction;
use super::guard::ToolCycles;
use super::input;
use super::recovery::{Action, Recovery};
use super::reminders;
use super::request::CacheAnchors;
use super::request::build_request;
use super::request::upstream_mismatches;
use super::retry::has_visible_output;
use super::retry::has_visible_reasoning;
use super::tools::NOT_EXECUTED;
use super::tools::execute_tool_batch;
use super::tools::persist_tool_result;
use super::turn_inputs;
use super::warnings::{discard_preview, emit_fatal, wait_for_retry};
use crate::agents::sidekick::collection;
use crate::compact;
use crate::compact::replay::model_messages;
use crate::service::flush_plugin_notices;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::service::{CallOutcome, CoreInner};
use crate::session::entries::FailurePhase;
use crate::session::store::now_ms;
use crate::system_prompt::reminder;
use crate::tools::ToolCtx;
use moc_i18n::t;
use moc_llm::FinishReason;
use moc_llm::Message;
use moc_llm::Usage;
use moc_protocol::RpcError;
use moc_protocol::methods::PromptResult;
use moc_protocol::methods::SessionUpdate;
use moc_protocol::methods::ToolStatus;
use std::sync::Arc;

pub(super) fn run_prompt_locked<'a>(
    inner: Arc<CoreInner>,
    op: &'a OperationContext,
    mut params: moc_protocol::methods::PromptParams,
    record: Arc<crate::session::SessionRecord>,
    run: PromptRun,
) -> futures_util::future::BoxFuture<'a, Result<PromptResult, PromptError>> {
    Box::pin(async move {
        // 准备阶段可能递归恢复挂起的子代理，避免此时叠加整个执行循环的栈帧。
        let prepared = input::prepare(&inner, op, &mut params, &record, &run).await?;
        run_prepared(inner, op, params, record, run, prepared).await
    })
}

fn run_prepared<'a>(
    inner: Arc<CoreInner>,
    op: &'a OperationContext,
    params: moc_protocol::methods::PromptParams,
    record: Arc<crate::session::SessionRecord>,
    run: PromptRun,
    prepared: input::Prepared,
) -> futures_util::future::BoxFuture<'a, Result<PromptResult, PromptError>> {
    Box::pin(async move {
        let input::Prepared {
            state_snapshot,
            project,
            model,
            mut replay_calls,
            user_message,
            user_entry_id,
            plugins,
            engine,
            mode,
            permission,
            mut plugin_context,
            agent_meta,
            goal_meta,
            swarm_wake,
            source,
            images,
            first_prompt,
            prepared_sidekick,
            abandoned_ptc_journals,
        } = prepared;
        let project_config = Arc::clone(&project.config);
        let runtime = inner.runtime(&params.session_id).await;
        let guard = runtime
            .guard
            .lock()
            .clone()
            .expect("运行中的提示一定持有共享预算");
        let mut tool_cycles = ToolCycles::default();
        let mut state = record.state.lock().await;
        if !matches!(
            run,
            PromptRun::Normal
                | PromptRun::Boost
                | PromptRun::AgentUserWake
                | PromptRun::Swarm
                | PromptRun::SwarmWake(Some(_))
        ) {
            // 重试与后台唤醒不落库用户/唤醒消息，`prompt_sequence` 不会随 append 自增；
            // 这里显式推进一位，保证本次 `prompt_id` 与上一条提示不撞号（该计数由
            // transcript 推导、不写入磁盘，协议层也不解释它，重启后重新计数即可）。
            state.prompt_sequence = state.prompt_sequence.saturating_add(1);
        }
        let prompt_id = crate::ids::prompt_id(state.prompt_sequence);
        let clm_active = engine == moc_protocol::methods::SessionEngine::ClmExperimental;
        let cwd = std::path::PathBuf::from(&state.session.cwd);
        drop(state);
        if clm_active {
            let current = record.state.lock().await.clone();
            if current.clm_context.is_none() {
                let initial = model_messages(&current, None, Some(&model));
                crate::tools::clm::ensure_context(
                    &inner.sessions,
                    &params.session_id,
                    &current,
                    &initial,
                )
                .await?;
            } else if let Some(user_message) = &user_message {
                let clm_message = match &swarm_wake {
                    Some(meta) => Message::custom(meta.context_text(&user_message.text())),
                    None => user_message.clone(),
                };
                crate::tools::clm::append_message(
                    &inner.sessions,
                    &record.state,
                    &params.session_id,
                    &clm_message,
                )
                .await?;
            }
        }

        // 重试与后台唤醒没有新的用户正文：`beforePrompt` 仍触发，但 `text` 为空、`images` 为 0。
        let prompt_text = user_message.as_ref().map(Message::text).unwrap_or_default();
        crate::service::plugin_events::before_prompt(
            &plugins,
            &plugin_context,
            crate::service::plugin_events::prompt_started_payload(
                &prompt_id,
                first_prompt,
                &model.selector,
                &plugin_context.mode,
                permission,
                source,
                &prompt_text,
                images,
            ),
        )
        .await;
        op.emit(SessionUpdate::PromptStarted {
            prompt_id: prompt_id.clone(),
            model: model.selector.clone(),
            at_ms: now_ms(),
            user_entry_id,
        });
        let codex = super::persistent::CodexTurn::new(&model);
        let responses_turn = runtime.responses.turn(&params.session_id, &prompt_id);
        if let Some(turn) = codex {
            op.emit(SessionUpdate::PersistentDeadline {
                prompt_id: prompt_id.clone(),
                deadline: turn.deadline(),
                local: true,
            });
        }

        // 提示前给仍在首次握手的 MCP 极短宽限窗口，快服务首轮即可用，慢/卡死服务不阻塞任何模式（Standard/PTC/CLM）的提示。
        const MCP_PROMPT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
        let cancel = op.cancel.clone();
        // 一次提示内按每轮边界同步 MCP 状态与工具变更；宽限期内未完成握手的慢服务在后台继续连接。
        let reviewing = params.session_id.starts_with(crate::ids::REVIEW_PREFIX);
        let legacy_reviewer = reviewing && !state_snapshot.evidence_reviewer;
        let mut mcp = if legacy_reviewer {
            moc_mcp::McpManager::new(Vec::new(), cancel.child_token())
        } else {
            inner.prompt_mcp(&project).await?
        };
        mcp.start().await;
        let connecting = mcp.connecting();
        let notified_mcp = !connecting.is_empty();
        if notified_mcp {
            op.emit(SessionUpdate::McpConnecting {
                prompt_id: prompt_id.clone(),
                servers: connecting,
            });
        }
        mcp.wait_ready_within(&cancel, MCP_PROMPT_GRACE)
            .await
            .map_err(|_| crate::CoreError::Cancelled)?;
        if notified_mcp {
            // 宽限等待已结束：后续可能进入工具重放、自动压缩或请求重试，不能等 GenerationStarted 再清。
            op.emit(SessionUpdate::McpConnecting {
                prompt_id: prompt_id.clone(),
                servers: Vec::new(),
            });
        }
        // 加载期失败的插件只有在宿主建好后才有通知：先把积压送达模型与前端。
        flush_plugin_notices(&plugins, &record.state, &inner, &params.session_id).await;
        let subagent = state_snapshot.session.is_subagent();
        let partner =
            crate::agents::roles::is_sidekick(state_snapshot.session.agent_preset.as_deref());
        let grants_owner =
            if partner && let Some(parent) = &state_snapshot.session.parent_session_id {
                inner.runtime(parent).await
            } else {
                Arc::clone(&runtime)
            };
        let effective_caps = inner
            .effective_session_capabilities(&params.session_id, &op.capabilities)
            .await;
        let mut skill_flags = inner.builtin_skill_flags_for_caps(&effective_caps, subagent);
        skill_flags.swarm = state_snapshot.swarm;
        let ask_supported = !state_snapshot.review_revision
            && inner.ask_available_for_caps(&effective_caps, state_snapshot.session.autonomy);
        let prompt_tools = super::prefix::PromptTools::new(
            &inner,
            &project_config,
            &state_snapshot,
            &model,
            mode,
            Some(&plugins),
            codex,
            Arc::clone(&mcp),
            ask_supported,
        )?;
        let catalog = Arc::clone(&prompt_tools.catalog);
        let skills = if reviewing {
            Arc::new(crate::skills::SkillIndex::empty())
        } else {
            inner.prompt_skills(&project, skill_flags).await?
        };
        let mut last_message = Message::default();
        // 只在 break 前赋值；循环没有别的出口，所以不需要初值。
        let mut final_reason: FinishReason;
        let mut usage = Usage::default();
        let mut length_continues = 0usize;
        let mut yield_reminders = 0usize;
        let mut persistent_deadline = None;
        let mut cycle_redirect = None;
        // 思维链重复时先纠偏再重试；只有反复命中才按循环终止。
        let mut thinking_redirects = 0usize;
        // 目录在每轮请求前同步 MCP 状态、工具集及配置重载；变化时通过尾部提醒告知模型，不改写系统前缀。
        let mut catalog_rev = catalog.revision();
        let mut mcp_index = crate::tools::declarations::render_mcp_index(
            &catalog,
            engine,
            mode,
            ask_supported,
            &project_config,
            model.context_window,
        );
        let mut mcp_state = crate::tools::declarations::render_mcp_state(&catalog);
        let context_files = project.context_files().await?;
        if let Some(message) = context_files.take_warning() {
            op.emit(SessionUpdate::GuardNotice {
                prompt_id: prompt_id.clone(),
                message,
                terminal: false,
                transient: false,
            });
        }
        let can_yield = prompt_tools.surface.allows_in("yield", mode);
        let subagent_prompt =
            crate::agents::subagent_prompt(&inner, &params.session_id, can_yield).await;
        let plugin_prompt = plugins.prompt_text(&plugin_context).await;
        *runtime.plugin_prompt.lock() =
            super::prefix::PluginPrompt::capture(&plugins, &plugin_context, &plugin_prompt);
        let system = crate::system_prompt::compose(prompt_tools.pieces(
            &inner,
            &project_config,
            &model,
            &state_snapshot,
            &effective_caps,
            &context_files.files,
            &skills,
            &plugin_prompt,
            subagent_prompt.as_ref().map(|prompt| prompt.block.as_str()),
        ));
        let tools_available = prompt_tools.definitions;
        let surface = prompt_tools.surface;
        // 代理列表随兄弟代理的状态变化，放在尾部提醒里，免得每次变化都让系统前缀缓存失效。
        let roster = subagent_prompt.map(|prompt| prompt.roster);
        // 系统提示与工具定义在整次提示运行内不变，在锁外预计算一次固定 token 开销。
        let fixed_tokens = {
            let counter = compact::TokenCounter::for_model(&model);
            counter
                .messages_tokens(&system.messages)
                .saturating_add(counter.tools_tokens(&tools_available))
        };

        // 已发起过的模型请求轮数；`max_turns` 在发起下一轮前截断，默认 `None` 不限制。
        // 同一轮内的重试与溢出重发不算新一轮；重放 `/retry` 剪掉的批次不占轮次。
        let mut model_turns = 0u32;
        let mut suspend_meta: Option<crate::service::SuspendExecutionMeta> = None;
        // 恢复只续等已派发的工作；平时先允许 Lead 并行，准备收尾才强制等齐。
        let fusion = model.fusion.as_ref().filter(|_| {
            !subagent
                && !state_snapshot.boost_root
                && !state_snapshot.turbo_root
                && state_snapshot.swarm.is_none()
                && mode == crate::service::mode::Mode::Default
        });
        if !crate::config::model::is_fusion_selector(&state_snapshot.model)
            && !subagent
            && state_snapshot.swarm.is_none()
            && mode == crate::service::mode::Mode::Default
        {
            let pending = record.state.lock().await.pending_sidekick.clone();
            if let Some(id) = pending {
                // 单模型真正收到新一轮默认输入后，任务所有权转给主会话。仅切换模型或只读查询不会走到这里，
                // 因此用户可以在没有新请求的情况下切回 Fusion 并继续原 Sidekick。
                collection::take_over(&inner, &params.session_id, &id)
                    .await
                    .map_err(PromptError::from)?;
            }
            for dir in abandoned_ptc_journals {
                crate::tools::ptc::clear_journal(&dir).await;
            }
        }
        let mut join_sidekick = run == PromptRun::Retry;
        if let Some(prepared) = prepared_sidekick {
            crate::agents::sidekick::launch_resume(&inner, op, prepared).await?;
            join_sidekick = true;
        } else if let Some(pair) = fusion {
            let pending = record.state.lock().await.pending_sidekick.clone();
            if let Some(id) = pending {
                let desired = project_config.resolve_model(&pair.sidekick)?;
                match Box::pin(crate::agents::sidekick::resume_pending(
                    &inner, op, &id, &desired,
                ))
                .await
                {
                    Err(error @ crate::CoreError::Llm(_)) => {
                        guard.fail_partner_compaction(error, &desired.selector);
                    }
                    result => result?,
                }
                join_sidekick = true;
            }
        }
        let mut waiting_on_children = false;
        let mut missing_decisions = 0;
        'turns: loop {
            if cancel.is_cancelled() {
                final_reason = FinishReason::Cancelled;
                break 'turns;
            }
            // 恢复批次也包含 wait=None 的 NotDispatched，不能按单项等待状态判断。
            let replaying = replay_calls.is_some();
            let (calls, epoch, budget) = match replay_calls.take() {
                // MCP、插件和代理恢复都准备好后再移除占位，启动中断仍可按原证据重试。
                Some(tail) => {
                    let epoch = inner.sessions.permission(&params.session_id).await?;
                    (tail.commit(&inner, &params.session_id).await?, epoch, None)
                }
                None => {
                    let mut parallel = false;
                    if state_snapshot.boost_root && super::boost::drive(&inner, op, &record).await?
                    {
                        waiting_on_children = true;
                        final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                        break 'turns;
                    }
                    if fusion.is_some() {
                        // 最后一轮额度留给复核，而不是生成一份注定不能交付的答复。
                        let join = std::mem::take(&mut join_sidekick)
                            || params
                                .max_turns
                                .is_some_and(|max| model_turns.saturating_add(1) >= max);
                        match collection::before_request(
                            &inner,
                            &record,
                            op,
                            &prompt_id,
                            &project_config,
                            join,
                        )
                        .await?
                        {
                            collection::Next::Ready => {}
                            collection::Next::Parallel => parallel = true,
                            collection::Next::Suspended => {
                                waiting_on_children = true;
                                final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                break 'turns;
                            }
                            collection::Next::Cancelled => {
                                final_reason = FinishReason::Cancelled;
                                break 'turns;
                            }
                        }
                    }
                    if params.max_turns.is_some_and(|max| model_turns >= max) {
                        final_reason = FinishReason::MaxTurns;
                        break 'turns;
                    }
                    model_turns += 1;
                    let first_turn = model_turns == 1;
                    for entry in super::super::management::drain_steering(
                        &inner,
                        &params.session_id,
                        &op.operation_id,
                        false,
                    )
                    .await?
                    {
                        guard.goal_evidence.lock().interrupt();
                        op.emit(SessionUpdate::SteeringApplied {
                            id: entry.id,
                            text: entry.text,
                            entry_id: Some(entry.entry_id),
                        });
                    }
                    if crate::agents::drain_inbox(&inner, op, &params.session_id, false).await? > 0
                    {
                        guard.goal_evidence.lock().interrupt();
                    }
                    if !legacy_reviewer
                        && let Ok(latest_mcp) = inner.project_mcp(&cwd).await
                        && !Arc::ptr_eq(&mcp, &latest_mcp)
                    {
                        mcp = latest_mcp;
                        mcp.start().await;
                    }
                    catalog.sync(&mcp);
                    let next_rev = catalog.revision();
                    if next_rev != catalog_rev {
                        catalog_rev = next_rev;
                        mcp_index = crate::tools::declarations::render_mcp_index(
                            &catalog,
                            engine,
                            mode,
                            ask_supported,
                            &project_config,
                            model.context_window,
                        );
                        mcp_state = crate::tools::declarations::render_mcp_state(&catalog);
                    }
                    let permission = inner.sessions.permission(&params.session_id).await?.mode;
                    plugin_context.permission = permission.as_str().to_owned();
                    let candidates = reminders::prepare(reminders::Scope {
                        inner: &inner,
                        record: &record,
                        runtime: &runtime,
                        op,
                        session_id: &params.session_id,
                        prompt_id: &prompt_id,
                        project_config: &project_config,
                        surface: &surface,
                        engine,
                        mode,
                        permission,
                        roster: &roster,
                        mcp_index: &mcp_index,
                        mcp_state: &mcp_state,
                        cycle_redirect: cycle_redirect.take(),
                        codex: codex.filter(|_| !clm_active),
                        first_turn,
                    })
                    .await?;
                    let phase = if state_snapshot.boost_root {
                        record
                            .state
                            .lock()
                            .await
                            .boost
                            .as_ref()
                            .map(|cp| cp.summary.phase)
                    } else {
                        None
                    };
                    let turbo_decision = state_snapshot.turbo_root
                        && record.state.lock().await.turbo.as_ref().is_some_and(|s| {
                            s.phase.active() && s.phase != moc_protocol::TurboPhase::Paused
                        });
                    let needs_decision = turbo_decision
                        || matches!(
                            phase,
                            Some(
                                moc_protocol::BoostPhase::Route | moc_protocol::BoostPhase::Verify
                            )
                        );
                    let stage_tools = phase
                        .filter(|phase| *phase != moc_protocol::BoostPhase::Verify)
                        .map(|phase| {
                            tools_available
                                .iter()
                                .filter(|tool| super::boost::permits(phase, &tool.name))
                                .cloned()
                                .collect::<Vec<_>>()
                        });
                    let tools_available = stage_tools.as_ref().unwrap_or(&tools_available);
                    let load_inputs = async || {
                        let state = record.state.lock().await;
                        turn_inputs(&state, &system.messages, &model, fixed_tokens)
                    };
                    let mut inputs = load_inputs().await;
                    let skeleton = compact::sample::PromptSkeleton {
                        system: &system.messages,
                        static_prefix: &system.static_prefix,
                        tools: tools_available,
                    };
                    let sampler = compact::sample::Sampler::new(
                        &inner,
                        &project_config,
                        &params.session_id,
                        &model,
                        skeleton,
                    );
                    // 预火只改变 grok_build 压缩的输入来源；触发条件在函数内部判断。
                    compact::grok_build::prefire::maybe_prefire(
                        &inner,
                        &params.session_id,
                        &project_config,
                        &model,
                        inputs.context_tokens,
                        skeleton,
                        &op.cancel,
                    )
                    .await;
                    if compact::auto_threshold_enabled(&project_config, engine)
                        && (first_turn || project_config.compaction.mid_prompt)
                        && inputs.context_tokens
                            > compact::threshold(&project_config, model.context_window)
                    {
                        match compact::compact_turn(
                            &sampler,
                            op,
                            compact::CompactReason::Threshold,
                            Some(&inputs.messages),
                            inputs.context_tokens,
                            inputs.fixed_tokens,
                        )
                        .await
                        {
                            Ok(report) => {
                                super::degradation::check_and_notify(&inner, &params.session_id)
                                    .await;
                                if !report.created_headroom {
                                    tracing::warn!(
                                        session_id = %params.session_id,
                                        tokens_after = report.result.tokens_after,
                                        recovery_band = compact::recovery_band(&project_config, model.context_window),
                                        "压缩没有腾出足够的上下文空间，停止自动续写，避免反复压缩"
                                    );
                                }
                                if !report.created_headroom
                                    || !project_config.compaction.auto_continue
                                {
                                    final_reason = FinishReason::Other("compacted".into());
                                    break 'turns;
                                }
                                // 压缩重写了可见历史，先前写进去的提醒可能被摘要取代；
                                // 状态层已经清空去重表，这里补一份仍生效的持久/基线条目（不重发一次性通知）。
                                flush_reminders(
                                    &inner,
                                    &params.session_id,
                                    &record,
                                    engine,
                                    &candidates,
                                    false,
                                )
                                .await?;
                                inputs = load_inputs().await;
                            }
                            Err(error) => {
                                tracing::warn!(session_id = %params.session_id, %error, "自动上下文压缩失败，继续请求")
                            }
                        }
                    }
                    let make_request = |inputs: &mut super::TurnInputs| {
                        let mut messages = std::mem::take(&mut inputs.messages);
                        // CLM 用整块实时上下文替代历史消息，时钟仍须直接送达。
                        if let Some(turn) = codex.filter(|_| clm_active) {
                            messages.push(Message::custom(format!(
                                "{} {}",
                                turn.instructions(),
                                turn.time()
                            )));
                        }
                        let mut request = build_request(
                            &model,
                            &project_config,
                            messages,
                            tools_available.clone(),
                            &params.session_id,
                            CacheAnchors {
                                instruction_static: &system.static_prefix,
                                trailing_reminders: usize::from(clm_active && codex.is_some()),
                            },
                        );
                        request.options.video_outputs = std::mem::take(&mut inputs.video_outputs);
                        request
                    };
                    let mut request = make_request(&mut inputs);
                    let priority = if !subagent {
                        crate::concurrency::RequestPriority::Interactive
                    } else if model_turns >= 4 {
                        crate::concurrency::RequestPriority::Finishing
                    } else {
                        crate::concurrency::RequestPriority::Subagent
                    };
                    // 受管接力不能换供应商。主验收和工作者的上游中断都需从当前阶段恢复。
                    let boost = state_snapshot.boost_root
                        || state_snapshot.turbo_root
                        || crate::agents::managed::managed(
                            state_snapshot.session.agent_preset.as_deref(),
                        );
                    let suspend_member = |error: &moc_llm::LlmError| {
                        (boost || (subagent && !partner))
                            && (error.is_transient_upstream()
                                || ((boost || state_snapshot.swarm.is_some())
                                    && error.is_quota_or_auth()))
                    };
                    let make_suspend_meta = |error: &moc_llm::LlmError| {
                        let reason = if error.is_quota_or_auth() {
                            moc_protocol::methods::SuspendReasonKind::Escalated
                        } else if error.is_rate_limit() {
                            moc_protocol::methods::SuspendReasonKind::RateLimited
                        } else {
                            moc_protocol::methods::SuspendReasonKind::TransientUpstream
                        };
                        crate::service::SuspendExecutionMeta {
                            reason,
                            detail: Some(error.summary()),
                            rate_key: model.rate_key(),
                            retry_after: error.retry_after(),
                            max_attempts: model.llm.retry.max_attempts,
                            max_backoff_secs: model.llm.retry.max_backoff_secs,
                            max_concurrency: model.recovery_limit(),
                            auto_resume_window_secs: project_config.agents.auto_resume_window_secs,
                        }
                    };
                    let transport = Transport {
                        inner: &inner,
                        op,
                        prompt_id: &prompt_id,
                        model: &model,
                        project_config: &project_config,
                        priority,
                        guard: &guard,
                        plugins: &plugins,
                        plugin_context: &plugin_context,
                        responses_turn: &responses_turn,
                        codex,
                        parallel: parallel || needs_decision,
                    };
                    let mut attempts = Attempts::default();
                    let mut recovery = Recovery::new(
                        project_config.compaction.enabled,
                        runtime.image_limits.get(&model.llm),
                    );
                    // 进入此循环后不再领取轮次、消费追加输入或准备提醒。只有接受响应才能离开它去提交。
                    let (
                        response,
                        Generation {
                            response_id,
                            interrupted,
                            mut previews,
                            preview_identities,
                            text_spans,
                            reasoning_timing,
                            first_token_ms,
                            active_ms,
                        },
                    ) = loop {
                        if cancel.is_cancelled() {
                            final_reason = guard.reason();
                            break 'turns;
                        }
                        let warning = RequestWarning::spawn(
                            op,
                            &prompt_id,
                            project_config.limits.request_warn_secs,
                        );
                        request.options.image_limits = recovery.image_limits;
                        let result = transport
                            .send(
                                &mut request,
                                inputs.context_tokens,
                                &mut attempts,
                                &mut persistent_deadline,
                                &mut usage,
                            )
                            .await;
                        drop(warning);
                        let (phase, error) = match result {
                            Ok(received) => {
                                if recovery.image_retries > 0 && attempts.images.images > 0 {
                                    runtime
                                        .image_limits
                                        .remember(&model.llm, recovery.image_limits);
                                }
                                break received;
                            }
                            Err(AttemptError::Cancelled) => {
                                final_reason = guard.reason();
                                break 'turns;
                            }
                            Err(AttemptError::ProbeBlocked) => {
                                final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                suspend_meta = Some(crate::service::SuspendExecutionMeta {
                                reason: moc_protocol::SuspendReasonKind::Escalated,
                                detail: Some("Automatic recovery expired or the provider quota is blocked.".into()),
                                rate_key: model.rate_key(), retry_after: None,
                                max_attempts: model.llm.retry.max_attempts,
                                max_backoff_secs: model.llm.retry.max_backoff_secs,
                                max_concurrency: model.recovery_limit(), auto_resume_window_secs: 0,
                            });
                                break 'turns;
                            }
                            Err(AttemptError::Local(error)) => return Err(error.into()),
                            Err(AttemptError::Rejected(phase, error)) => (phase, error),
                        };
                        let sent =
                            (phase != FailurePhase::Preparation).then(|| attempts.retry.attempts());
                        let streaming = phase == FailurePhase::Stream;
                        let action = recovery.decide(
                            phase,
                            error,
                            &mut attempts,
                            &model.llm.retry,
                            thinking_redirects,
                            cancel.is_cancelled(),
                        );
                        // 需要重写历史时先释放失效的编码结果。流内只在失败后才重建旧投影，供压缩和比对使用。
                        if matches!(
                            action,
                            Action::Compact(_)
                                | Action::StripReasoning(_)
                                | Action::Redirect(_)
                                | Action::ReduceImages(_)
                        ) {
                            attempts.prepared = None;
                            if streaming {
                                request = make_request(&mut load_inputs().await);
                            }
                        }
                        let repair = match action {
                            Action::Cancel => {
                                final_reason = guard.reason();
                                break 'turns;
                            }
                            Action::Stop(violation) => {
                                guard.stop(violation);
                                final_reason = guard.reason();
                                break 'turns;
                            }
                            Action::ReduceImages(limits) => {
                                recovery.image_retries += 1;
                                recovery.image_limits = limits;
                                discard_preview(
                                    op,
                                    &prompt_id,
                                    t!("core.err.image_retry").into_owned(),
                                );
                                continue;
                            }
                            Action::Fail(error) => {
                                if phase != FailurePhase::Preparation && suspend_member(&error) {
                                    emit_fatal(op, &prompt_id, &error.to_string());
                                    last_message = Message::assistant_text(error.summary());
                                    suspend_meta = Some(make_suspend_meta(&error));
                                    final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                    break 'turns;
                                }
                                if phase != FailurePhase::Preparation
                                    && subagent
                                    && !partner
                                    && error.is_quota_or_auth()
                                {
                                    *runtime.pending_suspend.lock() =
                                        Some(make_suspend_meta(&error));
                                }
                                return Err(PromptError::model(error, phase, sent));
                            }
                            Action::Backoff { wait, reason } => {
                                tokio::select! {
                                    biased;
                                    _ = cancel.cancelled() => {
                                        final_reason = guard.reason();
                                        break 'turns;
                                    }
                                    _ = wait_for_retry(op, &prompt_id, wait, reason, streaming) => {}
                                }
                                if !streaming {
                                    // 建流前的原样重试复用压图和编码结果。
                                    continue;
                                }
                                None
                            }
                            Action::Compact(error) => {
                                recovery.compactions_left -= 1;
                                if streaming {
                                    discard_preview(op, &prompt_id, error.summary());
                                }
                                let report = compact::compact_turn(
                                    &sampler,
                                    op,
                                    compact::CompactReason::Overflow,
                                    Some(&request.messages),
                                    inputs.context_tokens,
                                    inputs.fixed_tokens,
                                )
                                .await;
                                if cancel.is_cancelled() {
                                    final_reason = guard.reason();
                                    break 'turns;
                                }
                                match report {
                                    Ok(report) if report.created_headroom => {
                                        super::degradation::check_and_notify(
                                            &inner,
                                            &params.session_id,
                                        )
                                        .await;
                                    }
                                    Ok(_) => return Err(PromptError::no_headroom(error, sent)),
                                    Err(crate::CoreError::Llm(error)) if suspend_member(&error) => {
                                        emit_fatal(op, &prompt_id, &error.to_string());
                                        last_message = Message::assistant_text(error.summary());
                                        suspend_meta = Some(make_suspend_meta(&error));
                                        final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                        break 'turns;
                                    }
                                    Err(compact_error) => {
                                        return Err(PromptError::overflow(error, compact_error));
                                    }
                                }
                                if !project_config.compaction.auto_continue {
                                    final_reason = FinishReason::Other("compacted".into());
                                    break 'turns;
                                }
                                flush_reminders(
                                    &inner,
                                    &params.session_id,
                                    &record,
                                    engine,
                                    &candidates,
                                    false,
                                )
                                .await?;
                                Some(error)
                            }
                            Action::StripReasoning(error) => {
                                if !request.messages.iter().any(|message| {
                                    message.role == moc_llm::Role::Assistant
                                        && replays_reasoning(&model, &request, message)
                                }) || !try_strip_old_reasoning(
                                    &inner,
                                    op,
                                    &record,
                                    &params.session_id,
                                    &prompt_id,
                                )
                                .await?
                                {
                                    return Err(PromptError::model(error, phase, sent));
                                }
                                recovery.can_strip = false;
                                if streaming {
                                    discard_preview(op, &prompt_id, error.summary());
                                }
                                Some(error)
                            }
                            Action::Redirect(violation) => {
                                thinking_redirects += 1;
                                discard_preview(op, &prompt_id, violation.to_string());
                                flush_reminders(
                                    &inner,
                                    &params.session_id,
                                    &record,
                                    engine,
                                    &[reminders::thinking_redirect(&violation.detail)],
                                    true,
                                )
                                .await?;
                                Some(moc_llm::LlmError::Guard(violation))
                            }
                        };
                        inputs = load_inputs().await;
                        let next = make_request(&mut inputs);
                        if let Some(cause) = repair {
                            // 压缩目标线可能本就高于实际请求大小；相同输入不能据此获得新预算。
                            if next.messages != request.messages {
                                attempts.retry = moc_llm::retry::RetryBudget::default();
                            } else if cause.is_capacity_error() {
                                return Err(PromptError::no_headroom(cause, sent));
                            } else if !matches!(cause, moc_llm::LlmError::Guard(_)) {
                                return Err(PromptError::model(cause, phase, sent));
                            }
                        }
                        request = next;
                    };
                    let attempt = attempts.number;
                    final_reason = if interrupted {
                        FinishReason::Cancelled
                    } else {
                        response.finish_reason.clone()
                    };
                    let discard_answer = (parallel || needs_decision)
                        && (interrupted || response.message.tool_calls().next().is_none());
                    last_message = if discard_answer {
                        Message::default()
                    } else {
                        response.message.clone()
                    };
                    if guard.violation().is_some() {
                        final_reason = guard.reason();
                        crate::service::record_model_usage(
                            &inner,
                            &params.session_id,
                            model.actual_selector(),
                            response.usage,
                            active_ms,
                            first_token_ms,
                            CallOutcome::Cancelled,
                        )
                        .await?;
                        crate::service::plugin_events::after_model_call(
                            &plugins,
                            &plugin_context,
                            &prompt_id,
                            attempt,
                            Some(&final_reason),
                            Some(response.usage),
                            first_token_ms,
                            active_ms,
                            &[],
                            Some(&final_reason.to_string()),
                        )
                        .await;
                        break 'turns;
                    }
                    let empty_interrupted = interrupted && response.message.content.is_empty();
                    // 未复核的候选答复以及尚未产生任何内容即被取消的响应不写入历史、CLM 或缓存锚点，
                    // 避免在相邻用户消息间夹入空 assistant 记录，但仍正常计费并由外层记录终态。
                    let owner = if !discard_answer && !empty_interrupted {
                        let candidate = if subagent
                            && state_snapshot.swarm.is_none()
                            && !interrupted
                            && matches!(
                                final_reason,
                                FinishReason::Stop | FinishReason::StopSequence
                            )
                            && response.message.tool_calls().next().is_none()
                            && blocked_response_notice(&response).is_none()
                        {
                            let final_allowed =
                                !can_yield || yield_reminders >= crate::agents::MAX_YIELD_REMINDERS;
                            crate::agents::delivery::candidate(
                                &inner,
                                &params.session_id,
                                false,
                                final_allowed,
                            )
                            .await?
                        } else {
                            None
                        };
                        if parallel || needs_decision {
                            super::stream::forward_deferred(
                                op,
                                &prompt_id,
                                &response_id,
                                &response,
                            );
                        }
                        // 完整响应先落库，再发通知和记用量：辅助步骤失败不能吞掉已经完整收到的模型响应。
                        // 可见思考决定展示耗时；只要消息包含任意思考块（含 Anthropic Redacted 或无摘要
                        // Responses Item），就必须保留上游 `reasoning_tokens` 供上下文精确计费。
                        let has_visible_reasoning = response.message.content.iter().any(|part| {
                            matches!(
                                part,
                                moc_llm::ContentPart::Reasoning(block)
                                    if block
                                        .display_text()
                                        .is_some_and(|text| !text.trim().is_empty())
                            )
                        });
                        let has_any_reasoning = response
                            .message
                            .content
                            .iter()
                            .any(|part| matches!(part, moc_llm::ContentPart::Reasoning(_)));
                        let reasoning_duration_ms = has_visible_reasoning
                            .then(|| {
                                reasoning_timing.into_duration_ms(crate::session::store::now_ms())
                            })
                            .flatten();
                        let reasoning_tokens = has_any_reasoning
                            .then(|| response.usage.reasoning_tokens.filter(|&tokens| tokens > 0))
                            .flatten();
                        let context_anchor =
                        (response.usage.input_tokens > 0 && !interrupted).then(|| {
                            if inputs.after_compaction {
                                let actual = response.usage.input_tokens;
                                tracing::info!(target: "moc_core::compact", session = %params.session_id,
                                    model = %model.selector, estimated = inputs.context_tokens,
                                    local = inputs.estimated_input_tokens, actual,
                                    cached = response.usage.cached_input_tokens,
                                    uncached = response.usage.cached_input_tokens.map(|n| actual.saturating_sub(n)),
                                    ttft_ms = first_token_ms, "压缩后首轮请求用量");
                            }
                            crate::session::entries::PersistedContextAnchor {
                                model: crate::config::model::request_selector(&model.selector)
                                    .to_owned(),
                                input_tokens: response.usage.input_tokens,
                                replayed_output_tokens: replayed_output_tokens_for(
                                    &model,
                                    &request,
                                    &response.message,
                                    response.usage,
                                ),
                                fixed_tokens: inputs.fixed_tokens,
                                estimated_input_tokens: inputs.estimated_input_tokens,
                            }
                        });
                        let entry = inner
                            .sessions
                            .append_response(
                                &params.session_id,
                                response.message.clone(),
                                final_reason.clone(),
                                moc_protocol::ResponseMeta {
                                    model: model.selector.clone(),
                                    block_ids: response
                                        .message
                                        .content
                                        .iter()
                                        .zip(&response.content_indices)
                                        .map(|(part, index)| match part {
                                            moc_llm::ContentPart::Text(_) => {
                                                Some(format!("{response_id}:text:{index}"))
                                            }
                                            moc_llm::ContentPart::Reasoning(_) => {
                                                Some(format!("{response_id}:reasoning:{index}"))
                                            }
                                            moc_llm::ContentPart::ToolCall(_) => {
                                                previews.block_id(*index)
                                            }
                                            _ => None,
                                        })
                                        .collect(),
                                    text_spans: text_spans.into_spans(),
                                    reasoning_duration_ms,
                                    reasoning_tokens,
                                },
                                context_anchor,
                                candidate,
                            )
                            .await?;
                        Some(Arc::<str>::from(entry.id()))
                    } else {
                        None
                    };
                    let mismatches = upstream_mismatches(&model, &request, &response);
                    if !mismatches.is_empty() {
                        op.emit(SessionUpdate::UpstreamMismatch {
                            prompt_id: prompt_id.clone(),
                            fields: mismatches.clone(),
                        });
                    }
                    if !interrupted {
                        super::degradation::check_and_notify(&inner, &params.session_id).await;
                    }
                    crate::service::record_model_usage(
                        &inner,
                        &params.session_id,
                        model.actual_selector(),
                        response.usage,
                        active_ms,
                        first_token_ms,
                        if interrupted {
                            CallOutcome::Cancelled
                        } else {
                            CallOutcome::Finished(final_reason.clone())
                        },
                    )
                    .await?;
                    crate::service::plugin_events::after_model_call(
                        &plugins,
                        &plugin_context,
                        &prompt_id,
                        attempt,
                        Some(&final_reason),
                        Some(response.usage),
                        first_token_ms,
                        active_ms,
                        &mismatches,
                        None,
                    )
                    .await;
                    crate::session::state::add_usage(&mut usage, response.usage);
                    if discard_answer {
                        previews.resolve(op, &prompt_id, &[]);
                        if interrupted {
                            break 'turns;
                        }
                        if needs_decision {
                            if missing_decisions >= 2 {
                                return Err(crate::service::invalid_params(
                                    if turbo_decision {
                                        moc_i18n::t!("core.turbo.no_decision")
                                    } else {
                                        moc_i18n::t!("core.boost.no_decision")
                                    }
                                    .into_owned(),
                                )
                                .into());
                            }
                            missing_decisions += 1;
                            let correction = Message::custom(reminder::wrap(if turbo_decision {
                                "Do not deliver an unverified answer. Use turbo to advance, respond to input, deliver or report a blocker."
                            } else {
                                "Do not answer yet. Submit the required Boost decision in its own tool call."
                            }));
                            if clm_active {
                                crate::tools::clm::append_message(
                                    &inner.sessions,
                                    &record.state,
                                    &params.session_id,
                                    &correction,
                                )
                                .await?;
                            }
                            inner
                                .sessions
                                .append_message(&params.session_id, correction, None, None)
                                .await?;
                            continue 'turns;
                        }
                        join_sidekick = true;
                        continue 'turns;
                    }
                    if !empty_interrupted
                        && engine == moc_protocol::methods::SessionEngine::ClmExperimental
                    {
                        crate::tools::clm::append_message(
                            &inner.sessions,
                            &record.state,
                            &params.session_id,
                            &response.message,
                        )
                        .await?;
                    }

                    previews.resolve(op, &prompt_id, &preview_identities);
                    let calls: Vec<_> = response.message.tool_calls().cloned().collect();
                    if calls.is_empty() || interrupted {
                        if interrupted {
                            for call in &calls {
                                persist_tool_result(
                                    &inner,
                                    &params.session_id,
                                    call.id.clone(),
                                    NOT_EXECUTED.into(),
                                    true,
                                    ToolStatus::Cancelled,
                                    0,
                                    Some(crate::session::entries::ToolRecovery::NotDispatched),
                                )
                                .await?;
                            }
                        } else if final_reason == FinishReason::Length
                            && length_continues < project_config.limits.max_length_continues
                        {
                            length_continues += 1;
                            inner
                    .sessions
                    .append_message(
                        &params.session_id,
                        Message::custom(reminder::wrap(
                            "Output hit the length limit. Continue from the cut without repeating text.",
                        )),
                        None,
                        None,
                    )
                    .await?;
                            continue 'turns;
                        } else if final_reason == FinishReason::Length {
                            tracing::warn!(session_id = %params.session_id, "模型连续输出达到长度上限");
                        }
                        if !interrupted {
                            if let Some(notice) = blocked_response_notice(&response) {
                                op.emit(SessionUpdate::GuardNotice {
                                    prompt_id: prompt_id.clone(),
                                    message: notice,
                                    terminal: true,
                                    transient: false,
                                });
                                break 'turns;
                            }
                            // 子代理必须用 `yield` 交付结果；如果只用普通文本结束回合，父代理拿到的
                            // 只是一段正文而不是交付结果。所以先提醒几次，仍然没有再退回用最后一条消息。
                            if subagent
                                && can_yield
                                && state_snapshot.swarm.is_none()
                                && yield_reminders < crate::agents::MAX_YIELD_REMINDERS
                                && !crate::agents::has_yielded(&inner, &params.session_id).await
                            {
                                yield_reminders += 1;
                                let text = format!(
                                    "Reminder {yield_reminders}/{}: call `yield` with your complete report; do not end the turn with a plain message.",
                                    crate::agents::MAX_YIELD_REMINDERS
                                );
                                inner
                                    .sessions
                                    .append_message(
                                        &params.session_id,
                                        Message::custom(reminder::wrap(&text)),
                                        None,
                                        None,
                                    )
                                    .await?;
                                continue 'turns;
                            }
                            let mut steering = runtime.steering.lock().await;
                            if !steering.messages.is_empty() {
                                continue 'turns;
                            }
                            // 收件箱里还压着投递就先别收：继续跑一轮把消息答掉。
                            // 持 steering 锁时再取 inbox 锁（锁序 steering→inbox）。
                            if !crate::agents::close_inbox_if_empty(&inner, &params.session_id)
                                .await
                            {
                                continue 'turns;
                            }
                            steering.accepting = None;
                        }
                        break 'turns;
                    }
                    let owner = owner.expect("可派发的工具调用已有 assistant 条目");
                    let calls: Vec<_> = calls
                        .into_iter()
                        .map(|call| ReplayCall {
                            owner: Arc::clone(&owner),
                            wait: None,
                            call,
                        })
                        .collect();
                    // 上游生成期间也允许切换；同一批中尚未执行的调用还会在分派时检查代次。
                    let epoch = inner.sessions.permission(&params.session_id).await?;
                    let budget = {
                        let state = record.state.lock().await;
                        let measured = super::batch_measurement(&state, &model, fixed_tokens);
                        super::tools::BatchBudget::new(
                            &project_config,
                            engine,
                            &model,
                            measured,
                            calls.len(),
                        )
                    };
                    (calls, epoch, Some(budget))
                }
            };
            let mut tool_ctx = ToolCtx {
                session_id: params.session_id.clone(),
                prompt_id: prompt_id.clone(),
                cwd: cwd.clone(),
                paths: record.paths.clone(),
                config: Arc::clone(&project_config),
                state: Arc::clone(&record.state),
                anchors: Arc::clone(&runtime.anchors),
                op: op.clone(),
                cancel: cancel.clone(),
                guard: Arc::clone(&guard),
                sessions: Arc::clone(&inner.sessions),
                core: Arc::clone(&inner),
                catalog: Arc::clone(&catalog),
                engine,
                mode,
                permission: epoch.mode,
                permission_epoch: Arc::clone(&epoch),
                allow_agents: crate::agents::roles::can_control_agents(
                    state_snapshot.session.delegation_depth,
                    state_snapshot.session.agent_preset.as_deref(),
                    &project_config,
                ),
                subagent,
                user_initiated: agent_meta.is_none()
                    && goal_meta.is_none()
                    && swarm_wake.is_none()
                    && !matches!(run, PromptRun::SwarmWake(_) | PromptRun::SwarmRetry),
                goal_round: goal_meta.clone(),
                nested: false,
                delivery: None,
                jobs: Arc::clone(&runtime.jobs),
                execution_started: Arc::default(),
                replay_dispatch: None,
                mcp: Arc::clone(&mcp),
                skills: Arc::clone(&skills),
                plugins: Arc::clone(&plugins),
                model: model.selector.clone(),
                accepts_image: model.capabilities.image,
                tool_call_id: String::new(),
                tool_owner: None,
                resume_wait: None,
                bash_attempt: if replaying {
                    crate::tools::bash::rerun::Attempt::Replay
                } else {
                    crate::tools::bash::rerun::Attempt::First
                },
                loaded_skills: Arc::clone(&runtime.loaded_skills),
                sandbox_support: inner.sandbox_support.clone(),
                sandbox_grants: grants_owner.sandbox_grants(&epoch),
                call_grants: crate::sandbox::SandboxGrants::default(),
                authorized_paths: Vec::new(),
                approval: None,
                sandbox_scratch: runtime.sandbox_scratch.clone(),
                turbo: None,
            };
            if let Some(boundary) = runtime.turbo_boundary.read().as_ref() {
                boundary.bind(&mut tool_ctx);
            }
            let batch = execute_tool_batch(&inner, &tool_ctx, &record, &calls, budget)
                .await
                .map_err(PromptError::tool)?;
            if batch.suspend_turn && !cancel.is_cancelled() {
                waiting_on_children = true;
                final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                break 'turns;
            }
            let control_end = batch.control_end;
            if !control_end && !cancel.is_cancelled() && project_config.limits.loop_detection {
                match tool_cycles.record(&batch.observations) {
                    CycleAction::Continue => {}
                    CycleAction::Redirect(detail) => {
                        op.emit(SessionUpdate::GuardNotice {
                            prompt_id: prompt_id.clone(),
                            message: moc_i18n::t!("core.err.tool_loop_redirect", detail = detail)
                                .into_owned(),
                            terminal: false,
                            transient: false,
                        });
                        cycle_redirect = Some(detail);
                    }
                    CycleAction::Stop(detail) => guard.stop(moc_llm::LoopViolation::new(
                        moc_llm::LoopChannel::Tool,
                        detail,
                    )),
                }
            }
            // 子代理 `yield` 后收件箱可能还压着投递：有消息就再跑一轮作答，
            // 后一轮的 yield 会覆盖前一份报告。
            if control_end
                && subagent
                && !cancel.is_cancelled()
                && (!runtime.steering.lock().await.messages.is_empty()
                    || !crate::agents::close_inbox_if_empty(&inner, &params.session_id).await)
            {
                continue 'turns;
            }
            if control_end || cancel.is_cancelled() {
                final_reason = if control_end {
                    FinishReason::Stop
                } else {
                    FinishReason::Cancelled
                };
                break;
            }
        }
        if guard.fusion_interrupted() {
            // 真正的上游错误由主回合收尾，不能再追加等待子代理的挂起记录。
            waiting_on_children = false;
            final_reason = FinishReason::Cancelled;
        }
        if waiting_on_children {
            let reason = inner
                .hibernate_reason(&params.session_id)
                .unwrap_or(moc_protocol::methods::SuspendReasonKind::WaitingOnChildren);
            if !subagent && reason == moc_protocol::methods::SuspendReasonKind::WaitingOnChildren {
                op.emit(SessionUpdate::GuardNotice {
                    prompt_id: prompt_id.clone(),
                    message: t!("core.err.suspended_wait_notice").into_owned(),
                    terminal: true,
                    transient: false,
                });
            } else if subagent {
                last_message = Message::assistant_text("Waiting for suspended child subagents");
            }
            suspend_meta = Some(crate::service::SuspendExecutionMeta {
                reason,
                detail: None,
                rate_key: model.rate_key(),
                retry_after: None,
                max_attempts: model.llm.retry.max_attempts,
                max_backoff_secs: model.llm.retry.max_backoff_secs,
                max_concurrency: model.recovery_limit(),
                auto_resume_window_secs: project_config.agents.auto_resume_window_secs,
            });
        }

        // 停机或会话树休眠触发的取消按可恢复挂起保存，用户手动终止仍记为 Cancelled。
        if final_reason == FinishReason::Cancelled
            && guard.violation().is_none()
            && let Some(hibernate_reason) = inner.hibernate_reason(&params.session_id)
        {
            final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
            suspend_meta = Some(crate::service::SuspendExecutionMeta {
                reason: hibernate_reason,
                detail: None,
                rate_key: model.rate_key(),
                retry_after: None,
                max_attempts: model.llm.retry.max_attempts,
                max_backoff_secs: model.llm.retry.max_backoff_secs,
                max_concurrency: model.recovery_limit(),
                auto_resume_window_secs: project_config.agents.auto_resume_window_secs,
            });
        }

        if super::is_suspended_reason(Some(&final_reason)) {
            let meta = suspend_meta.unwrap_or_else(|| crate::service::SuspendExecutionMeta {
                reason: inner
                    .hibernate_reason(&params.session_id)
                    .unwrap_or(moc_protocol::methods::SuspendReasonKind::TransientUpstream),
                detail: None,
                rate_key: model.rate_key(),
                retry_after: None,
                max_attempts: model.llm.retry.max_attempts,
                max_backoff_secs: model.llm.retry.max_backoff_secs,
                max_concurrency: model.recovery_limit(),
                auto_resume_window_secs: project_config.agents.auto_resume_window_secs,
            });
            *runtime.pending_suspend.lock() = Some(meta.clone());
            inner
                .sessions
                .append(
                    &params.session_id,
                    crate::session::entries::EntryPayload::SessionSuspend {
                        reason: meta.reason,
                        detail: meta.detail,
                        terminated_jobs: Vec::new(),
                    },
                )
                .await?;
        }

        Ok(PromptResult {
            session_id: params.session_id,
            prompt_id,
            message: last_message,
            finish_reason: final_reason,
            usage,
        })
    })
}

/// 统计本次请求中携带的图片总数（含历史用户图片与工具结果图片），用于空响应诊断。
pub(crate) fn count_request_images(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| message.content.has_images())
        .map(|message| {
            message.content.with_parts(|parts| {
                parts
                    .iter()
                    .map(|part| match part {
                        moc_llm::ContentPart::Image { .. } => 1,
                        moc_llm::ContentPart::ToolResult(result) => result.images.len(),
                        _ => 0,
                    })
                    .sum::<usize>()
            })
        })
        .sum()
}

/// 检测上游返回 HTTP 200 但无任何实质输出的异常空响应，构造可重试的流错误。
///
/// 明确的策略拒绝（`Refusal` / `ContentFilter`）、本地取消/守卫以及因思考占满上限触发的
/// `Length` 续写不视为静默空响应，由各自路径显式处理。
pub(crate) fn empty_response_error(
    response: &moc_llm::ChatResponse,
    model: &str,
    request_images: usize,
) -> Option<moc_llm::LlmError> {
    if has_visible_output(&response.message) {
        return None;
    }
    if matches!(
        response.finish_reason,
        FinishReason::Refusal
            | FinishReason::ContentFilter
            | FinishReason::Cancelled
            | FinishReason::Interrupted
            | FinishReason::LoopDetected
            | FinishReason::MaxTurns
            | FinishReason::PauseTurn
    ) {
        return None;
    }
    if response.finish_reason == FinishReason::Length && has_visible_reasoning(&response.message) {
        return None;
    }
    let mut lines = Vec::with_capacity(4);
    lines.push(
        t!(
            "core.err.empty_response",
            reason = response.finish_reason.to_string()
        )
        .into_owned(),
    );
    if let Some(detail) = response
        .finish_detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(t!("core.err.empty_response_detail", detail = detail).into_owned());
    }
    let reasoning = response
        .usage
        .reasoning_tokens
        .filter(|&tokens| tokens > 0)
        .map(|tokens| t!("core.err.empty_response_stats_reasoning", tokens = tokens).into_owned())
        .unwrap_or_default();
    let images = if request_images > 0 {
        t!(
            "core.err.empty_response_stats_images",
            count = request_images
        )
        .into_owned()
    } else {
        String::new()
    };
    lines.push(
        t!(
            "core.err.empty_response_stats",
            model = model,
            input = response.usage.input_tokens,
            output = response.usage.output_tokens,
            reasoning = reasoning,
            images = images,
        )
        .into_owned(),
    );
    let hint = if request_images > 0 {
        t!("core.err.empty_response_hint_images")
    } else {
        t!("core.err.empty_response_hint")
    };
    lines.push(hint.into_owned());
    Some(moc_llm::LlmError::Stream(lines.join("\n")))
}

/// 明确的模型拒绝或内容安全拦截且无可见回复时，生成面向用户的终态错误通知。
pub(crate) fn blocked_response_notice(response: &moc_llm::ChatResponse) -> Option<String> {
    if has_visible_output(&response.message) {
        return None;
    }
    let detail = response
        .finish_detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|detail| t!("core.err.blocked_response_detail", detail = detail).into_owned())
        .unwrap_or_default();
    match response.finish_reason {
        FinishReason::Refusal => {
            Some(t!("core.err.blocked_response_refusal", detail = detail).into_owned())
        }
        FinishReason::ContentFilter => {
            Some(t!("core.err.blocked_response_filter", detail = detail).into_owned())
        }
        _ => None,
    }
}

async fn try_strip_old_reasoning(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    record: &Arc<crate::session::SessionRecord>,
    session_id: &str,
    prompt_id: &str,
) -> Result<bool, RpcError> {
    let can_strip = {
        let state = record.state.lock().await;
        compact::replay::has_unstripped_reasoning(&state)
    };
    if !can_strip {
        return Ok(false);
    }
    inner
        .sessions
        .append(
            session_id,
            crate::session::entries::EntryPayload::ReasoningBoundary,
        )
        .await
        .map_err(to_rpc)?;
    op.emit(SessionUpdate::GuardNotice {
        prompt_id: prompt_id.to_owned(),
        message: moc_i18n::t!("core.err.thinking_sig_stripped").into_owned(),
        terminal: false,
        transient: false,
    });
    Ok(true)
}

/// 计算本轮输出中下一轮仍会被回传进输入的 token 数。
///
/// 当上游单独上报了 `reasoning_tokens`，但本协议/配置不会回传思考块（例如 `ReasoningEcho::Never`、
/// 不带工具的 Chat Completions、或模型仅在服务端消耗推理 token 却未返回任何可重放思考块）时，
/// 从锚点投影中扣除这部分不回传的思考 token，避免高估下一轮上下文占用。
fn replayed_output_tokens_for(
    model: &crate::ResolvedModel,
    request: &moc_llm::ChatRequest,
    message: &moc_llm::Message,
    usage: moc_llm::Usage,
) -> u64 {
    let Some(reasoning) = usage.reasoning_tokens.filter(|&n| n > 0) else {
        return usage.output_tokens;
    };
    if replays_reasoning(model, request, message) {
        usage.output_tokens
    } else {
        usage.output_tokens.saturating_sub(reasoning)
    }
}

fn replays_reasoning(
    model: &crate::ResolvedModel,
    request: &moc_llm::ChatRequest,
    message: &Message,
) -> bool {
    let echoes_reasoning = match request.options.echo_reasoning {
        moc_llm::ReasoningEcho::Always => true,
        moc_llm::ReasoningEcho::Never => false,
        moc_llm::ReasoningEcho::Protocol => match model.llm.protocol {
            moc_llm::Protocol::OpenAiChat => !request.tools.is_empty(),
            moc_llm::Protocol::OpenAiResponses
            | moc_llm::Protocol::AnthropicMessages
            | moc_llm::Protocol::GeminiGenerateContent => true,
        },
    };
    echoes_reasoning
        && message.content.with_parts(|parts| {
            parts.iter().any(|part| {
                matches!(
                    (model.llm.protocol, part),
                    (
                        moc_llm::Protocol::OpenAiChat,
                        moc_llm::ContentPart::Reasoning(moc_llm::ReasoningBlock::Text { .. }),
                    ) | (
                        moc_llm::Protocol::AnthropicMessages,
                        moc_llm::ContentPart::Reasoning(
                            moc_llm::ReasoningBlock::Text { .. }
                                | moc_llm::ReasoningBlock::Redacted { .. },
                        ),
                    ) | (
                        moc_llm::Protocol::OpenAiResponses,
                        moc_llm::ContentPart::Reasoning(moc_llm::ReasoningBlock::Item(_)),
                    ) | (
                        moc_llm::Protocol::GeminiGenerateContent,
                        moc_llm::ContentPart::Reasoning(
                            moc_llm::ReasoningBlock::Text { .. }
                                | moc_llm::ReasoningBlock::ThoughtSignature { .. },
                        ),
                    )
                )
            })
        })
}
