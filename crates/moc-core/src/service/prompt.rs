use crate::{
    compact,
    service::{
        CoreInner,
        operation::{OperationContext, OperationGuard},
        to_rpc,
    },
    system_prompt::reminder::{self, Reminder},
};
use moc_llm::Message;
use moc_protocol::{RpcError, methods::PromptResult};
use std::sync::Arc;

mod attempt;
pub(crate) mod boost;
pub(crate) mod degradation;
mod failure;
pub(crate) mod guard;
mod input;
pub(crate) mod persistent;
pub(crate) mod prefix;
mod preview;
pub(crate) use preview::script_calls;
pub(super) mod recovery;
mod reminders;
pub(crate) mod request;
mod stream;
pub(crate) mod title;
pub(crate) mod tools;
mod video;

mod retry;
pub(crate) mod review;
pub(crate) use retry::finish_reask;
pub(crate) use retry::{stored_turn_completed, turn_completed};
mod lifecycle;
pub(crate) use lifecycle::run_prompt_entry;
pub(crate) use lifecycle::wake_for_jobs;
pub(crate) use lifecycle::{LockedPrompt, run_child, run_prompt_with_lock};
mod warnings;

/// 提示运行类型，仅在 crate 内部区分输入处理语义。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PromptRun {
    /// 普通提示：解析并校验新输入，写入用户消息。
    Normal,
    /// 仅显式的 boost/start 可创建根任务。
    Boost,
    Turbo,
    /// 前端显式 /swarm 任务；只有这个入口可以建立新群。
    Swarm,
    /// 群内唤醒投递，不允许被解析成用户斜杠命令；
    /// `Some` 为带结构化元信息的系统唤醒，`None` 为后台任务唤醒（直接复用 `JobNotice`）。
    SwarmWake(Option<moc_protocol::methods::SwarmWakeMeta>),
    /// 看板只重试已选中的协调者，不顺带恢复其它成员或普通子代理。
    SwarmRetry,
    /// 用户经 `agent/message`（`from_user = true`）唤醒空闲子代理：写入普通用户消息并回显 `SteeringApplied`。
    AgentUserWake,
    /// 重试提示：剪掉失败尾部并按需重放工具，不追加用户消息。
    Retry,
    /// 后台唤醒：保持现有上下文，不解析输入、不剪尾、不追加用户消息。
    Wake,
}

impl PromptRun {
    pub(crate) fn is_swarm_wake(&self) -> bool {
        matches!(self, Self::SwarmWake(_))
    }
}

pub(crate) async fn run_prompt(
    inner: Arc<CoreInner>,
    op_ctx: OperationContext,
    guard: OperationGuard,
    params: moc_protocol::methods::PromptParams,
) -> Result<PromptResult, RpcError> {
    run_prompt_entry(inner, op_ctx, guard, params, PromptRun::Normal).await
}

/// 思维链重复后最多纠偏几次；再重复就按循环终止。
const MAX_THINKING_REDIRECTS: usize = 3;
/// 上游瞬态故障重试耗尽或等待的子代理全部挂起时的提示级终态。
pub(crate) const FINISH_SUSPENDED: &str = "suspended";

/// 该结束原因是否代表「上游瞬态挂起、可恢复」。
pub(crate) fn is_suspended_reason(reason: Option<&moc_llm::FinishReason>) -> bool {
    matches!(reason, Some(moc_llm::FinishReason::Other(kind)) if kind == FINISH_SUSPENDED)
}

/// 不追加任何用户消息，按会话现有上下文继续跑一次提示。
///
/// 内部仍走同一套提示循环：提示锁、取消、工具执行、压缩与收尾完全复用。重试类型只
/// 改变输入段：先裁剪未完结尾部（见 [`trim_failed_tail`]），然后既不解析
/// 也不落库新的用户消息，直接把当前 transcript 交给模型。
pub(crate) async fn run_retry(
    inner: Arc<CoreInner>,
    mut op_ctx: OperationContext,
    guard: OperationGuard,
    params: moc_protocol::methods::SessionRetryParams,
) -> Result<PromptResult, RpcError> {
    let session_id = params.session_id;
    op_ctx.recovery = super::operation::Recovery::manual();
    let record = inner.sessions.get(&session_id).await.map_err(to_rpc)?;
    let prompt_lock = record.try_prompt_lock().map_err(to_rpc)?;
    // 只读会话升级时先同步外部追加，随后直接检查内存中的日志尾部。
    inner
        .sessions
        .ensure_write_lease(&session_id, &record, &op_ctx.capabilities.frontend)
        .await
        .map_err(to_rpc)?;
    crate::agents::delivery::recover(&inner, &session_id)
        .await
        .map_err(to_rpc)?;
    // 父回合已结束时只恢复挂起的后台工作，不再请求父模型（非 Plan 模式下挂起的 Fusion 搭档须走 Lead 恢复/接管路径）。
    let completed = {
        let state = record.state.lock().await;
        if state.boost_ended {
            return Err(super::invalid_params(
                moc_i18n::t!("core.err.retry_turn_completed").into_owned(),
            ));
        }
        if let Some(cp) = state.review.as_deref()
            && state.plans.last().is_some_and(|p| {
                Some(&p.plan_id) == cp.summary.plan_id.as_ref()
                    && p.status == moc_protocol::PlanStatus::Submitted
            })
        {
            if cp.summary.phase == moc_protocol::PlanReviewPhase::NeedsInput {
                return Err(super::invalid_params(
                    moc_i18n::t!("core.err.review_risk").into_owned(),
                ));
            }
            if cp.summary.phase == moc_protocol::PlanReviewPhase::Failed && !review::can_resume(cp)
            {
                return Err(super::invalid_params(cp.summary.detail.clone()));
            }
        }
        (!state.session.is_subagent()
            && state.boost.is_none()
            && !state.turbo_active()
            && !state
                .review
                .as_ref()
                .is_some_and(|cp| cp.summary.phase.running() || review::can_resume(cp))
            && retry::stored_turn_completed(&state.entries))
        .then(|| {
            (
                state.prompt_sequence,
                (!state.plan_active)
                    .then(|| state.pending_sidekick.clone())
                    .flatten(),
            )
        })
    };
    if let Some((prompt_seq, pending_sidekick)) = completed {
        let sidekick_suspended = match pending_sidekick {
            Some(id) => crate::agents::sidekick::is_suspended(&inner, &id).await,
            None => false,
        };
        let resumed_swarm =
            crate::swarm::resume(&inner, &session_id, &op_ctx.capabilities, &op_ctx.recovery)
                .await
                .map_err(to_rpc)?;
        let resumed_agents = crate::agents::resume_suspended_descendants(
            Arc::clone(&inner),
            op_ctx.capabilities.clone(),
            session_id.clone(),
            &op_ctx.recovery,
        )
        .await
        .map_err(to_rpc)?;
        if !sidekick_suspended && (!resumed_agents.is_empty() || resumed_swarm.resumed) {
            let has_active_goal = record
                .state
                .lock()
                .await
                .goal
                .as_ref()
                .is_some_and(|goal| goal.phase == moc_protocol::methods::GoalPhase::Active);
            if has_active_goal {
                inner.runtime(&session_id).await.goal_armed.set(true);
            }
            let prompt_id = crate::ids::prompt_id(prompt_seq);
            let started_at_ms = crate::session::store::now_ms();
            op_ctx.emit(moc_protocol::methods::SessionUpdate::OperationStarted {
                operation_id: op_ctx.operation_id.clone(),
                kind: moc_protocol::methods::OperationKind::Retry,
                prompt_id: Some(prompt_id.clone()),
                started_at_ms,
            });
            let visible = resumed_agents
                .iter()
                .filter(|agent| crate::fusion_view::visible_agent(agent))
                .count()
                + resumed_swarm.agents;
            // 恢复成功属于状态提醒而非失败中止，不置 `terminal: true`，避免前端渲染红叉与误挂 Retry 按钮。
            op_ctx.emit(moc_protocol::methods::SessionUpdate::GuardNotice {
                prompt_id: prompt_id.clone(),
                message: if visible == 0 {
                    if resumed_swarm.resumed && resumed_agents.is_empty() {
                        moc_i18n::t!("core.err.resumed_swarm").into_owned()
                    } else {
                        moc_i18n::t!("core.err.resumed_work").into_owned()
                    }
                } else {
                    moc_i18n::t!("core.err.resumed_background_summary", agents = visible)
                        .into_owned()
                },
                terminal: false,
                transient: false,
            });
            op_ctx.emit(moc_protocol::methods::SessionUpdate::PromptFinished {
                prompt_id: prompt_id.clone(),
                message: Message::default(),
                finish_reason: moc_llm::FinishReason::Stop,
                usage: moc_llm::Usage::default(),
            });
            op_ctx.emit(moc_protocol::methods::SessionUpdate::OperationFinished {
                outcome: moc_protocol::methods::OperationOutcomeSummary {
                    operation_id: op_ctx.operation_id.clone(),
                    kind: moc_protocol::methods::OperationKind::Retry,
                    prompt_id: Some(prompt_id.clone()),
                    phase: moc_protocol::methods::OperationPhase::Completed,
                    finish_reason: Some(moc_llm::FinishReason::Stop),
                    error: None,
                    finished_at_ms: crate::session::store::now_ms(),
                },
            });
            drop(guard);
            if resumed_swarm.resumed
                && let Some(summary) = crate::swarm::summary(&inner, &session_id).await
            {
                crate::swarm::kick(&inner, &session_id, &summary.swarm_id);
            }
            return Ok(PromptResult {
                session_id,
                prompt_id,
                message: Message::default(),
                finish_reason: moc_llm::FinishReason::Stop,
                usage: moc_llm::Usage::default(),
            });
        }
        // 没有中断工作时直接拒绝，不要先登记协调者开工再把校验错误当作上游故障。
        if record.state.lock().await.swarm_role().is_some() {
            return Err(crate::service::invalid_params(
                moc_i18n::t!("core.err.retry_turn_completed").into_owned(),
            ));
        }
    }
    let mode = super::queue::retry(&inner, &record, &op_ctx).await?;
    let params = moc_protocol::methods::PromptParams {
        session_id,
        input: Vec::new(),
        mode,
        enter_plan: false,
        enter_goal: false,
        grill: None,
        agent_message: None,
        goal_round: None,
        max_turns: None,
    };
    run_prompt_with_lock(
        inner,
        op_ctx,
        guard,
        params,
        record,
        prompt_lock,
        PromptRun::Retry,
    )
    .await
}

/// 一轮请求需要的会话状态副本。
///
/// 只复制构建请求所需的部分，避免 `'turns` 循环每轮深拷贝整个 [`SessionState`]
/// （长会话带 base64 图片时一次可达数十 MB）。
struct TurnInputs {
    messages: Vec<Message>,
    video_outputs: moc_llm::media::video::VideoOutputs,
    context_tokens: u64,
    fixed_tokens: u64,
    estimated_input_tokens: u64,
    /// 仅记录检查点后的第一笔正常用量，不据此放宽用户设定的触发线。
    after_compaction: bool,
}

/// 此时 assistant 已提交。新实测锚点已经包含可回传的响应；旧锚点按尾部增量计入，不能再加一次。
fn batch_measurement(
    state: &crate::session::state::SessionState,
    model: &crate::ResolvedModel,
    fixed_tokens: u64,
) -> compact::ContextMeasurement {
    compact::projection::try_measure(state, model, fixed_tokens).map_or_else(
        || compact::projection::ModelView::project(state, model, &[], None).measure(fixed_tokens),
        |(measured, _)| measured,
    )
}

/// 在调用方持有的会话状态锁内生成 [`TurnInputs`]；持锁期间没有 await。
///
/// `fixed_tokens`（系统提示与工具定义）在整次提示运行内不变，由调用方在锁外预计算一次传入。
fn turn_inputs(
    state: &crate::session::state::SessionState,
    system: &[Message],
    model: &crate::ResolvedModel,
    fixed_tokens: u64,
) -> TurnInputs {
    let view = compact::projection::ModelView::project(state, model, system, None);
    let measurement = view.measure(fixed_tokens);
    TurnInputs {
        video_outputs: video::outputs(state, model, &view.messages),
        messages: view.messages,
        context_tokens: measurement.total_tokens,
        fixed_tokens,
        estimated_input_tokens: measurement.local_total_tokens,
        after_compaction: state.summary.is_some()
            && state.transcript[state.compact_end..]
                .iter()
                .rev()
                .all(|entry| entry.message.role != moc_llm::Role::Assistant),
    }
}

/// 把候选提醒里变化过的条目写进历史。
///
/// 只写变化的部分：条目摘要与历史里那份相同就跳过，所以一次提示里的后续请求
/// 不再重复注入。写进去的提醒成为历史的一部分，可以吃到前缀缓存。
/// `include_once` 为假时跳过一次性条目（压缩后补刷持久与基线条目专用，避免重发本轮通知）。
async fn flush_reminders(
    inner: &Arc<CoreInner>,
    session_id: &str,
    record: &Arc<crate::session::SessionRecord>,
    engine: moc_protocol::SessionEngine,
    candidates: &[Reminder],
    include_once: bool,
) -> Result<(), RpcError> {
    let filtered: Vec<Reminder>;
    let slice = if include_once {
        candidates
    } else {
        filtered = candidates
            .iter()
            .filter(|item| item.kind != reminder::ReminderKind::Once)
            .cloned()
            .collect();
        &filtered
    };
    let (message, items, clm_updates) = {
        let mut state = record.state.lock().await;
        let selection = reminder::select(slice, &state.reminder_digests);
        if selection.emit.is_empty() {
            // 仅存在静默基线（例如升级后首次打开老会话且无其它提醒变化）：
            // 直接记入内存去重表，不往 transcript 写空正文消息。
            for item in selection.record_only {
                state
                    .reminder_digests
                    .insert(item.key.to_owned(), item.item_digest());
            }
            return Ok(());
        }
        let clm_updates = selection
            .emit
            .iter()
            .filter(|item| {
                engine == moc_protocol::SessionEngine::ClmExperimental
                    && matches!(item.key, reminder::key::MCP_STATE | reminder::key::BOOST)
            })
            .map(|item| reminder::wrap(&item.text))
            .collect::<Vec<_>>();
        let (message, items) = reminder::render(&selection);
        (message, items, clm_updates)
    };
    for text in clm_updates {
        crate::tools::clm::append_message(
            &inner.sessions,
            &record.state,
            session_id,
            &Message::custom(text),
        )
        .await
        .map_err(to_rpc)?;
    }
    inner
        .sessions
        .append_reminder(session_id, message, items)
        .await
        .map_err(to_rpc)?;
    Ok(())
}

pub(super) mod execution;
mod skills;

/// `/retry` 原地重放的一条工具调用。
#[derive(Clone)]
pub(super) struct ReplayCall {
    pub owner: Arc<str>,
    pub call: moc_llm::ToolCall,
    /// 首次调用及经证实未派发的调用没有等待对象。
    pub wait: Option<crate::session::entries::ToolWait>,
}

/// `/retry` 对 transcript 尾部的处理结果。
enum RetryTrim {
    /// 尾部没有可剪的失败回合：按现有上下文原样重发，模型自己接着往下走。
    Nothing,
    /// 已剪掉被打断的半截回复（含它后面的记账条目）。
    Dropped,
    /// 直到新批次即将派发，日志仍保留原调用的恢复证据。
    Replay(retry::RetryTail),
}

/// 请求耗时警告：到时间只推一条通知，请求结束时取消计时器。
struct RequestWarning(tokio::task::JoinHandle<()>);

#[cfg(test)]
mod tests;
