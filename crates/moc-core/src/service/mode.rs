//! 会话引擎与执行模式的判定、plan 模式切换、计划批准与只读工作区约束。

use std::sync::Arc;

use moc_protocol::methods::{
    GrillDecision, GrillIntensity, InputPart, OperationKind, OperationOutcomeSummary,
    OperationPhase, PlanAction, PlanAnnotation, PlanInfo, PlanStatus, PromptMode, PromptParams,
    SessionAutonomy, SessionEngine, SessionPlanApproveParams, SessionPlanApproveResult,
    SessionPlanDiffParams, SessionPlanDiffResult, SessionPlanModeParams, SessionPlanReviseParams,
    SessionPlanReviseResult, SessionUpdate, ToolDiff, ToolFileDiff,
};
use moc_protocol::{RequestContext, RpcError, RpcErrorCode, build_hunks};

use super::operation::{OperationContext, OperationGuard};
use super::{CoreInner, to_rpc};
use crate::compact;
use crate::error::CoreError;
use crate::session::entries::{EntryPayload, SessionOrigin, plan_execution_prompt};
use crate::session::store::now_ms;
use moc_i18n::t;

/// 执行模式：与引擎正交，只收紧工具许可。
///
/// 模式不改变原生工具表——表只随引擎与配置变化（保障请求前缀缓存稳定）；模式
/// 作用在 [`mode_allows`] 的执行许可上：被拒的工具调用以 `E_MODE` 结果回给模型，
/// 配合模式提醒引导它改用只读手段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 默认：不收紧，许可 = 引擎面。
    Default,
    /// `/ask` 声明的单次提示只读模式，提示结束即失效。
    Ask,
    /// plan 模式：聚焦产出计划，写工具被拒，`plan`/`exit_plan` 放行。
    Plan,
}

impl Mode {
    /// 插件上下文 `session.mode` 与模式提醒使用的稳定名字，与插件 `modes` 声明同词表。
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ask => "ask",
            Self::Plan => "plan",
        }
    }

    /// 当前执行模式是否限制工作区写入。
    pub fn read_only(self) -> bool {
        !matches!(self, Self::Default)
    }

    /// 当前提示的有效模式：plan 模式持久生效，优先于提示级 ask——ask 不能削弱
    /// 会话级的计划目标。
    pub fn effective(plan_active: bool, prompt_mode: Option<PromptMode>) -> Self {
        if plan_active {
            Self::Plan
        } else {
            prompt_mode.map(Self::from).unwrap_or(Self::Default)
        }
    }
}

impl From<PromptMode> for Mode {
    fn from(mode: PromptMode) -> Self {
        match mode {
            PromptMode::Ask => Self::Ask,
        }
    }
}

/// `session/plan_mode`：进入或退出 plan 模式。
///
/// 切换计划模式，不改变会话模型。
pub async fn plan_mode(
    inner: &CoreInner,
    ctx: RequestContext,
    params: SessionPlanModeParams,
) -> Result<moc_protocol::methods::SessionInfo, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(to_rpc)?;
    let was_active = {
        let state = record.state.lock().await;
        let snapshot = super::control::SessionControlSnapshot::from_state(&state);
        super::control::check_action(
            &snapshot,
            super::control::SessionAction::PlanMode {
                active: params.active,
            },
        )
        .map_err(super::control::ControlConflict::into_rpc)?;
        state.plan_active
    };
    let mut info = change_plan_mode(inner, &record, &params.session_id, params.active).await?;
    if params.active
        && let Some(s) = params.planning_strategy
    {
        inner
            .sessions
            .append(
                &params.session_id,
                super::contract::activity(crate::session::entries::PlanActivity::Strategy(s)),
            )
            .await
            .map_err(to_rpc)?;
    }
    info.lock = None;
    let state = record.state.lock().await.metadata();
    super::emit_session_config_changed(
        inner,
        &state,
        "plan_mode",
        if was_active { "on" } else { "off" },
        if params.active { "on" } else { "off" },
    )
    .await;
    Ok(info)
}

/// 推送引擎变化；引擎与模型独立。
pub fn emit_engine_change(inner: &CoreInner, session_id: &str, engine: SessionEngine) {
    inner.publish_session_update(session_id, None, SessionUpdate::EngineChanged { engine });
}

/// 推送自主程度变化。
pub fn emit_autonomy_change(inner: &CoreInner, session_id: &str, autonomy: SessionAutonomy) {
    inner.publish_session_update(
        session_id,
        None,
        SessionUpdate::AutonomyChanged { autonomy },
    );
}

/// 推送计划模式变化。
pub fn emit_plan_change(inner: &CoreInner, session_id: &str, active: bool) {
    inner.publish_session_update(session_id, None, SessionUpdate::PlanModeChanged { active });
}

/// 推送 Grill 访谈强度变化。
pub fn emit_grill_change(inner: &CoreInner, session_id: &str, intensity: GrillIntensity) {
    inner.publish_session_update(session_id, None, SessionUpdate::GrillChanged { intensity });
}

/// 推送访谈决策面包屑列表更新。
pub fn emit_grill_decisions(inner: &CoreInner, session_id: &str, decisions: Vec<GrillDecision>) {
    inner.publish_session_update(
        session_id,
        None,
        SessionUpdate::GrillDecisionsUpdated { decisions },
    );
}

async fn change_plan_mode(
    inner: &CoreInner,
    record: &crate::session::SessionRecord,
    session_id: &str,
    active: bool,
) -> Result<moc_protocol::SessionInfo, RpcError> {
    let (old_grill, had_decisions, pending) = {
        let state = record.state.lock().await;
        let pending = state
            .plans
            .iter()
            .enumerate()
            .filter_map(|(i, plan)| (!active && plan.status.is_pending()).then_some(i))
            .collect::<Vec<_>>();
        (state.grill, !state.grill_decisions.is_empty(), pending)
    };
    let info = inner
        .sessions
        .set_plan_active(session_id, active)
        .await
        .map_err(to_rpc)?;
    emit_plan_change(inner, session_id, active);
    if !active {
        if !pending.is_empty() {
            let state = record.state.lock().await;
            for i in pending {
                inner.publish_session_update(
                    session_id,
                    None,
                    SessionUpdate::PlanUpdated {
                        plan: state.plans[i].clone(),
                    },
                );
            }
        }
        if old_grill.is_active() {
            emit_grill_change(inner, session_id, GrillIntensity::Off);
        }
        if had_decisions {
            emit_grill_decisions(inner, session_id, Vec::new());
        }
    }
    Ok(info)
}
/// 写入计划状态并推送最新投影；前端按 `plan_id` 覆盖本地视图，不再自己推断迁移。
async fn set_plan_status(
    inner: &CoreInner,
    op: &OperationContext,
    session_id: &str,
    plan: &PlanInfo,
    status: PlanStatus,
) -> Result<PlanInfo, RpcError> {
    let mut updated = plan.clone();
    updated.status = status;
    inner
        .sessions
        .append(session_id, EntryPayload::plan(&updated, status))
        .await
        .map_err(to_rpc)?;
    op.emit(SessionUpdate::PlanUpdated {
        plan: updated.clone(),
    });
    Ok(updated)
}

pub(crate) async fn run_plan_approve(
    inner: Arc<CoreInner>,
    op: OperationContext,
    guard: OperationGuard,
    params: SessionPlanApproveParams,
) -> Result<SessionPlanApproveResult, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let prompt_lock = record.try_prompt_lock().map_err(to_rpc)?;
    run_plan_approve_with_lock(inner, op, guard, params, record, prompt_lock).await
}

pub(crate) async fn run_plan_approve_with_lock(
    inner: Arc<CoreInner>,
    op: OperationContext,
    mut guard: OperationGuard,
    params: SessionPlanApproveParams,
    record: Arc<crate::session::SessionRecord>,
    prompt_lock: tokio::sync::OwnedMutexGuard<()>,
) -> Result<SessionPlanApproveResult, RpcError> {
    op.emit(SessionUpdate::OperationStarted {
        operation_id: op.operation_id.clone(),
        kind: OperationKind::PlanApprove,
        prompt_id: None,
        started_at_ms: now_ms(),
    });
    let action_name = match params.action {
        PlanAction::Execute => "execute",
        PlanAction::ExecuteCompacted => "execute_compacted",
        PlanAction::ExecuteNewSession => "execute_new_session",
    };
    let plan_id = params.plan_id.clone();
    let auto_execute = params.auto_execute;
    let source_session_id = params.session_id.clone();
    use moc_protocol::{PlanCheckResult, PlanItemStatus, PlanRun, PlanRunStatus, PlanStrategy};
    let strategy = params.execution_strategy.unwrap_or_default();
    let run = match strategy {
        PlanStrategy::Normal => super::prompt::PromptRun::Normal,
        PlanStrategy::Boost => super::prompt::PromptRun::Boost,
        PlanStrategy::Swarm => super::prompt::PromptRun::Swarm,
        PlanStrategy::Turbo => super::prompt::PromptRun::Turbo,
    };
    let approved = {
        let s = record.state.lock().await;
        s.plans
            .iter()
            .find(|p| p.plan_id == plan_id)
            .and_then(|p| super::contract::approval(&s, p))
    };

    let compacted = params.action == PlanAction::ExecuteCompacted;
    if compacted {
        super::queue::begin_compact(&record, &op).await;
    }
    let approve_result = approve_plan_body(&inner, &op, &record, params).await;
    let mut result = match approve_result {
        Ok(res) => res,
        Err(error) => {
            super::queue::failed(&inner, &record, &op).await;
            op.emit(SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: op.operation_id.clone(),
                    kind: OperationKind::PlanApprove,
                    phase: if op.cancel.is_cancelled() {
                        OperationPhase::Cancelled
                    } else {
                        OperationPhase::Failed
                    },
                    prompt_id: None,
                    finish_reason: None,
                    error: Some(error.message.clone()),
                    finished_at_ms: now_ms(),
                },
            });
            return Err(error);
        }
    };

    if let Some(approval) = approved.as_ref() {
        let progress = PlanRun {
            run_id: op.operation_id.clone(),
            target_session_id: result.session_id.clone(),
            strategy,
            status: PlanRunStatus::Starting,
            results: vec![
                PlanCheckResult {
                    status: PlanItemStatus::Pending,
                    observation: String::new(),
                    evidence: vec![]
                };
                approval.contract.acceptance.len()
            ],
            approval: approval.clone(),
            reason: None,
        };
        inner
            .sessions
            .append(
                &result.session_id,
                super::contract::activity(crate::session::entries::PlanActivity::Run(
                    progress.clone(),
                )),
            )
            .await
            .map_err(to_rpc)?;
        if result.session_id != source_session_id {
            inner
                .sessions
                .append(
                    &source_session_id,
                    super::contract::activity(crate::session::entries::PlanActivity::Run(progress)),
                )
                .await
                .map_err(to_rpc)?;
        }
    }
    if let Ok(target_record) = inner.sessions.get(&result.session_id).await {
        let state = target_record.state.lock().await.metadata();
        if let Some(host) =
            super::plugin_events::host_for(&inner, std::path::Path::new(&state.session.cwd)).await
        {
            let context = super::plugin_events::context(
                &result.session_id,
                &state.session.cwd,
                state.engine,
                Mode::effective(state.plan_active, None),
                state.permission,
                &state.model,
                state.session.is_subagent(),
            );
            super::plugin_events::plan_decided(&host, &context, &plan_id, action_name).await;
        }
    }

    op.emit(SessionUpdate::OperationFinished {
        outcome: OperationOutcomeSummary {
            operation_id: op.operation_id.clone(),
            kind: OperationKind::PlanApprove,
            phase: OperationPhase::Completed,
            prompt_id: None,
            finish_reason: None,
            error: None,
            finished_at_ms: now_ms(),
        },
    });

    if auto_execute && let Some(prompt_text) = result.auto_prompt.clone() {
        let target_sid = result.session_id.clone();
        let effective_caps = inner
            .effective_session_capabilities(&source_session_id, &op.capabilities)
            .await;
        if target_sid == source_session_id {
            if let Ok(next_guard) = inner.operations.handoff_checked(
                target_sid.clone(),
                &mut guard,
                &inner.shutdown,
                false,
            ) {
                let next_op_id = next_guard.operation_id.clone();
                super::queue::execution(&inner, &record, &op, &next_op_id, &plan_id).await?;
                let next_op = OperationContext::new(
                    next_op_id.clone(),
                    target_sid.clone(),
                    next_guard.cancel.clone(),
                    effective_caps,
                    Arc::clone(&op.events),
                );
                CoreInner::spawn_detached_prompt(
                    &inner,
                    next_op,
                    next_guard,
                    PromptParams {
                        session_id: target_sid,
                        input: vec![InputPart::Text { text: prompt_text }],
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
                    run,
                )
                .await;
                result.started_operation_id = Some(next_op_id);
            } else {
                super::queue::failed(&inner, &record, &op).await;
            }
        } else if let Ok(fork_record) = inner.sessions.get(&target_sid).await {
            super::queue::failed(&inner, &record, &op).await;
            inner
                .remember_control_capabilities(&target_sid, effective_caps.clone())
                .await;
            if let Ok(fork_guard) = inner
                .operations
                .try_admit_main_internal(target_sid.clone(), &inner.shutdown)
                && let Ok(fork_prompt_lock) = fork_record.try_prompt_lock()
            {
                let next_op_id = fork_guard.operation_id.clone();
                let fork_hub = inner.session_hub(&target_sid);
                let next_op = OperationContext::new(
                    next_op_id.clone(),
                    target_sid.clone(),
                    fork_guard.cancel.clone(),
                    effective_caps,
                    fork_hub,
                );
                CoreInner::spawn_detached_prompt(
                    &inner,
                    next_op,
                    fork_guard,
                    PromptParams {
                        session_id: target_sid,
                        input: vec![InputPart::Text { text: prompt_text }],
                        mode: None,
                        enter_plan: false,
                        enter_goal: false,
                        grill: None,
                        agent_message: None,
                        goal_round: None,
                        max_turns: None,
                    },
                    fork_record,
                    fork_prompt_lock,
                    run,
                )
                .await;
                result.started_operation_id = Some(next_op_id);
            }
        }
    } else if compacted {
        super::queue::finish_compact(&inner, &record, &op, &mut guard, prompt_lock, true).await?;
    } else {
        super::queue::failed(&inner, &record, &op).await;
    }
    if approved.is_some() && auto_execute {
        result.auto_prompt = None;
    }

    Ok(result)
}

/// `local://` 按会话解析，执行者只拿到本次批准的计划快照。
pub(crate) async fn materialize_plan(
    record: &crate::session::SessionRecord,
    plan: &PlanInfo,
) -> Result<(), CoreError> {
    let dir = record.paths.plans();
    let path = dir.join(format!("{}.md", plan.plan_id));
    // 工蜂可能反复唤醒，只复用与批准内容一致的副本。
    if tokio::fs::read(&path)
        .await
        .is_ok_and(|bytes| bytes == plan.markdown.as_bytes())
    {
        return Ok(());
    }
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(path, &plan.markdown).await?;
    Ok(())
}

async fn approve_plan_body(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    record: &Arc<crate::session::SessionRecord>,
    params: SessionPlanApproveParams,
) -> Result<SessionPlanApproveResult, RpcError> {
    inner
        .sessions
        .ensure_write_lease(&params.session_id, record, &op.capabilities.frontend)
        .await
        .map_err(to_rpc)?;
    let (state, plan) = {
        let state = record.state.lock().await;
        let plan = state
            .plans
            .iter()
            .find(|plan| plan.plan_id == params.plan_id)
            .cloned()
            .ok_or_else(|| RpcError::of(RpcErrorCode::InvalidParams))?;
        super::prompt::review::authorize(&state, &plan, &params)?;
        (state.metadata(), plan)
    };
    if !plan.status.can_approve() {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams.code(),
            t!("core.mode.plan_done"),
        ));
    }
    let config = inner
        .project_config(std::path::Path::new(&state.session.cwd))
        .map_err(to_rpc)?;
    let strategy = params.execution_strategy.unwrap_or_default();
    if strategy != moc_protocol::PlanStrategy::Normal
        && (!params.auto_execute
            || !crate::swarm::supported(&op.capabilities.frontend)
            || config.agents.max_depth == 0)
    {
        return Err(RpcError::of(RpcErrorCode::NotSupported));
    }
    if strategy == moc_protocol::PlanStrategy::Boost {
        for role in [&config.roles.boost_worker, &config.roles.boost_improver] {
            crate::agents::plan_review::resolve_model(
                &config,
                params.execution_model.as_ref().unwrap_or(&state.model),
                role,
            )
            .map_err(to_rpc)?;
        }
    }
    let execution_model = config.resolve_model(&state.model).map_err(to_rpc)?;

    let auto_prompt = Some(plan_execution_prompt(&plan.path));
    if params.action == PlanAction::ExecuteNewSession {
        // 新会话引擎由评审界面选择，缺省继承源会话引擎；新会话不继承 plan 模式。
        // 新会话模型可单独指定，缺省继承源会话当前模型；解析失败在
        // `sessions.create` 之前返回，零副作用（不建会话、计划仍待审）。
        let execution_model = match &params.execution_model {
            Some(selector) => config.resolve_model(selector).map_err(to_rpc)?,
            None => execution_model,
        };
        let fork_engine = params.execution_engine.unwrap_or(state.engine);
        let mut fork = inner
            .sessions
            .create(
                &state.session.cwd,
                &execution_model.selector,
                fork_engine,
                state.permission,
                None,
                SessionOrigin::forked(params.session_id.clone()),
                config.session.compress,
            )
            .await
            .map_err(to_rpc)?;
        if params.execution_model.is_some()
            && matches!(op.capabilities.frontend.as_str(), "tui" | "webui" | "acp")
        {
            config.remember_model(&execution_model).map_err(to_rpc)?;
        }
        let fork_record = inner.sessions.get(&fork.id).await.map_err(to_rpc)?;
        inner
            .sessions
            .ensure_write_lease(&fork.id, &fork_record, &op.capabilities.frontend)
            .await
            .map_err(to_rpc)?;
        materialize_plan(&fork_record, &plan)
            .await
            .map_err(to_rpc)?;
        inner
            .sessions
            .append(&fork.id, EntryPayload::plan(&plan, PlanStatus::Approved))
            .await
            .map_err(to_rpc)?;
        // 即使由前端稍后补发执行指令，切到新会话时也已有短标题。
        let snapshot = {
            let state = fork_record.state.lock().await;
            super::prompt::title::auto_snapshot(&fork_record, &state)
        };
        if let Some(snapshot) = snapshot {
            super::prompt::title::apply_and_spawn(
                inner,
                &op.capabilities.frontend,
                &fork.id,
                &fork_record,
                snapshot,
                &fork.model,
                &config,
                super::prompt::title::TitleInput::from_plan(&plan.title, &plan.markdown),
            )
            .await?;
            fork = fork_record.state.lock().await.session_info();
        }
        if let Some(host) =
            crate::service::plugin_events::host_for(inner, std::path::Path::new(&fork.cwd)).await
        {
            let context = crate::service::plugin_events::context_from_info(&fork);
            for message in crate::service::plugin_events::session_start(
                &host,
                &context,
                &fork,
                "user",
                Some(&params.session_id),
            )
            .await
            {
                let role = if message.role == "system" {
                    moc_llm::Role::System
                } else {
                    moc_llm::Role::User
                };
                inner
                    .sessions
                    .append_user_input(
                        &fork.id,
                        moc_llm::Message {
                            role,
                            content: vec![moc_llm::ContentPart::Text(message.text)].into(),
                        },
                        crate::session::entries::UserInput::Generated,
                    )
                    .await
                    .map_err(to_rpc)?;
            }
        }
        set_plan_status(inner, op, &params.session_id, &plan, PlanStatus::Approved).await?;
        return Ok(SessionPlanApproveResult {
            session_id: fork.id,
            engine: fork_engine,
            plan_active: false,
            auto_prompt,
            plan_markdown: None,
            started_operation_id: None,
        });
    }

    // 压缩失败或取消时还原审批前的状态，不把历史计划重新加入待审。
    let previous_status = plan.status;
    let plan = set_plan_status(inner, op, &params.session_id, &plan, PlanStatus::Approved).await?;
    if params.action == PlanAction::ExecuteCompacted
        && let Err(error) = compact::manual(
            inner,
            op,
            &params.session_id,
            Some(&format!(
                "The selected plan is {}. Preserve its URI, progress and key decisions. Do not copy the plan text.",
                plan.path
            )),
            None,
            Some(&plan),
        )
        .await
    {
        set_plan_status(inner, op, &params.session_id, &plan, previous_status).await?;
        return Err(to_rpc(error));
    }
    // 批准 = 退出 plan 模式并在当前引擎上继续执行；引擎本身不变。
    change_plan_mode(inner, record, &params.session_id, false).await?;
    Ok(SessionPlanApproveResult {
        session_id: params.session_id,
        engine: state.engine,
        plan_active: false,
        auto_prompt,
        plan_markdown: None,
        started_operation_id: None,
    })
}

/// 单条批注正文的字节上限。
const MAX_PLAN_ANNOTATION_BODY_BYTES: usize = 16 * 1024;
/// 选中引文的字节上限。
const MAX_PLAN_ANNOTATION_QUOTE_BYTES: usize = 4 * 1024;
/// 整体意见的字节上限。
const MAX_PLAN_NOTE_BYTES: usize = 8 * 1024;
/// 单次提交的批注条数上限。
const MAX_PLAN_ANNOTATIONS: usize = 64;
/// 单次提交的批注总字节上限。
const MAX_PLAN_FEEDBACK_BYTES: usize = 64 * 1024;
/// 修订提示里引用原文的行数上限。
const MAX_PLAN_EXCERPT_LINES: usize = 40;
/// 修订提示里引用原文的字节上限。
const MAX_PLAN_EXCERPT_BYTES: usize = 4 * 1024;

/// 提交一批批注并生成修订提示。
///
/// 这里只做落库与提示生成，不发起提示：前端拿到 `prompt` 后按普通
/// `session/prompt` 发送，修订轮因此复用同一套流式、取消与压缩语义。
pub async fn revise_plan(
    inner: &CoreInner,
    ctx: RequestContext,
    params: SessionPlanReviseParams,
) -> Result<SessionPlanReviseResult, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(to_rpc)?;
    let (state, plan) = {
        let state = record.state.lock().await;
        let plan = state
            .plans
            .iter()
            .find(|plan| plan.plan_id == params.plan_id)
            .cloned()
            .ok_or_else(|| RpcError::of(RpcErrorCode::InvalidParams))?;
        (state.metadata(), plan)
    };
    if plan.status != PlanStatus::Submitted {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams.code(),
            t!("core.mode.plan_not_submitted"),
        ));
    }
    let note = params
        .note
        .map(|note| note.trim().to_owned())
        .filter(|note| !note.is_empty());
    validate_plan_feedback(&plan, &params.annotations, note.as_deref())?;
    let prompt = compose_revision_prompt(&plan, &params.annotations, note.as_deref());
    inner
        .sessions
        .append(
            &params.session_id,
            EntryPayload::PlanFeedback {
                plan_id: plan.plan_id.clone(),
                annotations: params.annotations,
                note,
            },
        )
        .await
        .map_err(to_rpc)?;
    let updated = record
        .state
        .lock()
        .await
        .plans
        .iter()
        .find(|candidate| candidate.plan_id == plan.plan_id)
        .cloned();
    if let Some(updated) = updated {
        inner.publish_session_update(
            &params.session_id,
            None,
            SessionUpdate::PlanUpdated { plan: updated },
        );
    }
    Ok(SessionPlanReviseResult {
        session_id: params.session_id,
        engine: state.engine,
        plan_active: state.plan_active,
        prompt,
    })
}

/// 计划版本与上一版的差异；没有上一版时返回空 diff。
pub async fn plan_diff(
    inner: &CoreInner,
    params: SessionPlanDiffParams,
) -> Result<SessionPlanDiffResult, RpcError> {
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let state = record.state.lock().await;
    let plan = state
        .plans
        .iter()
        .find(|plan| plan.plan_id == params.plan_id)
        .ok_or_else(|| RpcError::of(RpcErrorCode::InvalidParams))?;
    let previous = params
        .base_plan_id
        .as_ref()
        .or(plan.previous_plan_id.as_ref())
        .and_then(|previous_id| {
            state.plans.iter().find(|candidate| {
                candidate.plan_id == *previous_id
                    && candidate.status != PlanStatus::Draft
                    && (params.base_plan_id.is_none() || candidate.version < plan.version)
            })
        });
    if params.base_plan_id.is_some() && previous.is_none() {
        return Err(RpcError::of(RpcErrorCode::InvalidParams));
    }
    let Some(previous) = previous else {
        return Ok(SessionPlanDiffResult {
            plan_id: plan.plan_id.clone(),
            previous_plan_id: None,
            diff: ToolDiff {
                files: Vec::new(),
                truncated: false,
            },
        });
    };
    let old_lines: Vec<&str> = previous.markdown.lines().collect();
    let new_lines: Vec<&str> = plan.markdown.lines().collect();
    let (hunks, truncated) = build_hunks(&old_lines, &new_lines);
    let mut diff = ToolDiff {
        files: vec![ToolFileDiff {
            path: plan.path.clone(),
            hunks,
        }],
        truncated,
    };
    diff.clamp_default();
    Ok(SessionPlanDiffResult {
        plan_id: plan.plan_id.clone(),
        previous_plan_id: Some(previous.plan_id.clone()),
        diff,
    })
}

/// 校验一批批注；错误一律报 `-32602`，由前端回显并保留草稿。
fn validate_plan_feedback(
    plan: &PlanInfo,
    annotations: &[PlanAnnotation],
    note: Option<&str>,
) -> Result<(), RpcError> {
    let invalid = |message: &str| RpcError::new(RpcErrorCode::InvalidParams.code(), message);
    if annotations.is_empty() && note.is_none() {
        return Err(invalid(&t!("core.mode.note_and_review_empty")));
    }
    if annotations.len() > MAX_PLAN_ANNOTATIONS {
        return Err(invalid(&t!("core.mode.notes_too_many")));
    }
    if note.is_some_and(|note| note.len() > MAX_PLAN_NOTE_BYTES) {
        return Err(invalid(&t!("core.mode.review_too_long")));
    }
    let line_count = plan.markdown.lines().count();
    let mut total = note.map_or(0, str::len);
    for annotation in annotations {
        if annotation.id.trim().is_empty() || annotation.id.len() > 64 {
            return Err(invalid(&t!("core.mode.note_id_invalid")));
        }
        let start = annotation.start_line as usize;
        let end = annotation.end_line as usize;
        if start == 0 || start > end || end > line_count {
            return Err(invalid(&t!("core.mode.note_line_range")));
        }
        if annotation.body.trim().is_empty() {
            return Err(invalid(&t!("core.mode.note_body_empty")));
        }
        if annotation.body.len() > MAX_PLAN_ANNOTATION_BODY_BYTES {
            return Err(invalid(&t!("core.mode.note_body_too_long")));
        }
        if annotation.quote.len() > MAX_PLAN_ANNOTATION_QUOTE_BYTES {
            return Err(invalid(&t!("core.mode.note_quote_too_long")));
        }
        total = total
            .saturating_add(annotation.body.len())
            .saturating_add(annotation.quote.len());
    }
    if total > MAX_PLAN_FEEDBACK_BYTES {
        return Err(invalid(&t!("core.mode.notes_total_too_long")));
    }
    Ok(())
}

/// 生成发给模型的修订提示。
///
/// 源码行始终从计划读取；另列用户选中的可见文字，区分同一行上的多条批注。
/// 批注正文原样保留，兼容已有的 `suggestion` 围栏。
pub fn compose_revision_prompt(
    plan: &PlanInfo,
    annotations: &[PlanAnnotation],
    note: Option<&str>,
) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "Review notes for plan {} (v{}: {}) at {}. Revise only what the notes request and keep the rest intact. Apply fenced `suggestion` blocks verbatim for the quoted lines. Read the plan for anchors and use edit on its URI. Re-read the returned draft as needed, then call exit_plan.\n",
        plan.plan_id, plan.version, plan.title, plan.path
    ));
    let lines: Vec<&str> = plan.markdown.lines().collect();
    for (index, annotation) in annotations.iter().enumerate() {
        prompt.push_str(&format!(
            "\n### {}. Lines {}-{}\nOriginal:\n",
            index + 1,
            annotation.start_line,
            annotation.end_line
        ));
        let (excerpt, truncated) =
            excerpt_lines(&lines, annotation.start_line, annotation.end_line);
        for line in &excerpt {
            prompt.push_str("> ");
            prompt.push_str(line);
            prompt.push('\n');
        }
        if truncated {
            prompt.push_str("> … (excerpt truncated; read the plan file for the full text)\n");
        }
        let quote = annotation.quote.trim();
        if !quote.is_empty() && !quote.lines().eq(excerpt.iter().copied()) {
            prompt.push_str("Selected text:\n");
            for line in quote.lines() {
                prompt.push_str("> ");
                prompt.push_str(line);
                prompt.push('\n');
            }
        }
        prompt.push_str("Note:\n");
        prompt.push_str(annotation.body.trim_end());
        prompt.push('\n');
    }
    if let Some(note) = note {
        prompt.push_str("\n### Overall\n");
        prompt.push_str(note.trim_end());
        prompt.push('\n');
    }
    prompt
}

/// 截取批注锚定的原文行；超过行数或字节上限时截断。
fn excerpt_lines<'a>(lines: &[&'a str], start: u32, end: u32) -> (Vec<&'a str>, bool) {
    let start = start as usize;
    let end = (end as usize).min(lines.len());
    if start == 0 || start > end {
        return (Vec::new(), false);
    }
    let mut excerpt = Vec::new();
    let mut bytes = 0usize;
    for line in &lines[start - 1..end] {
        bytes = bytes.saturating_add(line.len() + 1);
        if excerpt.len() >= MAX_PLAN_EXCERPT_LINES || bytes > MAX_PLAN_EXCERPT_BYTES {
            return (excerpt, true);
        }
        excerpt.push(*line);
    }
    (excerpt, false)
}

/// 只在 CLM 引擎开放的内置工具；白名单里的其余工具在 Standard 和 CLM 下都可用。
const CLM_ONLY_TOOLS: &[&str] = &["clm_context"];

/// ask 模式的只读白名单：引擎工具面内再收紧一层。
///
/// `bash` 保留是因为只读问答也需要跑只读命令（沙盒与授权层拦写操作）；
/// `clm_context` 保留是因为 CLM 会话必须持续维护实时上下文，只读提示也不例外。
const ASK_MODE_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "todo",
    "job",
    "bash",
    "ask",
    "skill",
    "clm_context",
    "execute",
    "web_fetch",
    // 生图工具默认仅写入会话私有 artifact://images/；带 output_path 写工作区时在执行前拦截。
    "image_gen",
    // 目标是只读可取的会话状态：读它不改写任何东西。
    "get_goal",
    "report",
];

/// Plan 仅可派发调研、收集结果，具体角色由代理目录限制；不能唤醒已有代理。
const PLAN_MODE_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "todo",
    "job",
    "bash",
    "ask",
    "spawn_agent",
    "wait_agent",
    "skill",
    "clm_context",
    "plan",
    "exit_plan",
    "execute",
    "web_fetch",
    "image_gen",
    "get_goal",
    "report",
];

/// 模式对应的内置工具白名单；`None` 表示不收紧（许可 = 引擎面）。
fn mode_tools(mode: Mode) -> Option<&'static [&'static str]> {
    match mode {
        Mode::Default => None,
        Mode::Ask => Some(ASK_MODE_TOOLS),
        Mode::Plan => Some(PLAN_MODE_TOOLS),
    }
}

/// 引擎的原生工具表：只随引擎变化，模式切换不重写表（前缀缓存因此稳定）。
///
/// `plan`/`exit_plan` 常驻引擎面（dsh 式）：进出 plan 不动 schema，工具自己
/// 在非 plan 模式下拒绝执行；`clm_context` 是 CLM 专属工具，其它引擎下由
/// [`mode_allows`] 拒绝。
pub fn allowed_tools(engine: SessionEngine) -> &'static [&'static str] {
    match engine {
        SessionEngine::Standard | SessionEngine::ClmExperimental => &[
            "read",
            "grep",
            "find",
            "todo",
            "job",
            "bash",
            "edit",
            "write",
            "ask",
            "spawn_agent",
            "list_agents",
            "message_agent",
            "stop_agent",
            "retry_agent",
            "wait_agent",
            "yield",
            "sidekick",
            "boost",
            "turbo",
            "swarm",
            "swarm_worktree",
            "post_message",
            "read_board",
            "swarm_wait",
            "skill",
            "clm_context",
            "plan",
            "exit_plan",
            // 仍由 ToolScope 限于已批准计划的主执行轮，验收通过后才能派发队列。
            "plan_check",
            "execute",
            "web_fetch",
            // 持久目标工具面（`get_goal` 另入只读模式白名单）。
            "get_goal",
            "create_goal",
            "update_goal",
            // 浏览器工具面（由 ToolScope 进一步限制仅对 browser 子代理可见）。
            "browser_run",
            "browser_snapshot",
            "browser_screenshot",
            "browser_pause_for_user",
            "browser_close",
            "image_gen",
            "report",
        ],
        SessionEngine::Ptc => &["execute"],
    }
}

/// 代码调用的能力面与原生 Standard 一致；只映射权限判定，不改写真实会话引擎。
pub(crate) fn nested_engine(engine: SessionEngine) -> SessionEngine {
    match engine {
        SessionEngine::Ptc => SessionEngine::Standard,
        engine => engine,
    }
}

/// 当前引擎 + 模式是否允许执行该工具。
///
/// 两层判定：可达面归引擎（内置工具必须在引擎白名单里；MCP/插件等非内置工具在
/// Standard/CLM 引擎下可达，PTC 下不可达），许可再按模式收紧（只读模式里内置工具
/// 须在模式白名单内，非内置工具按 `Tier::Read` 放行）。
///
/// `clm_context` 只在 CLM 引擎可用：如果 Standard 下也能调用，一次工具调用就能伪造
/// 实时上下文视图。
///
/// 这是 [`crate::tools::Tool::visible_in`] 的默认实现：内置工具与 MCP 工具走这里
/// （MCP 一律按 `Tier::Exec` 处理，只读模式不放行）；插件工具用自己声明的 `modes`
/// 覆盖，不经过风险等级推断。
pub fn mode_allows(
    engine: SessionEngine,
    mode: Mode,
    name: &str,
    tier: crate::tools::Tier,
    origin: crate::tools::ToolOrigin,
) -> bool {
    if CLM_ONLY_TOOLS.contains(&name) && engine != SessionEngine::ClmExperimental {
        return false;
    }
    let reachable = allowed_tools(engine).contains(&name)
        || (!matches!(origin, crate::tools::ToolOrigin::Builtin)
            && matches!(
                engine,
                SessionEngine::Standard | SessionEngine::ClmExperimental
            ));
    if !reachable {
        return false;
    }
    let Some(whitelist) = mode_tools(mode) else {
        return true;
    };
    whitelist.contains(&name)
        || (!matches!(origin, crate::tools::ToolOrigin::Builtin)
            && tier == crate::tools::Tier::Read)
}

pub fn tool_enabled(
    name: &str,
    origin: crate::tools::ToolOrigin,
    ask_supported: bool,
    config: &crate::config::ResolvedConfig,
) -> bool {
    if !matches!(origin, crate::tools::ToolOrigin::Builtin) {
        return true;
    }
    match name {
        "ask" => ask_supported,
        "todo" => config.tools.todo.enabled,
        "job" => config.tools.job.enabled,
        "skill" => config.skills.enabled,
        "web_fetch" => config.web_fetch.enabled,
        "image_gen" => config.image_gen_enabled(),
        "report" => config.tools.report.enabled,
        name if crate::tools::browser::BROWSER_TOOLS.contains(&name) => {
            config.tools.browser.enabled
        }
        _ => true,
    }
}

#[cfg(test)]
mod agent_mode_tests;

#[cfg(test)]
mod plan_feedback_tests;
