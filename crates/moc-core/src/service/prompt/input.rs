//! 提示输入准备：重试尾部、插件改写与用户消息持久化，顺序与原执行入口一致。

use super::PromptRun;
use super::RetryTrim;
use super::request::project_input;
use super::retry::RetryTail;
use super::retry::trim_failed_tail;
use super::skills::apply_skill_invocation;
use crate::service::CoreInner;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::session::entries::{UserInput, execution_path, is_plan_execution_text};
use moc_llm::Message;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::{InputPart, SessionUpdate};
use std::sync::Arc;

pub(super) struct Prepared {
    pub(super) state_snapshot: crate::session::state::SessionMetadata,
    pub(super) project: crate::service::runtime::PromptProject,
    pub(super) model: crate::ResolvedModel,
    pub(super) replay_calls: Option<RetryTail>,
    pub(super) user_message: Option<Message>,
    pub(super) user_entry_id: Option<String>,
    pub(super) plugins: Arc<moc_plugin::PluginHost>,
    pub(super) engine: moc_protocol::SessionEngine,
    pub(super) mode: crate::service::mode::Mode,
    pub(super) permission: moc_protocol::SessionPermission,
    pub(super) plugin_context: moc_plugin::CallContext,
    pub(super) agent_meta: Option<moc_protocol::methods::AgentMessageMeta>,
    pub(super) goal_meta: Option<moc_protocol::methods::GoalRoundMeta>,
    pub(super) swarm_wake: Option<moc_protocol::methods::SwarmWakeMeta>,
    pub(super) source: &'static str,
    pub(super) images: usize,
    pub(super) first_prompt: bool,
    pub(super) prepared_sidekick: Option<crate::agents::sidekick::PreparedResume>,
    pub(super) abandoned_ptc_journals: Vec<std::path::PathBuf>,
}

pub(super) async fn prepare(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    params: &mut moc_protocol::methods::PromptParams,
    record: &Arc<crate::session::SessionRecord>,
    run: &PromptRun,
) -> Result<Prepared, RpcError> {
    let boost = record.state.lock().await.boost.is_some();
    let turbo = record.state.lock().await.turbo_active();
    if *run == PromptRun::Turbo {
        crate::service::control::check_session_action(
            inner,
            &params.session_id,
            crate::service::control::SessionAction::TurboStart,
        )
        .await?;
    } else if turbo {
        if *run != PromptRun::Retry {
            return Err(crate::service::control::ControlConflict::TurboConflict.into_rpc());
        }
        crate::turbo::resume(inner, op, record).await?;
    } else if *run == PromptRun::Boost {
        crate::service::control::check_session_action(
            inner,
            &params.session_id,
            crate::service::control::SessionAction::BoostStart,
        )
        .await?;
    } else if boost {
        if *run != PromptRun::Retry {
            return Err(crate::service::control::ControlConflict::BoostConflict.into_rpc());
        }
        super::boost::resume(inner, op, record).await?;
    } else if *run == PromptRun::Swarm {
        let state = record.state.lock().await;
        crate::swarm::check_start(&state).map_err(to_rpc)?;
    } else {
        if matches!(run, PromptRun::Normal | PromptRun::AgentUserWake) {
            {
                let state = record.state.lock().await;
                let snapshot = crate::service::control::SessionControlSnapshot::from_state(&state);
                let action = crate::service::control::SessionAction::Prompt {
                    enter_plan: params.enter_plan,
                    enter_goal: params.enter_goal,
                    ask: params.mode.is_some(),
                };
                crate::service::control::check_action(&snapshot, action)
                    .map_err(crate::service::control::ControlConflict::into_rpc)?;
                if let Some(intensity) = params.grill
                    && intensity.is_active()
                {
                    if params.mode.is_some() || params.enter_goal {
                        return Err(
                            crate::service::control::ControlConflict::PromptModeConflict.into_rpc()
                        );
                    }
                    crate::service::control::check_action(
                        &snapshot,
                        crate::service::control::SessionAction::Grill { intensity },
                    )
                    .map_err(crate::service::control::ControlConflict::into_rpc)?;
                    if !params.enter_plan && !state.plan_active {
                        return Err(crate::service::invalid_params(
                            moc_i18n::t!("core.mode.grill_requires_plan").into_owned(),
                        ));
                    }
                }
            }
            if params
                .grill
                .is_some_and(moc_protocol::GrillIntensity::is_active)
            {
                let effective_caps = inner
                    .effective_session_capabilities(&params.session_id, &op.capabilities)
                    .await;
                if !effective_caps.ask_requests {
                    return Err(crate::service::invalid_params(
                        moc_i18n::t!("core.mode.grill_ask_unavailable").into_owned(),
                    ));
                }
            }
        }
        if op.review.is_none() && crate::swarm::supported(&op.capabilities.frontend) {
            if *run == PromptRun::Retry && !record.state.lock().await.session.is_subagent() {
                crate::swarm::resume(inner, &params.session_id, &op.capabilities, &op.recovery)
                    .await
                    .map_err(to_rpc)?;
            }
            crate::swarm::begin(inner, op, record, run)
                .await
                .map_err(to_rpc)?;
        }
    }
    if run.is_swarm_wake() || *run == PromptRun::SwarmRetry {
        crate::service::queue::swarm_wake(inner, record, op).await?;
    }
    let (
        mut state_snapshot,
        title_snapshot,
        has_plan,
        plan_execution,
        hidden_execution,
        image_base,
    ) = {
        let state = record.state.lock().await;
        // Core 自动执行和前端补发共用入口，在插件改写前核对本次批准的 URI。
        let plan_execution = match (run, params.input.as_slice()) {
            (
                PromptRun::Normal | PromptRun::Swarm | PromptRun::Turbo | PromptRun::Boost,
                [InputPart::Text { text }],
            ) if !state.plan_active => {
                execution_path(text).and_then(|path| state.pending_execution_id(path))
            }
            _ => None,
        };
        let hidden_execution = plan_execution
            .as_deref()
            .is_some_and(|id| !state.is_opening_plan(id));
        (
            state.metadata(),
            super::title::auto_snapshot(record, &state),
            !state.plans.is_empty(),
            plan_execution,
            hidden_execution,
            state.user_images.len(),
        )
    };
    if !crate::swarm::supported(&op.capabilities.frontend) {
        state_snapshot.swarm = None;
    }
    let project = inner
        .prompt_project(
            &params.session_id,
            std::path::Path::new(&state_snapshot.session.cwd),
        )
        .await
        .map_err(to_rpc)?;
    let project_config = &project.config;
    let initial_mode = inner
        .sessions
        .permission(&params.session_id)
        .await
        .map_err(to_rpc)?
        .mode;
    inner
        .check_session_policy(project_config, initial_mode)
        .map_err(to_rpc)?;
    let model = project_config
        .resolve_model(&state_snapshot.model)
        .map_err(to_rpc)?
        .with_fast_mode(state_snapshot.session.fast_mode);
    // `/retry` 只接续明确未派发的工具和已核实身份的等待，其余结果保留在历史中。
    let mut replay_calls = None;
    let mut prepared_sidekick: Option<crate::agents::sidekick::PreparedResume> = None;
    let mut abandoned_ptc_journals = Vec::new();
    let mut input_image_names = Vec::new();
    let original = crate::service::approval::direct_text(&params.input);
    let executing = plan_execution.is_some();
    let swarm_wake = match run {
        PromptRun::SwarmWake(meta) => meta.clone(),
        _ => None,
    };
    let user_message = match run {
        PromptRun::Normal if op.managed_input.is_some() => op.managed_input.as_deref().cloned(),
        // 审查材料是冻结的证据，不得按用户输入解析其中的 @路径 或展开附件。
        PromptRun::Normal if params.session_id.starts_with(crate::ids::REVIEW_PREFIX) => {
            let Some(InputPart::Text { text }) = params.input.pop() else {
                return Err(RpcError::of(RpcErrorCode::InvalidParams));
            };
            Some(Message::user_text(text))
        }
        PromptRun::Normal
        | PromptRun::Boost
        | PromptRun::Turbo
        | PromptRun::AgentUserWake
        | PromptRun::Swarm
        | PromptRun::SwarmWake(Some(_)) => {
            let runtime = inner.runtime(&params.session_id).await;
            input_image_names = super::title::collect_image_names(&params.input);
            let message = project_input(
                image_base,
                std::mem::take(&mut params.input),
                model.capabilities,
                std::path::Path::new(&state_snapshot.session.cwd),
                &runtime.anchors,
                project_config,
            )
            .await
            .map_err(to_rpc)?;
            if message.content.is_empty() {
                return Err(RpcError::of(RpcErrorCode::InvalidParams));
            }
            super::request::validate_message_images(&inner.client, &message)
                .await
                .map_err(to_rpc)?;
            let epoch = inner
                .sessions
                .permission(&params.session_id)
                .await
                .map_err(to_rpc)?;
            super::request::grant_referenced_files(&message, &runtime.sandbox_grants(&epoch));
            Some(message)
        }
        PromptRun::Retry | PromptRun::SwarmRetry => {
            if !state_snapshot.has_history {
                return Err(crate::service::invalid_params(
                    moc_i18n::t!("core.err.retry_no_context").into_owned(),
                ));
            }
            let effective_mode =
                crate::service::mode::Mode::effective(state_snapshot.plan_active, params.mode);
            // 先完成搭档可能触发的预切换压缩，再改写 Lead 日志；搭档任务本身延后到
            // PromptStarted 和 MCP 宽限等待之后再启动，防止快速失败导致 replay_calls 损坏。
            if *run == PromptRun::Retry
                && !boost
                && !turbo
                && !state_snapshot.session.is_subagent()
                && state_snapshot.swarm.is_none()
                && effective_mode == crate::service::mode::Mode::Default
                && let Some(pair) = model.fusion.as_ref()
            {
                let pending = record.state.lock().await.pending_sidekick.clone();
                if let Some(id) = pending {
                    let desired = project_config
                        .resolve_model(&pair.sidekick)
                        .map_err(to_rpc)?;
                    match Box::pin(crate::agents::sidekick::prepare_resume(
                        inner, op, &id, &desired,
                    ))
                    .await
                    {
                        Ok(prepared) => prepared_sidekick = prepared,
                        Err(error @ crate::CoreError::Llm(_)) => {
                            if op.cancel.is_cancelled() {
                                return Err(to_rpc(crate::CoreError::Cancelled));
                            }
                            if let Some(guard) =
                                inner.runtime(&params.session_id).await.guard.lock().clone()
                            {
                                guard.fail_partner_compaction(error, &desired.selector);
                            }
                            return Err(to_rpc(crate::CoreError::Session(
                                "partner compaction failed".into(),
                            )));
                        }
                        Err(error) => return Err(to_rpc(error)),
                    }
                }
            }
            match trim_failed_tail(
                inner,
                &params.session_id,
                record,
                prepared_sidekick.is_some(),
                &mut abandoned_ptc_journals,
            )
            .await?
            {
                RetryTrim::Nothing => {}
                RetryTrim::Dropped => {
                    op.emit(SessionUpdate::PromptRewound {
                        replayed_tools: false,
                    });
                }
                RetryTrim::Replay(calls) => {
                    op.emit(SessionUpdate::PromptRewound {
                        replayed_tools: true,
                    });
                    replay_calls = Some(calls);
                }
            }
            // 仅向本会话注入本会话在休眠/停机时被终止的后台 shell 任务提醒，不污染父会话。
            let terminated_jobs = {
                let mut state = record.state.lock().await;
                state
                    .last_suspend
                    .as_mut()
                    .map(|suspend| std::mem::take(&mut suspend.terminated_jobs))
                    .unwrap_or_default()
            };
            if !terminated_jobs.is_empty() {
                let cmds = terminated_jobs
                    .iter()
                    .map(|cmd| format!("`{cmd}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                record
                    .state
                    .lock()
                    .await
                    .notices
                    .push(crate::session::state::SessionNotice::new(format!(
                        "Session resumed after pause/restart. Previously running background shell job(s) were terminated: {cmds}. Restart them if still needed."
                    )));
            }
            // 在重放等待或请求模型前唤醒挂起子代理；每个子代理在自己的提示入口继续恢复后代。
            let resumed = if boost
                || turbo
                || *run == PromptRun::SwarmRetry
                || op.review.is_some()
                || crate::agents::managed::managed(state_snapshot.session.agent_preset.as_deref())
            {
                Vec::new()
            } else {
                crate::agents::resume_suspended_descendants(
                    Arc::clone(inner),
                    op.capabilities.clone(),
                    params.session_id.clone(),
                    &op.recovery,
                )
                .await
                .map_err(to_rpc)?
            };
            if !resumed.is_empty() && replay_calls.is_none() {
                let list = resumed
                    .iter()
                    .map(|agent| format!("\"{}\" ({})", agent.title, agent.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                record
                    .state
                    .lock()
                    .await
                    .notices
                    .push(crate::session::state::SessionNotice::new(format!(
                        "Resumed suspended subagents (now running): {list}. Use wait_agent to collect their results instead of respawning."
                    )));
            }
            // 顶层会话恢复活跃目标的武装位。
            if !state_snapshot.session.is_subagent() {
                let has_active_goal = record
                    .state
                    .lock()
                    .await
                    .goal
                    .as_ref()
                    .is_some_and(|goal| goal.phase == moc_protocol::methods::GoalPhase::Active);
                if has_active_goal {
                    inner.runtime(&params.session_id).await.goal_armed.set(true);
                }
            }
            None
        }
        PromptRun::Wake | PromptRun::SwarmWake(None) => None,
    };
    // 原子 `/plan <prompt>`：冲突检查与输入/图片校验全部通过后再切入持久 plan 模式，
    // 保证校验失败时零副作用、不残留半提交的 `plan_active = true`。
    if params.enter_plan && !state_snapshot.plan_active {
        inner
            .sessions
            .set_plan_active(&params.session_id, true)
            .await
            .map_err(to_rpc)?;
        state_snapshot.plan_active = true;
        state_snapshot.session.plan_active = true;
        crate::service::mode::emit_plan_change(inner, &params.session_id, true);
        crate::service::emit_session_config_changed(
            inner,
            &state_snapshot,
            "plan_mode",
            "off",
            "on",
        )
        .await;
    }
    if let Some(intensity) = params.grill
        && state_snapshot.plan_active
        && intensity != state_snapshot.grill
    {
        let from = state_snapshot.grill;
        inner
            .sessions
            .set_grill(&params.session_id, intensity)
            .await
            .map_err(to_rpc)?;
        state_snapshot.grill = intensity;
        state_snapshot.session.grill = intensity;
        crate::service::mode::emit_grill_change(inner, &params.session_id, intensity);
        crate::service::emit_session_config_changed(
            inner,
            &state_snapshot,
            "grill",
            from.as_str(),
            intensity.as_str(),
        )
        .await;
    }
    // 插件宿主与事件上下文在落库前就要就绪：`messageReceived` 是正文改写的提交点。
    let plugins = if params.session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        let mut settings = moc_plugin::Settings::default();
        settings.discovery.enabled = false;
        moc_plugin::PluginHost::start(&project_config.cwd, &project_config.home, &settings, &[])
            .await
    } else {
        inner
            .project_plugins(std::path::Path::new(&state_snapshot.session.cwd))
            .await
            .map_err(to_rpc)?
    };
    // 引擎是会话级不可变量；有效模式 = plan 模式 ∪ 当前提示的 `/ask` 声明。
    let engine = state_snapshot.engine;
    let mode = crate::service::mode::Mode::effective(state_snapshot.plan_active, params.mode);
    let permission = inner
        .sessions
        .permission(&params.session_id)
        .await
        .map_err(to_rpc)?
        .mode;
    let mut plugin_context = crate::service::plugin_events::context(
        &params.session_id,
        &state_snapshot.session.cwd,
        engine,
        mode,
        permission,
        &model.selector,
        state_snapshot.session.is_subagent(),
    );
    plugin_context.writable &= !state_snapshot.read_only_agent;
    let agent_meta = params.agent_message.clone();
    let goal_meta = params.goal_round.clone();
    let source = if agent_meta.is_some() {
        "agent"
    } else if goal_meta.is_some() {
        "goal"
    } else if swarm_wake.is_some() {
        "swarm"
    } else {
        "user"
    };
    let images = user_message.as_ref().map_or(0, |message| {
        message
            .content
            .iter()
            .filter(|part| matches!(part, moc_llm::ContentPart::Image { .. }))
            .count()
    });
    // 重试与后台唤醒没有新消息：不触发 `messageReceived`，也不做 `/skill:` 改写。
    let mut title_input = None;
    let mut refresh_title = false;
    let mut user_input = UserInput::Manual;
    let mut goal_objective: Option<String> = None;
    if params.enter_goal && *run != PromptRun::Normal {
        return Err(crate::service::invalid_params(
            "GOAL_INVALID_TRANSITION: enter_goal is only valid for direct user prompts",
        ));
    }
    let user_message = match user_message {
        Some(message) if op.managed_input.is_some() => {
            user_input = UserInput::Generated;
            Some(message)
        }
        Some(message) => {
            let original_text = message.text();
            let generated = params.session_id.starts_with(crate::ids::REVIEW_PREFIX)
                || run.is_swarm_wake()
                || (has_plan && super::title::is_plan_revision(original_text.trim()));
            let rewrite = crate::service::plugin_events::message_received(
                &plugins,
                &plugin_context,
                source,
                &original_text,
                images,
                agent_meta.as_ref(),
            )
            .await;
            let message = match rewrite.text {
                Some(text) => {
                    if text.trim().is_empty() {
                        return Err(RpcError::of(RpcErrorCode::InvalidParams));
                    }
                    crate::service::plugin_events::rewrite_message_text(message, text)
                }
                None => message,
            };
            if params.enter_goal {
                goal_objective =
                    Some(crate::goal::strip_command_prefix(&message.text()).to_owned());
            }
            // 在 `/skill:` 展开之前提取标题原料，避免展开后的 `<system-reminder>` 污染标题。
            let title_eligible = !generated
                && plan_execution.is_none()
                && !(has_plan && is_plan_execution_text(original_text.trim()))
                && goal_meta.is_none()
                && agent_meta.is_none()
                && !matches!(run, PromptRun::SwarmWake(_));
            refresh_title = title_eligible && title_snapshot.is_none();
            if title_eligible && title_snapshot.is_some() {
                let mut input = super::title::TitleInput::from_message(&message, input_image_names);
                if params.enter_goal {
                    input.user_text =
                        crate::goal::strip_command_prefix(&input.user_text).to_owned();
                }
                title_input = Some(input);
            }
            // 代理、goal 续跑、原子建目标与蜂群唤醒消息原样写入会话：skill 调用对用户输入的改写不适用。
            let before_skill = message.clone();
            let message = if agent_meta.is_none()
                && goal_meta.is_none()
                && !params.enter_goal
                && !matches!(
                    run,
                    PromptRun::Boost
                        | PromptRun::Turbo
                        | PromptRun::Swarm
                        | PromptRun::SwarmWake(_)
                )
                && message.text().starts_with("/skill:")
            {
                let effective_caps = inner
                    .effective_session_capabilities(&params.session_id, &op.capabilities)
                    .await;
                let mut skill_flags = inner.builtin_skill_flags_for_caps(
                    &effective_caps,
                    state_snapshot.session.is_subagent(),
                );
                skill_flags.swarm = state_snapshot.swarm;
                apply_skill_invocation(inner, message, &project, skill_flags).await?
            } else {
                message
            };
            user_input = if let Some(id) = plan_execution {
                UserInput::PlanExecution(id)
            } else if generated {
                UserInput::Generated
            } else if before_skill.content.storage_id() != message.content.storage_id() {
                UserInput::BeforeSkill(
                    super::title::TitleInput::from_message(&before_skill, Vec::new()).user_text,
                )
            } else {
                UserInput::Manual
            };
            Some(message)
        }
        None => None,
    };
    let first_prompt = matches!(
        run,
        PromptRun::Normal
            | PromptRun::Boost
            | PromptRun::Turbo
            | PromptRun::AgentUserWake
            | PromptRun::Swarm
            | PromptRun::SwarmWake(Some(_))
    ) && state_snapshot.prompt_sequence == 0;
    let mut user_entry_id = None;
    let direct = !matches!(user_input, UserInput::Generated) && op.managed_input.is_none();
    if params.enter_goal && user_message.is_none() {
        return Err(crate::service::invalid_params(format!(
            "GOAL_INVALID_OBJECTIVE: {}",
            moc_i18n::t!("core.goal.empty_objective")
        )));
    }
    if let Some(user_message) = &user_message {
        use crate::session::entries::{EntryPayload, TurnCommit};
        let input_commit = || TurnCommit::Input {
            ask: mode.read_only(),
            max_turns: params.max_turns,
        };
        match (&agent_meta, &goal_meta, &swarm_wake) {
            (Some(meta), _, _) => {
                let payload = EntryPayload::Message {
                    message: user_message.clone(),
                    tool: None,
                    finish_reason: None,
                    agent: Some(meta.clone()),
                    goal: None,
                };
                if state_snapshot.session.is_subagent() {
                    inner
                        .sessions
                        .append_turn(&params.session_id, payload, input_commit())
                        .await
                        .map_err(to_rpc)?;
                } else {
                    inner
                        .sessions
                        .append(&params.session_id, payload)
                        .await
                        .map_err(to_rpc)?;
                }
                op.emit(SessionUpdate::AgentMessage {
                    meta: meta.clone(),
                    body: user_message.text(),
                });
            }
            (None, Some(meta), _) => {
                inner
                    .sessions
                    .append_goal_message(&params.session_id, user_message.clone(), meta.clone())
                    .await
                    .map_err(to_rpc)?;
                op.emit(SessionUpdate::GoalRoundMessage {
                    meta: meta.clone(),
                    body: user_message.text(),
                });
            }
            (None, None, Some(meta)) => {
                let body = user_message.text();
                let payload = EntryPayload::SwarmWake {
                    meta: meta.clone(),
                    body: body.clone(),
                };
                let entry = if state_snapshot.session.is_subagent() {
                    inner
                        .sessions
                        .append_turn(&params.session_id, payload, input_commit())
                        .await
                } else {
                    inner.sessions.append(&params.session_id, payload).await
                }
                .map_err(to_rpc)?;
                op.emit(SessionUpdate::SwarmWake {
                    entry_id: entry.id().to_owned(),
                    at_ms: entry.at_ms(),
                    meta: meta.clone(),
                    body,
                });
            }
            (None, None, None) => {
                if *run == PromptRun::Turbo {
                    user_entry_id = Some(
                        crate::turbo::start(
                            inner,
                            record,
                            op,
                            project_config,
                            user_message.clone(),
                            user_input,
                        )
                        .await?,
                    );
                    state_snapshot.turbo_root = true;
                } else if *run == PromptRun::Boost {
                    user_entry_id = Some(
                        super::boost::start(
                            inner,
                            record,
                            op,
                            project_config,
                            user_message.clone(),
                            user_input,
                        )
                        .await?,
                    );
                    state_snapshot.boost_root = true;
                } else if params.enter_goal {
                    let runtime = inner.runtime(&params.session_id).await;
                    let _goal_op = runtime.goal_op.lock().await;
                    let objective = goal_objective.as_deref().unwrap_or_default();
                    let snapshot = {
                        let state = record.state.lock().await;
                        let control_snapshot =
                            crate::service::control::SessionControlSnapshot::from_state(&state);
                        crate::service::control::check_action(
                            &control_snapshot,
                            crate::service::control::SessionAction::Goal(
                                crate::service::control::GoalMutation::Create,
                            ),
                        )
                        .map_err(crate::service::control::ControlConflict::into_rpc)?;
                        crate::goal::validate_new_goal(
                            &state,
                            objective,
                            crate::session::store::now_ms(),
                        )?
                    };
                    // 顺序严格为 [UserInput, GoalChange]，保证 rewind/fork 锚定在该用户消息时
                    // 会连同本次创建的活跃目标一并回退或排除。
                    let entry = crate::service::queue::append_input(
                        inner,
                        record,
                        op,
                        user_message.clone(),
                        user_input,
                        params.mode,
                    )
                    .await?;
                    user_entry_id = Some(entry.id().to_owned());
                    let goal_id = snapshot.id.clone();
                    inner
                        .sessions
                        .append_goal_change(&params.session_id, Some(snapshot))
                        .await
                        .map_err(to_rpc)?;
                    runtime.goal_armed.set(true);
                    if let Some(guard) = runtime.guard.lock().as_ref() {
                        guard.set_goal_armed_snapshot(runtime.goal_armed.snapshot());
                    }
                    *runtime.goal_active_id.lock() = Some(goal_id);
                    let current = {
                        let state = record.state.lock().await;
                        crate::goal::view(
                            state.goal.as_ref(),
                            state.goal_rounds_started,
                            runtime.goal_armed.is_armed(),
                        )
                    };
                    op.emit(SessionUpdate::GoalChanged { goal: current });
                } else {
                    let entry = if state_snapshot.session.is_subagent() {
                        inner
                            .sessions
                            .append_turn(
                                &params.session_id,
                                EntryPayload::UserInput {
                                    message: user_message.clone(),
                                    source: user_input,
                                },
                                input_commit(),
                            )
                            .await
                            .map_err(to_rpc)?
                    } else if *run == PromptRun::Normal || executing {
                        crate::service::queue::append_input(
                            inner,
                            record,
                            op,
                            user_message.clone(),
                            user_input,
                            params.mode,
                        )
                        .await?
                    } else {
                        inner
                            .sessions
                            .append_user_input(&params.session_id, user_message.clone(), user_input)
                            .await
                            .map_err(to_rpc)?
                    };
                    user_entry_id = (!hidden_execution).then(|| entry.id().to_owned());
                    if *run == PromptRun::AgentUserWake {
                        op.emit(SessionUpdate::SteeringApplied {
                            id: 0,
                            text: user_message.text(),
                            entry_id: user_entry_id.clone(),
                        });
                    }
                }
            }
        }
        if !state_snapshot.session.is_subagent() && !executing && direct {
            let runtime = inner.runtime(&params.session_id).await;
            runtime.approval.lock().start(
                original,
                user_entry_id.clone(),
                op.capabilities.review_origin,
            );
        }
        if *run == PromptRun::Swarm {
            crate::swarm::start(inner, op, user_message.text(), project_config)
                .await
                .map_err(to_rpc)?;
            state_snapshot.swarm = record.state.lock().await.swarm_role();
        }
        if let (Some(title_input), Some(title_snapshot)) = (title_input, title_snapshot) {
            super::title::apply_and_spawn(
                inner,
                &op.capabilities.frontend,
                &params.session_id,
                record,
                title_snapshot,
                &state_snapshot.model,
                project_config,
                title_input,
            )
            .await?;
        } else if refresh_title {
            super::title::refresh::schedule(
                inner,
                &op.capabilities.frontend,
                &params.session_id,
                record,
                project_config,
            )
            .await;
        }
    }
    Ok(Prepared {
        state_snapshot,
        project,
        model,
        replay_calls,
        user_message,
        user_entry_id,
        plugins,
        engine,
        mode,
        permission,
        plugin_context,
        agent_meta,
        goal_meta,
        swarm_wake,
        source,
        images,
        first_prompt,
        prepared_sidekick,
        abandoned_ptc_journals,
    })
}
