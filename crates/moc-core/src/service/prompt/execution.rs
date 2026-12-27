use super::FINISH_SUSPENDED;
use super::MAX_THINKING_REDIRECTS;
use super::PromptRun;
use super::ReplayCall;
use super::RequestWarning;
use super::failure::PromptError;
use super::flush_reminders;
use super::guard::CycleAction;
use super::guard::ToolCycles;
use super::input;
use super::reminders;
use super::request::CacheAnchors;
use super::request::build_request;
use super::request::upstream_mismatches;
use super::retry::has_visible_output;
use super::retry::has_visible_reasoning;
use super::stream::DeltaBatcher;
use super::tools::NOT_EXECUTED;
use super::tools::execute_tool_batch;
use super::tools::persist_tool_result;
use super::turn_inputs;
use super::warnings::emit_fatal;
use super::warnings::emit_request_retry;
use crate::agents::sidekick::collection;
use crate::compact;
use crate::compact::replay::model_messages;
use crate::service::CoreInner;
use crate::service::flush_plugin_notices;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::service::{CallOutcome, CallPhase};
use crate::session::entries::FailurePhase;
use crate::session::store::now_ms;
use crate::system_prompt::build;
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
use std::time::Instant;

pub(super) fn run_prompt_locked<'a>(
    inner: Arc<CoreInner>,
    op: &'a OperationContext,
    mut params: moc_protocol::methods::PromptParams,
    record: Arc<crate::session::SessionRecord>,
    run: PromptRun,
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
    } = input::prepare(&inner, op, &mut params, &record, &run).await?;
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
    let responses_turn = moc_llm::ResponsesTurn::default();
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
    let mut mcp = if reviewing {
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
    let mcp_snapshot = mcp.snapshot().await;
    // 加载期失败的插件只有在宿主建好后才有通知：先把积压送达模型与前端。
    flush_plugin_notices(&plugins, &record.state, &inner, &params.session_id).await;
    let mut plugin_tools = crate::service::plugin_tools_of(&plugins);
    if let Some(turn) = codex {
        turn.register(&mut plugin_tools);
    }
    let subagent = state_snapshot.session.is_subagent();
    let partner = crate::agents::roles::is_sidekick(state_snapshot.session.agent_preset.as_deref());
    let grants_owner = if partner && let Some(parent) = &state_snapshot.session.parent_session_id {
        inner.runtime(parent).await
    } else {
        Arc::clone(&runtime)
    };
    let effective_caps = inner
        .effective_session_capabilities(&params.session_id, &op.capabilities)
        .await;
    let mut skill_flags = inner.builtin_skill_flags_for_caps(&effective_caps, subagent);
    skill_flags.swarm = state_snapshot.swarm;
    let tool_scope = crate::tools::ToolScope::for_metadata(
        &state_snapshot,
        &project_config,
        crate::agents::roles::descriptions_for(
            &inner,
            &project_config,
            &plugins,
            state_snapshot.session.agent_preset.as_deref(),
        ),
    );
    let catalog = Arc::new(
        inner
            .tools
            .catalog(
                &mcp_snapshot,
                Arc::clone(&mcp),
                plugin_tools.clone(),
                tool_scope.clone(),
            )
            .map_err(|error| crate::CoreError::Tool(error.to_string()))?,
    );
    let skills = if reviewing {
        Arc::new(crate::skills::SkillIndex::empty())
    } else {
        inner.prompt_skills(&project, skill_flags).await?
    };
    let ask_supported =
        inner.ask_available_for_caps(&effective_caps, state_snapshot.session.autonomy);
    let tools_available = inner.tools.definitions(
        engine,
        ask_supported,
        &project_config,
        tool_scope,
        &plugin_tools,
    );
    let mut last_message = Message::default();
    // 只在 break 前赋值；循环没有别的出口，所以不需要初值。
    let mut final_reason: FinishReason;
    let mut usage = Usage::default();
    let mut length_continues = 0usize;
    let mut yield_reminders = 0usize;
    let mut stream_overflows = 0usize;
    let mut stream_signature_recoveries = 0usize;
    let mut persistent_deadline = None;
    let mut retry_budget = moc_llm::retry::RetryBudget::default();
    let mut cycle_redirect = None;
    // 思维链重复时先纠偏再重试；只有反复命中才按循环终止。
    let mut thinking_redirect = None;
    let mut thinking_redirects = 0usize;
    let summary = catalog.summary();
    // 声明与工具表用同一份快照渲染，保证提示里的签名和实际可调用的集合一致。
    // 只有内置签名进系统提示；MCP 索引随服务器刷新，走下面的尾部提醒。
    let tool_declarations = crate::tools::declarations::render_signatures(
        &catalog,
        engine,
        ask_supported,
        &project_config,
    )
    .unwrap_or_default();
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
    let subagent_prompt = crate::agents::subagent_prompt(&inner, &params.session_id).await;
    let plugin_prompt = plugins.prompt_text(&plugin_context).await;
    let web_render = inner.effective_web_render_options(&effective_caps, subagent);
    let system = build(
        &project_config,
        &model,
        &cwd,
        &context_files.files,
        &skills,
        &summary,
        &tool_declarations,
        &plugin_prompt,
        subagent_prompt.as_ref().map(|prompt| prompt.block.as_str()),
        &effective_caps.frontend,
        web_render,
    );
    // 代理列表随兄弟代理的状态变化，放在尾部提醒里，免得每次变化都让系统前缀缓存失效。
    let roster = subagent_prompt.map(|prompt| prompt.roster);
    // 系统提示与工具定义在整次提示运行内不变，在锁外预计算一次固定 token 开销。
    let fixed_tokens = {
        let counter = compact::TokenCounter::for_model(&model);
        counter
            .messages_tokens(&system.messages)
            .saturating_add(counter.tools_tokens(&tools_available))
    };

    let mut is_first_turn = true;
    // 已发起过的模型请求轮数；`max_turns` 在发起下一轮前截断，默认 `None` 不限制。
    // 同一轮内的重试与溢出重发不算新一轮；重放 `/retry` 剪掉的批次不占轮次。
    let mut model_turns = 0u32;
    let mut suspend_meta: Option<crate::service::SuspendExecutionMeta> = None;
    // 恢复只续等已派发的工作；平时先允许 Lead 并行，准备收尾才强制等齐。
    let fusion = model.fusion.as_ref().filter(|_| {
        !subagent && state_snapshot.swarm.is_none() && mode == crate::service::mode::Mode::Default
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
    'turns: loop {
        if cancel.is_cancelled() {
            final_reason = FinishReason::Cancelled;
            break 'turns;
        }
        let (calls, epoch) = match replay_calls.take() {
            // MCP、插件和代理恢复都准备好后再移除占位，启动中断仍可按原证据重试。
            Some(tail) => {
                let epoch = inner.sessions.permission(&params.session_id).await?;
                (tail.commit(&inner, &params.session_id).await?, epoch)
            }
            None => {
                let mut parallel = false;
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
                // 本地提醒只在首轮注入；同一提示内因 continue 进入的轮次不算首轮。
                let first_turn = std::mem::take(&mut is_first_turn);
                for entry in
                    super::super::management::drain_steering(&inner, &params.session_id, false)
                        .await?
                {
                    op.emit(SessionUpdate::SteeringApplied {
                        id: entry.id,
                        text: entry.text,
                        entry_id: Some(entry.entry_id),
                    });
                }
                crate::agents::drain_inbox(&inner, op, &params.session_id, false).await?;
                if !reviewing && let Ok(latest_mcp) = inner.project_mcp(&cwd).await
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
                    tools_available: &tools_available,
                    catalog: &catalog,
                    engine,
                    mode,
                    permission,
                    roster: &roster,
                    mcp_index: &mcp_index,
                    mcp_state: &mcp_state,
                    cycle_redirect: cycle_redirect.take(),
                    thinking_redirect: thinking_redirect.take(),
                    codex: codex.filter(|_| !clm_active),
                    first_turn,
                })
                .await?;
                let mut inputs = {
                    let state = record.state.lock().await;
                    turn_inputs(&state, &system.messages, &model, fixed_tokens)
                };
                let mut context_tokens = inputs.context_tokens;
                let skeleton = compact::sample::PromptSkeleton {
                    system: &system.messages,
                    static_prefix: &system.static_prefix,
                    tools: &tools_available,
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
                    context_tokens,
                    skeleton,
                    &op.cancel,
                )
                .await;
                if compact::auto_threshold_enabled(&project_config, engine)
                    && (first_turn || project_config.compaction.mid_prompt)
                    && context_tokens > compact::threshold(&project_config, model.context_window)
                {
                    match compact::compact_turn(
                        &sampler,
                        op,
                        compact::CompactReason::Threshold,
                        Some(&inputs.messages),
                        context_tokens,
                        inputs.fixed_tokens,
                    )
                    .await
                    {
                        Ok(report) => {
                            super::degradation::check_and_notify(&inner, &params.session_id).await;
                            if !report.created_headroom {
                                tracing::warn!(
                                    session_id = %params.session_id,
                                    tokens_after = report.result.tokens_after,
                                    recovery_band = compact::recovery_band(&project_config, model.context_window),
                                    "压缩没有腾出足够的上下文空间，停止自动续写，避免反复压缩"
                                );
                            }
                            if !report.created_headroom || !project_config.compaction.auto_continue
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
                            inputs = {
                                let state = record.state.lock().await;
                                turn_inputs(&state, &system.messages, &model, fixed_tokens)
                            };
                            context_tokens = inputs.context_tokens;
                        }
                        Err(error) => {
                            tracing::warn!(session_id = %params.session_id, %error, "自动上下文压缩失败，继续请求")
                        }
                    }
                }
                let make_request = |mut messages: Vec<Message>| {
                    // CLM 用整块实时上下文替代历史消息，时钟仍须直接送达。
                    if let Some(turn) = codex.filter(|_| clm_active) {
                        messages.push(Message::custom(format!(
                            "{} {}",
                            turn.instructions(),
                            turn.time()
                        )));
                    }
                    build_request(
                        &model,
                        &project_config,
                        messages,
                        tools_available.clone(),
                        &params.session_id,
                        CacheAnchors {
                            instruction_static: &system.static_prefix,
                            trailing_reminders: usize::from(clm_active && codex.is_some()),
                        },
                    )
                };
                let mut request = make_request(std::mem::take(&mut inputs.messages));
                let mut overflow_attempts = 0;
                let mut signature_recoveries = 0usize;
                // 请求耗时过长只发一条警告，生成阶段不设硬性时限。
                let request_warning =
                    RequestWarning::spawn(op, &prompt_id, project_config.limits.request_warn_secs);
                // 首 token 等待：从发出请求到收到第一个内容增量；每次重试都重新计时。
                let mut first_token_ms: Option<u64>;
                let mut attempt = 0u32;
                let priority = if !subagent {
                    crate::concurrency::RequestPriority::Interactive
                } else if model_turns >= 4 {
                    crate::concurrency::RequestPriority::Finishing
                } else {
                    crate::concurrency::RequestPriority::Subagent
                };
                // 蜂群角色不能静默换供应商。不可退避自愈的拒绝也保留现场，等用户修正配置后恢复。
                let suspend_member = |error: &moc_llm::LlmError| {
                    subagent
                        && !partner
                        && (error.is_transient_upstream()
                            || (state_snapshot.swarm.is_some() && error.is_quota_or_auth()))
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
                let mut prepared = None;
                let mut notified_before_call = false;
                let (mut stream, mut request_permit, request_started, mut observation) = loop {
                    let mut pending_overflow: Option<(moc_llm::LlmError, Option<u32>)> = None;
                    if prepared.is_none() {
                        match tokio::select! {
                            _ = cancel.cancelled() => {
                                final_reason = FinishReason::Cancelled;
                                break 'turns;
                            }
                            result = inner.client.prepare_stream(&model.llm, &request) => result,
                        } {
                            Ok(ready) => prepared = Some(ready),
                            Err(error) if overflow_attempts < 2 && error.is_capacity_error() => {
                                pending_overflow = Some((error, None));
                            }
                            Err(error) => {
                                return Err(PromptError::model(
                                    error,
                                    FailurePhase::Preparation,
                                    None,
                                ));
                            }
                        }
                    }
                    if pending_overflow.is_none() {
                        if !notified_before_call {
                            attempt += 1;
                            notified_before_call = true;
                            crate::service::plugin_events::before_model_call(
                                &plugins,
                                &plugin_context,
                                &prompt_id,
                                attempt,
                                &model.provider_id,
                                &model.selector,
                                Some(model.thinking_level.as_str()),
                                request.messages.len(),
                                request.tools.len(),
                                context_tokens,
                                model.max_output_tokens,
                            )
                            .await;
                        }
                        // 在申请供应商许可期间不消耗重试预算；退避等待前会释放许可，避免阻塞其它就绪请求。
                        let mut notified_provider_wait = false;
                        let permit_res = inner
                            .provider_permit_with_notice(
                                &model,
                                priority,
                                context_tokens,
                                &cancel,
                                |wait| {
                                    let scope = if model.rate_scope == crate::concurrency::RateScope::Provider {
                                        &model.provider_id
                                    } else {
                                        &model.id
                                    };
                                    let live_wait = match wait {
                                        crate::concurrency::GateWait::Cooldown(remaining)
                                            if remaining >= std::time::Duration::from_millis(200) =>
                                        {
                                            let wait_ms =
                                                u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
                                            Some(moc_protocol::methods::LiveProviderWait {
                                                provider: model.provider_id.clone(),
                                                kind: moc_protocol::methods::ProviderWaitKind::Cooldown,
                                                wait_ms: Some(wait_ms),
                                                in_flight: None,
                                                limit: None,
                                                message: t!(
                                                    "core.err.provider_cooldown_wait",
                                                    secs = format!("{:.1}", remaining.as_secs_f64()),
                                                    provider = scope
                                                )
                                                .into_owned(),
                                                at_ms: now_ms(),
                                            })
                                        }
                                        crate::concurrency::GateWait::Cooldown(_) => None,
                                        crate::concurrency::GateWait::Concurrency {
                                            in_flight,
                                            limit,
                                            probing,
                                            model_limited,
                                        } => {
                                            let in_flight_u32 =
                                                u32::try_from(in_flight).unwrap_or(u32::MAX);
                                            let limit_u32 = u32::try_from(limit).unwrap_or(u32::MAX);
                                            let message = if probing {
                                                t!(
                                                    "core.err.provider_probing_wait",
                                                    provider = scope
                                                )
                                                .into_owned()
                                            } else {
                                                t!(
                                                    "core.err.provider_concurrency_wait",
                                                    provider = if model_limited { &model.id } else { &model.provider_id },
                                                    in_flight = in_flight_u32,
                                                    limit = limit_u32
                                                )
                                                .into_owned()
                                            };
                                            Some(moc_protocol::methods::LiveProviderWait {
                                                provider: model.provider_id.clone(),
                                                kind: if probing {
                                                    moc_protocol::methods::ProviderWaitKind::Probing
                                                } else {
                                                    moc_protocol::methods::ProviderWaitKind::Concurrency
                                                },
                                                wait_ms: None,
                                                in_flight: Some(in_flight_u32),
                                                limit: Some(limit_u32),
                                                message,
                                                at_ms: now_ms(),
                                            })
                                        }
                                    };
                                    if let Some(wait) = live_wait {
                                        notified_provider_wait = true;
                                        op.emit(SessionUpdate::ProviderWaiting {
                                            prompt_id: prompt_id.clone(),
                                            wait: Some(wait),
                                        });
                                    }
                                },
                            )
                            .await;
                        if notified_provider_wait {
                            op.emit(SessionUpdate::ProviderWaiting {
                                prompt_id: prompt_id.clone(),
                                wait: None,
                            });
                        }
                        let mut permit = match permit_res {
                            Ok(permit) => Some(permit),
                            Err(crate::CoreError::Cancelled) => {
                                final_reason = FinishReason::Cancelled;
                                break 'turns;
                            }
                            Err(error) => return Err(error.into()),
                        };
                        if codex.is_some_and(|turn| turn.expired()) {
                            let message = moc_i18n::t!("llm.err.persistent_expired").into_owned();
                            return Err(PromptError::model(
                                moc_llm::LlmError::Persistent(message),
                                FailurePhase::Preparation,
                                None,
                            ));
                        }
                        let request_started = Instant::now();
                        first_token_ms = None;
                        retry_budget.begin_attempt();
                        let mut observation = inner.observe_call(
                            &params.session_id,
                            CallPhase::Prompt,
                            request.max_output_tokens,
                            request_started,
                        );
                        let prepared_ref = prepared.as_ref().expect("请求体已准备");
                        let streamed = tokio::select! {
                            _ = cancel.cancelled() => {
                                drop(permit);
                                crate::service::record_model_usage(
                                    &inner, &params.session_id, model.actual_selector(), Usage::default(),
                                    request_started.elapsed().as_millis() as u64, None, CallOutcome::Cancelled,
                                ).await?;
                                final_reason = FinishReason::Cancelled;
                                break 'turns;
                            }
                            result = inner.client.stream_once_in_turn(
                                &model.llm, &request, prepared_ref, &responses_turn,
                            ) => result,
                        };
                        if let Err(error) = &streamed {
                            if let Some(observation) = &mut observation {
                                observation.failed(error);
                            }
                            drop(observation.take());
                            if let Some(p) = permit.as_mut() {
                                p.report_llm_error(error, &model.llm.retry);
                            }
                            // 错误恢复或退避等待可能耗时较长或再次请求同一供应商，必须先归还名额。
                            permit.take();
                            crate::service::record_model_usage(
                                &inner,
                                &params.session_id,
                                model.actual_selector(),
                                Usage::default(),
                                request_started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                                None,
                                CallOutcome::Failed,
                            )
                            .await?;
                        }
                        match streamed {
                            Ok(stream) => break (stream, permit, request_started, observation),
                            Err(moc_llm::LlmError::Guard(violation)) => {
                                guard.stop(violation);
                                final_reason = guard.reason();
                                crate::service::plugin_events::after_model_call(
                                    &plugins,
                                    &plugin_context,
                                    &prompt_id,
                                    attempt,
                                    Some(&final_reason),
                                    None,
                                    None,
                                    u64::try_from(request_started.elapsed().as_millis())
                                        .unwrap_or(u64::MAX),
                                    &[],
                                    Some(&final_reason.to_string()),
                                )
                                .await;
                                break 'turns;
                            }
                            Err(error) if overflow_attempts < 2 && error.is_capacity_error() => {
                                pending_overflow = Some((error, Some(retry_budget.attempts())));
                            }
                            Err(error) => {
                                if signature_recoveries < 1
                                    && error.api_error().is_some_and(|api| {
                                        api.kind == moc_llm::ApiErrorKind::ThinkingSignatureInvalid
                                    })
                                    && try_strip_old_reasoning(
                                        &inner,
                                        op,
                                        &record,
                                        &params.session_id,
                                        &prompt_id,
                                    )
                                    .await?
                                {
                                    signature_recoveries += 1;
                                    inputs = {
                                        let state = record.state.lock().await;
                                        turn_inputs(&state, &system.messages, &model, fixed_tokens)
                                    };
                                    context_tokens = inputs.context_tokens;
                                    request = make_request(std::mem::take(&mut inputs.messages));
                                    prepared = None;
                                    retry_budget = moc_llm::retry::RetryBudget::default();
                                    notified_before_call = false;
                                    continue;
                                }
                                let summary = error.retry_summary();
                                match retry_budget.next_delay(&model.llm.retry, error) {
                                    Ok(delay) => {
                                        let next_attempt = retry_budget.attempts() + 1;
                                        let max = model.llm.retry.max_attempts;
                                        tracing::warn!(
                                            attempt = retry_budget.attempts(),
                                            delay_ms = delay.as_millis() as u64,
                                            summary = %summary,
                                            "模型请求失败，释放并发名额后按退避策略重试"
                                        );
                                        emit_request_retry(
                                            op,
                                            &prompt_id,
                                            next_attempt,
                                            max,
                                            delay,
                                            &summary,
                                        );
                                        tokio::select! {
                                            _ = cancel.cancelled() => {
                                                final_reason = FinishReason::Cancelled;
                                                break 'turns;
                                            }
                                            _ = tokio::time::sleep(delay) => {}
                                        }
                                        continue;
                                    }
                                    Err(error) => {
                                        crate::service::plugin_events::after_model_call(
                                            &plugins,
                                            &plugin_context,
                                            &prompt_id,
                                            attempt,
                                            None,
                                            None,
                                            first_token_ms,
                                            u64::try_from(request_started.elapsed().as_millis())
                                                .unwrap_or(u64::MAX),
                                            &[],
                                            Some(&error.to_string()),
                                        )
                                        .await;
                                        if suspend_member(&error) {
                                            emit_fatal(op, &prompt_id, &error.to_string());
                                            last_message = Message::assistant_text(error.summary());
                                            suspend_meta = Some(make_suspend_meta(&error));
                                            final_reason =
                                                FinishReason::Other(FINISH_SUSPENDED.into());
                                            break 'turns;
                                        }
                                        if subagent && !partner && error.is_quota_or_auth() {
                                            let mut meta = make_suspend_meta(&error);
                                            meta.reason =
                                                moc_protocol::methods::SuspendReasonKind::Escalated;
                                            *inner
                                                .runtime(&params.session_id)
                                                .await
                                                .pending_suspend
                                                .lock() = Some(meta);
                                        }
                                        return Err(PromptError::model(
                                            error,
                                            FailurePhase::Request,
                                            Some(retry_budget.attempts()),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    if let Some((error, attempts)) = pending_overflow {
                        overflow_attempts += 1;
                        match compact::compact_turn(
                            &sampler,
                            op,
                            compact::CompactReason::Overflow,
                            Some(&request.messages),
                            context_tokens,
                            inputs.fixed_tokens,
                        )
                        .await
                        {
                            Ok(report) if report.created_headroom => {
                                super::degradation::check_and_notify(&inner, &params.session_id)
                                    .await;
                            }
                            Ok(_) => {
                                let message = format!(
                                    "{error}; overflow recovery did not create enough context space"
                                );
                                let mut failure =
                                    PromptError::model(error, FailurePhase::Compaction, attempts);
                                failure.rpc.message = message;
                                return Err(failure);
                            }
                            Err(crate::CoreError::Llm(error))
                                if suspend_member(&error) && !cancel.is_cancelled() =>
                            {
                                emit_fatal(op, &prompt_id, &error.to_string());
                                last_message = Message::assistant_text(error.summary());
                                suspend_meta = Some(make_suspend_meta(&error));
                                final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                break 'turns;
                            }
                            Err(compact_error) => {
                                if cancel.is_cancelled() {
                                    final_reason = FinishReason::Cancelled;
                                    break 'turns;
                                }
                                let message =
                                    format!("{error}; overflow recovery failed: {compact_error}");
                                let mut failure = PromptError::compaction(compact_error);
                                failure.rpc = RpcError::new(
                                    moc_protocol::RpcErrorCode::InternalError.code(),
                                    message,
                                );
                                return Err(failure);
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
                        inputs = {
                            let state = record.state.lock().await;
                            turn_inputs(&state, &system.messages, &model, fixed_tokens)
                        };
                        context_tokens = inputs.context_tokens;
                        request = make_request(std::mem::take(&mut inputs.messages));
                        prepared = None;
                        retry_budget = moc_llm::retry::RetryBudget::default();
                        notified_before_call = false;
                    }
                };
                let request_images = count_request_images(&request.messages);
                // HTTP 流已建立并完成 prime，立即释放序列化请求体与完整消息列表，避免流式期间持有双份历史。
                drop(prepared);
                request.messages.clear();
                request.messages.shrink_to_fit();
                op.emit(SessionUpdate::GenerationStarted {
                    prompt_id: prompt_id.clone(),
                });
                // 每次生成（含重试）都有独立身份，流式块与持久化内容使用同一组 ID。
                let response_id = crate::ids::entry_id();
                let mut interrupted = false;
                let mut previews = super::preview::Previews::default();
                let mut preview_identities = Vec::new();
                let mut text_spans = super::stream::TextSpans::default();
                let mut reasoning_timing = super::stream::ReasoningTiming::default();
                let mut delta_batcher = DeltaBatcher::default();
                let response: Result<_, (StreamRecovery, Usage)> = loop {
                    let delta_sleep = async {
                        match delta_batcher.deadline() {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    };
                    let preview_sleep = async {
                        match previews.deadline() {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            delta_batcher.flush(op, &prompt_id, &response_id);
                            interrupted = true;
                            break Ok(if guard.violation().is_some() { stream.discard(guard.reason()) } else { stream.interrupt() });
                        }
                        _ = delta_sleep => {
                            delta_batcher.flush(op, &prompt_id, &response_id);
                        }
                        _ = preview_sleep => {
                            delta_batcher.flush(op, &prompt_id, &response_id);
                            previews.flush_due(op, &prompt_id);
                        }
                        event = stream.next_event() => {
                            if guard.violation().is_some() {
                                delta_batcher.flush(op, &prompt_id, &response_id);
                                interrupted = true;
                                break Ok(stream.discard(guard.reason()));
                            }
                            match event {
                                Some(Ok(event)) => {
                                    if first_token_ms.is_none() && event.starts_output() {
                                        first_token_ms = Some(
                                            request_started.elapsed().as_millis().min(u64::MAX as u128)
                                                as u64,
                                        );
                                        if let Some(observation) = &mut observation {
                                            observation.call.ttft_ms = first_token_ms;
                                        }
                                        if let Some(p) = request_permit.as_mut() {
                                            p.report_success();
                                        }
                                    }
                                    let now = crate::session::store::now_ms();
                                    text_spans.observe(&event, now);
                                    reasoning_timing.observe(&event, now);
                                    if previews.apply(&event) && previews.has_dirty() {
                                        delta_batcher.flush(op, &prompt_id, &response_id);
                                        previews.flush(op, &prompt_id);
                                    }
                                    if model.thinking_level == crate::ThinkingLevel::Persistent
                                        && codex.is_none()
                                        && let moc_llm::StreamEvent::ReasoningItem { item, .. } = &event
                                        && let Some(deadline) = moc_llm::ReasoningItem::deadline(item)
                                        && persistent_deadline.as_deref() != Some(deadline)
                                    {
                                        delta_batcher.flush(op, &prompt_id, &response_id);
                                        persistent_deadline = Some(deadline.to_owned());
                                        op.emit(SessionUpdate::PersistentDeadline {
                                            prompt_id: prompt_id.clone(),
                                            deadline: deadline.to_owned(),
                                            local: false,
                                        });
                                    }
                                    if matches!(event, moc_llm::StreamEvent::Usage(_))
                                        && let Some(observation) = &mut observation
                                    {
                                        observation.call.usage = Some(stream.usage());
                                    }
                                    // 直到整轮结束才能区分并行工具调用与抢先给出的最终答复。
                                    if !parallel || matches!(event, moc_llm::StreamEvent::Usage(_)) {
                                        delta_batcher.push(op, &prompt_id, &response_id, event);
                                    }
                                }
                                Some(Err(moc_llm::LlmError::Guard(violation)))
                                    if violation.kind == moc_llm::LoopChannel::Reasoning
                                        && thinking_redirects < MAX_THINKING_REDIRECTS =>
                                {
                                    // 重复的思维链不会自己停下来：丢弃这次流、写一条纠偏提醒，
                                    // 然后重新请求。提醒落库后模型在新的请求里就能看到它。
                                    delta_batcher.clear();
                                    thinking_redirects += 1;
                                    thinking_redirect = Some(violation.detail);
                                    break Err((StreamRecovery::Redirect, stream.discard(FinishReason::Cancelled).usage));
                                }
                                Some(Err(moc_llm::LlmError::Guard(violation))) => {
                                    delta_batcher.flush(op, &prompt_id, &response_id);
                                    guard.stop(violation);
                                    interrupted = true;
                                    break Ok(stream.discard(guard.reason()));
                                }
                                Some(Err(error)) if error.is_capacity_error()
                                    && project_config.compaction.enabled && stream_overflows < 2 => {
                                    delta_batcher.clear();
                                    break Err((StreamRecovery::Overflow, stream.discard(FinishReason::Cancelled).usage));
                                }
                                Some(Err(error))
                                    if error.api_error().is_some_and(|api| {
                                        api.kind == moc_llm::ApiErrorKind::ThinkingSignatureInvalid
                                    }) && first_token_ms.is_none()
                                        && stream_signature_recoveries < 1 =>
                                {
                                    delta_batcher.clear();
                                    break Err((StreamRecovery::StripReasoning(error), stream.discard(FinishReason::Cancelled).usage));
                                }
                                Some(Err(error)) => {
                                    delta_batcher.flush(op, &prompt_id, &response_id);
                                    break Err((StreamRecovery::Retry(error), stream.discard(FinishReason::Cancelled).usage));
                                }
                                None => {
                                    delta_batcher.flush(op, &prompt_id, &response_id);
                                    let failed_usage = stream.usage();
                                    preview_identities = stream.tool_call_identities();
                                    match stream.finish().await {
                                    Ok(response) => {
                                        if let Some(error) = empty_response_error(
                                            &response,
                                            &model.selector,
                                            request_images,
                                        ) {
                                            break Err((StreamRecovery::Retry(error), response.usage));
                                        }
                                        if let Some(p) = request_permit.as_mut() {
                                            p.report_success();
                                        }
                                        break Ok(response);
                                    }
                                    Err(error) if error.is_capacity_error() && project_config.compaction.enabled && stream_overflows < 2 => break Err((StreamRecovery::Overflow, failed_usage)),
                                    Err(error)
                                        if error.api_error().is_some_and(|api| {
                                            api.kind == moc_llm::ApiErrorKind::ThinkingSignatureInvalid
                                        }) && first_token_ms.is_none()
                                            && stream_signature_recoveries < 1 =>
                                    {
                                        break Err((StreamRecovery::StripReasoning(error), failed_usage));
                                    }
                                    Err(error) => break Err((StreamRecovery::Retry(error), failed_usage)),
                                    }
                                },
                        }
                        }
                    }
                };
                if let Some(observation) = &mut observation {
                    match &response {
                        Ok(response) => observation.finished(response),
                        Err((recovery, usage)) => {
                            observation.call.usage = Some(*usage);
                            observation.call.outcome = recovery.outcome();
                        }
                    }
                }
                drop(observation);
                if response.is_err() || interrupted || guard.violation().is_some() {
                    previews.resolve(op, &prompt_id, &[]);
                }
                if let Err((StreamRecovery::Retry(error), _)) = &response
                    && let Some(p) = request_permit.as_mut()
                {
                    p.report_llm_error(error, &model.llm.retry);
                }
                drop(request_warning);
                drop(request_permit);
                let active_ms = request_started.elapsed().as_millis() as u64;
                if let Err((recovery, failed_usage)) = &response {
                    crate::session::state::add_usage(&mut usage, *failed_usage);
                    crate::service::record_model_usage(
                        &inner,
                        &params.session_id,
                        model.actual_selector(),
                        *failed_usage,
                        active_ms,
                        first_token_ms,
                        recovery.outcome(),
                    )
                    .await?;
                }
                let response = match response {
                    Ok(response) => response,
                    Err((StreamRecovery::Redirect, _)) => continue 'turns,
                    Err((StreamRecovery::Retry(error), failed_usage)) => {
                        crate::service::plugin_events::after_model_call(
                            &plugins,
                            &plugin_context,
                            &prompt_id,
                            attempt,
                            None,
                            Some(failed_usage),
                            first_token_ms,
                            active_ms,
                            &[],
                            Some(&error.to_string()),
                        )
                        .await;
                        let reason = error.retry_summary();
                        let delay = match retry_budget.next_delay(&model.llm.retry, error) {
                            Ok(delay) => delay,
                            Err(error) => {
                                if suspend_member(&error) {
                                    emit_fatal(op, &prompt_id, &error.to_string());
                                    last_message = Message::assistant_text(error.summary());
                                    suspend_meta = Some(make_suspend_meta(&error));
                                    final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                    break 'turns;
                                }
                                if subagent && !partner && error.is_quota_or_auth() {
                                    let mut meta = make_suspend_meta(&error);
                                    meta.reason =
                                        moc_protocol::methods::SuspendReasonKind::Escalated;
                                    *inner
                                        .runtime(&params.session_id)
                                        .await
                                        .pending_suspend
                                        .lock() = Some(meta);
                                }
                                return Err(PromptError::model(
                                    error,
                                    FailurePhase::Stream,
                                    Some(retry_budget.attempts()),
                                ));
                            }
                        };
                        let next_attempt = retry_budget.attempts() + 1;
                        let max_attempts = model.llm.retry.max_attempts;
                        op.emit(SessionUpdate::GenerationRetry {
                            prompt_id: prompt_id.clone(),
                            // TUI 按本地化锚点定位秒数并替换成倒数；改措辞时同步 moc-tui 与 cli.render.retry。
                            message: t!(
                                "core.err.retry_notice",
                                secs = format!("{:.1}", delay.as_secs_f64()),
                                attempt = next_attempt,
                                max = max_attempts,
                                message = reason
                            )
                            .into_owned(),
                            retry_in_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                            attempt: Some(next_attempt),
                            max_attempts: Some(max_attempts),
                            reason: Some(reason),
                        });
                        last_message = Message::default();
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                final_reason = FinishReason::Cancelled;
                                break 'turns;
                            }
                            _ = tokio::time::sleep(delay) => {}
                        }
                        model_turns = model_turns.saturating_sub(1);
                        continue 'turns;
                    }
                    Err((StreamRecovery::Overflow, _)) => {
                        stream_overflows += 1;
                        let compact_report = match compact::compact_turn(
                            &sampler,
                            op,
                            compact::CompactReason::Overflow,
                            None,
                            context_tokens,
                            inputs.fixed_tokens,
                        )
                        .await
                        {
                            Ok(report) => {
                                super::degradation::check_and_notify(&inner, &params.session_id)
                                    .await;
                                report
                            }
                            Err(crate::CoreError::Llm(error))
                                if suspend_member(&error) && !cancel.is_cancelled() =>
                            {
                                emit_fatal(op, &prompt_id, &error.to_string());
                                last_message = Message::assistant_text(error.summary());
                                suspend_meta = Some(make_suspend_meta(&error));
                                final_reason = FinishReason::Other(FINISH_SUSPENDED.into());
                                break 'turns;
                            }
                            Err(error) => return Err(PromptError::compaction(error)),
                        };
                        if !compact_report.created_headroom {
                            final_reason = FinishReason::Length;
                            break 'turns;
                        }
                        if !project_config.compaction.auto_continue {
                            final_reason = FinishReason::Length;
                            break 'turns;
                        }
                        continue 'turns;
                    }
                    Err((StreamRecovery::StripReasoning(error), _)) => {
                        stream_signature_recoveries += 1;
                        if try_strip_old_reasoning(
                            &inner,
                            op,
                            &record,
                            &params.session_id,
                            &prompt_id,
                        )
                        .await?
                        {
                            continue 'turns;
                        }
                        crate::service::plugin_events::after_model_call(
                            &plugins,
                            &plugin_context,
                            &prompt_id,
                            attempt,
                            None,
                            None,
                            first_token_ms,
                            u64::try_from(request_started.elapsed().as_millis())
                                .unwrap_or(u64::MAX),
                            &[],
                            Some(&error.to_string()),
                        )
                        .await;
                        return Err(PromptError::model(
                            error,
                            FailurePhase::Stream,
                            Some(retry_budget.attempts()),
                        ));
                    }
                };
                retry_budget = moc_llm::retry::RetryBudget::default();
                final_reason = if interrupted {
                    FinishReason::Cancelled
                } else {
                    response.finish_reason.clone()
                };
                let discard_answer =
                    parallel && (interrupted || response.message.tool_calls().next().is_none());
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
                    if parallel {
                        super::stream::forward_deferred(op, &prompt_id, &response_id, &response);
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
                        .then(|| reasoning_timing.into_duration_ms(crate::session::store::now_ms()))
                        .flatten();
                    let reasoning_tokens = has_any_reasoning
                        .then(|| response.usage.reasoning_tokens.filter(|&tokens| tokens > 0))
                        .flatten();
                    let context_anchor =
                        (response.usage.input_tokens > 0 && !interrupted).then(|| {
                            if inputs.after_compaction {
                                let actual = response.usage.input_tokens;
                                tracing::info!(target: "moc_core::compact", session = %params.session_id,
                                    model = %model.selector, estimated = context_tokens,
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
                        if !crate::agents::close_inbox_if_empty(&inner, &params.session_id).await {
                            continue 'turns;
                        }
                        steering.accepting = false;
                    }
                    break 'turns;
                }
                let owner = owner.expect("可派发的工具调用已有 assistant 条目");
                let calls = calls
                    .into_iter()
                    .map(|call| ReplayCall {
                        owner: Arc::clone(&owner),
                        wait: None,
                        call,
                    })
                    .collect();
                // 上游生成期间也允许切换；同一批中尚未执行的调用还会在分派时检查代次。
                (calls, inner.sessions.permission(&params.session_id).await?)
            }
        };
        let tool_ctx = ToolCtx {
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
            user_initiated: agent_meta.is_none() && goal_meta.is_none(),
            goal_round: goal_meta.clone(),
            nested: false,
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
            loaded_skills: Arc::clone(&runtime.loaded_skills),
            sandbox_support: inner.sandbox_support.clone(),
            sandbox_grants: grants_owner.sandbox_grants(&epoch),
            call_grants: crate::sandbox::SandboxGrants::default(),
            sandbox_scratch: runtime.sandbox_scratch.clone(),
        };
        let batch = Box::pin(execute_tool_batch(&inner, &tool_ctx, &record, &calls))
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
            && !crate::agents::close_inbox_if_empty(&inner, &params.session_id).await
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
        let _ = inner
            .sessions
            .append(
                &params.session_id,
                crate::session::entries::EntryPayload::SessionSuspend {
                    reason: meta.reason,
                    detail: meta.detail,
                    terminated_jobs: Vec::new(),
                },
            )
            .await;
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

enum StreamRecovery {
    Redirect,
    Overflow,
    StripReasoning(moc_llm::LlmError),
    Retry(moc_llm::LlmError),
}

impl StreamRecovery {
    fn outcome(&self) -> CallOutcome {
        match self {
            Self::Redirect => CallOutcome::Cancelled,
            Self::Overflow => CallOutcome::CapacityRejected,
            Self::Retry(error) if error.is_capacity_error() => CallOutcome::CapacityRejected,
            _ => CallOutcome::Failed,
        }
    }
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
    let keeps_block = echoes_reasoning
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
        });
    if keeps_block {
        usage.output_tokens
    } else {
        usage.output_tokens.saturating_sub(reasoning)
    }
}
