//! 可以重建的会话内存状态；只有完整的 JSONL entry 才会改变它。

use moc_llm::{FinishReason, Role, Usage};
use moc_protocol::methods::{
    GrillDecision, GrillIntensity, PlanInfo, PlanStatus, SessionEngine, SessionInfo,
    SessionPermission, TodoPhase, TodoStatus, TranscriptEntry,
};

use crate::config::TodoConfig;
use crate::error::CoreError;
use moc_i18n::t;

use super::entries::Entry;
use super::entries::PtcStateChange;
use super::entries::UserInput;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

pub(crate) fn ptc_value_bytes(key: &str, value: &serde_json::Value) -> usize {
    key.len()
        + serde_json::to_vec(value)
            .expect("JSON Value 可序列化")
            .len()
}

pub(crate) fn add_usage(total: &mut Usage, usage: Usage) {
    total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
    total.total_tokens = Some(total.input_tokens.saturating_add(total.output_tokens));
    total.cached_input_tokens = add_optional(total.cached_input_tokens, usage.cached_input_tokens);
    total.cache_creation_input_tokens = add_optional(
        total.cache_creation_input_tokens,
        usage.cache_creation_input_tokens,
    );
    total.reasoning_tokens = add_optional(total.reasoning_tokens, usage.reasoning_tokens);
}

fn add_optional(current: Option<u64>, added: Option<u64>) -> Option<u64> {
    match (current, added) {
        (Some(current), Some(added)) => Some(current.saturating_add(added)),
        (Some(current), None) => Some(current),
        (None, Some(added)) => Some(added),
        (None, None) => None,
    }
}

/// 排队等待随下一轮提示注入的通知。
///
/// 只在持有会话状态锁时增删；drain 进上下文的时刻才是「送达」时刻，此前可以
/// 被同前缀的新通知或工具结果（`job wait`/`kill`）替换撤回。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionNotice {
    /// 通知正文；任务通知带 `notice_prefix` 前缀以便按任务撤回。
    pub text: String,
    /// 任务来源的快照；非任务通知为 `None`。投递时据此渲染任务卡片。
    pub job: Option<moc_protocol::methods::JobInfo>,
    /// 子代理结果预览的来源；Fusion 收到完整交付时按身份撤回，不解析正文。
    pub agent_id: Option<String>,
}

impl SessionNotice {
    /// 与具体任务无关的通知。
    pub fn new(text: String) -> Self {
        Self {
            text,
            job: None,
            agent_id: None,
        }
    }

    pub fn agent(id: &str, text: String) -> Self {
        Self {
            text,
            job: None,
            agent_id: Some(id.to_owned()),
        }
    }
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// 当前会话里每个模型的调用累计；属于运行状态，随会话生命周期保留。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelUsage {
    pub calls: u64,
    /// 已发出的取消请求计入用量，但不推进蜂群成员步数。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cancelled_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub failed_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unknown_calls: u64,
    pub usage: Usage,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub active_ms: u64,
    /// 首 token 等待总时长；只统计上报了首 token 的请求。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ttft_ms: u64,
    /// 上报了首 token 的请求数。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ttft_calls: u64,
    /// 首 token 之后的生成总时长。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub gen_ms: u64,
}

impl ModelUsage {
    /// 由单条 `Entry::Usage` 构造本次请求对应的用量增量，确保状态回放与列表冷扫描同口径。
    pub(crate) fn from_entry(
        usage: Usage,
        active_ms: u64,
        ttft_ms: Option<u64>,
        outcome: Option<&crate::service::CallOutcome>,
    ) -> Self {
        // 只有流式请求上报首 token。收到首包后中断的请求也有等待时间。
        let first = ttft_ms.map(|ms| ms.min(active_ms));
        Self {
            calls: 1,
            cancelled_calls: u64::from(matches!(
                outcome,
                Some(crate::service::CallOutcome::Cancelled)
            )),
            failed_calls: u64::from(matches!(
                outcome,
                Some(
                    crate::service::CallOutcome::Failed
                        | crate::service::CallOutcome::CapacityRejected
                )
            )),
            unknown_calls: u64::from(outcome.is_none()),
            usage,
            active_ms,
            ttft_ms: first.unwrap_or_default(),
            ttft_calls: u64::from(first.is_some()),
            gen_ms: first.map_or(0, |ms| active_ms - ms),
        }
    }

    /// 把另一份累计用量逐项加进来。
    pub fn merge(&mut self, other: &ModelUsage) {
        self.calls = self.calls.saturating_add(other.calls);
        self.cancelled_calls = self.cancelled_calls.saturating_add(other.cancelled_calls);
        self.failed_calls = self.failed_calls.saturating_add(other.failed_calls);
        self.unknown_calls = self.unknown_calls.saturating_add(other.unknown_calls);
        add_usage(&mut self.usage, other.usage);
        self.active_ms = self.active_ms.saturating_add(other.active_ms);
        self.ttft_ms = self.ttft_ms.saturating_add(other.ttft_ms);
        self.ttft_calls = self.ttft_calls.saturating_add(other.ttft_calls);
        self.gen_ms = self.gen_ms.saturating_add(other.gen_ms);
    }
}

/// 单条会话的轻量累计用量投影，随列表缓存持久化，供 `session/usage` 与 `swarm/view` 免全量加载聚合。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionUsageSnapshot {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_usage: BTreeMap<String, ModelUsage>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub swarm_usage: BTreeMap<String, ModelUsage>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_member: Option<crate::swarm::MemberRef>,
}

impl SessionUsageSnapshot {
    pub fn is_empty(&self) -> bool {
        self.model_usage.is_empty()
            && self.swarm_usage.is_empty()
            && self.tool_ms == 0
            && self.swarm_member.is_none()
    }
}

/// 提示生命周期使用的控制状态；不持有正文、计划正文或工具结果。
#[derive(Debug, Clone)]
pub(crate) struct SessionMetadata {
    pub session: SessionInfo,
    pub engine: SessionEngine,
    pub plan_active: bool,
    pub grill: GrillIntensity,
    pub permission: SessionPermission,
    pub model: String,
    pub prompt_sequence: u64,
    pub has_history: bool,
    pub tool_policy: Option<crate::agents::ToolPolicy>,
    pub read_only_agent: bool,
    pub boost_root: bool,
    pub turbo_root: bool,
    pub yield_schema: Option<Arc<serde_json::Value>>,
    pub evidence_reviewer: bool,
    pub review_revision: bool,
    pub swarm: Option<crate::swarm::Role>,
    pub isolated_swarm: bool,
}

/// 上游实测上下文锚点：来自最近一次有效主对话响应，可从日志无损恢复并支持 `shake` 影子扣减。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAnchor {
    /// 发往上游的规范模型选择器（`request_selector` 口径）。
    pub model: String,
    /// 上游实测输入 token 总数（含该轮系统提示、工具定义与历史）。
    pub input_tokens: u64,
    /// 该轮输出中下一轮会继续重放进输入的 token 数（不回传的思考 token 已扣除）。
    pub replayed_output_tokens: u64,
    /// 锚点覆盖到的 `transcript.len()`（含该条 assistant 响应本身）。
    pub transcript_len: usize,
    /// 锚点建立时的本地固定开销估算（`Some` 启用 `fixed_delta`；旧日志兼容恢复时为 `None`）。
    pub fixed_tokens: Option<u64>,
    /// 锚点建立时的本地总输入估算（用于在线经验比例校准与极低假值守卫；旧日志恢复时为 `None`）。
    pub estimated_input_tokens: Option<u64>,
    /// `shake` 局部裁剪在 `transcript[..transcript_len]` 上释放的本地 token 累计值。
    pub rewritten_tokens_removed: u64,
    /// 锚点建立时的合成消息版本（摘要/归档提醒/已批准计划/重置后待办）；变化时回退全量扫描以保持 `local_total_tokens` 精确。
    pub(crate) synthetic_rev: u64,
}

/// 已持久化的子代理 `yield` 交付物（跨重启恢复父会话 `wait_agent`）。
#[derive(Debug, Clone, PartialEq)]
pub struct PersistedYield {
    pub report: String,
    pub result: Option<serde_json::Value>,
    pub changes: Vec<String>,
}

/// 最近一次会话挂起或休眠的结构化记录（用于冷恢复摘要、UI 展示与仅对本会话注入被杀 job 提醒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSuspend {
    pub reason: moc_protocol::methods::SuspendReasonKind,
    pub detail: Option<String>,
    pub terminated_jobs: Vec<String>,
    pub at_ms: u64,
}

/// 一个会话的 transcript 和当前状态。
#[derive(Debug, Clone)]
pub struct SessionState {
    pub session: SessionInfo,
    /// 最新标题变更的日志条目 ID，从历史回放重建。
    pub(super) title_entry_id: Option<String>,
    pub(crate) title_provisional: bool,
    pub(crate) title_automatic: bool,
    /// 只统计用户主动发起的请求，回放与回退时随日志重建。
    pub(crate) manual_turns: usize,
    /// 按会话图片编号减一索引到（转写下标，正文块下标），随日志回放重建。
    pub(crate) user_images: Arc<Vec<(usize, usize)>>,
    pub entries: Arc<Vec<super::stored::StoredEntry>>,
    pub transcript: Arc<Vec<Arc<TranscriptEntry>>>,
    /// 切回单模型后，旧的 Fusion 操作仍需按同一展示规则回放。
    pub(crate) has_fusion: bool,
    /// 仅搭档会话有值：(搭档 transcript 起点，主会话交接消息 ID)。
    pub(crate) fusion_anchors: Arc<Vec<(usize, String)>>,
    /// 轮次起点随 transcript 回放、追加和回退重建，组内工具结果重排不改变轮次边界。
    pub(super) history_turns: Arc<Vec<super::history::TurnMark>>,
    transcript_log_indices: Arc<Vec<usize>>,
    /// 稀疏消息 ID 到当前投影下标；工具重排和重放同步维护。
    pub(super) transcript_positions: Arc<std::collections::HashMap<String, usize>>,
    /// 旧日志若重复使用 ID，保留原来的末次匹配语义，不依赖唯一键索引。
    pub(super) transcript_ids_unique: bool,
    /// 与 transcript 一一对应的本地分词计数，免得上下文面板反复扫描正文。
    pub transcript_token_counts: Arc<Vec<u64>>,
    /// `transcript_token_counts` 当前所采用的离线词表家族；跨家族换模型时重算可见区间。
    pub transcript_token_encoding: moc_tok::Encoding,
    pub(super) unfrozen_bytes: usize,
    pub engine: SessionEngine,
    /// plan 模式：与引擎正交的持久执行模式，回放自 `PlanMode` / `EngineChange` entry。
    pub plan_active: bool,
    /// Plan 模式下的 Grill 访谈强度；非 plan 模式下恒为 `Off`。
    pub grill: GrillIntensity,
    /// 当前 Plan 周期内累计的访谈决策短签列表；退出 plan 自动清空。
    pub grill_decisions: Vec<GrillDecision>,
    pub planning_strategy: moc_protocol::PlanStrategy,
    pub research: Option<moc_protocol::PlanResearch>,
    pub plan_run: Option<moc_protocol::PlanRun>,
    pub permission: SessionPermission,
    pub model: String,
    pub todos: Vec<TodoPhase>,
    /// 自上次清单变更或提醒以来的工具调用数，跨提示累计。
    pub tool_calls_since_todo: u32,
    /// 上次提醒使用的间隔；清单变更后归零，下一次从初始间隔开始。
    last_todo_reminder_interval: u32,
    pub plans: Arc<Vec<PlanInfo>>,
    pub(crate) reviews: Arc<Vec<moc_protocol::PlanReviewSummary>>,
    pub(crate) review: Option<Arc<super::entries::ReviewCheckpoint>>,
    pub(crate) boost: Option<Arc<super::entries::BoostCheckpoint>>,
    pub(crate) turbo: Option<Arc<moc_protocol::TurboSummary>>,
    pub(crate) boost_ended: bool,
    pub(crate) boost_media: Option<(String, Box<super::entries::BoostMedia>)>,
    pub(crate) review_turn: Option<ReviewTurn>,
    /// 本会话实际执行的计划下标及其指令在 transcript 中的位置。计划原位更新，
    /// 用户消息不参与工具结果重排，回退或派生会话时随日志重建。
    plan_execution: Option<(usize, usize)>,
    pub child_calls: Arc<Vec<moc_protocol::methods::session::TranscriptChildCall>>,
    pub(super) child_calls_by_parent: Arc<std::collections::HashMap<String, Vec<usize>>>,
    /// 与 child_calls 同下标：(所属 assistant 的 transcript 位置，子结果日志位置)。
    /// 取消后接续可原位更新展示，但证据要指向实际提交的结果。
    child_owners: Arc<Vec<(Option<usize>, usize)>>,
    /// 仅索引当前 assistant 的取消回执。恢复时更新展示位置，原始审计日志仍逐条保留。
    cancelled_children: HashMap<String, usize>,
    pub ptc_state: BTreeMap<String, Arc<serde_json::Value>>,
    pub ptc_state_bytes: usize,
    pub summary: Option<(String, String)>,
    /// 当前 checkpoint 的生成模型。
    pub summary_model: Option<String>,
    /// 当前 checkpoint 的归档指引与运行时快照，独立于长期摘要。
    pub summary_reminder: Option<String>,
    pub first_kept_id: Option<String>,
    /// 只供模型回放的精简调用，按 transcript 下标递增；原始消息与归档永不覆写。
    pub(crate) projected_writes: Arc<[(usize, moc_llm::Message)]>,
    /// 与 `projected_writes` 一一对应的本地分词计数（口径同 `transcript_token_encoding`）。
    pub(crate) projected_write_token_counts: Arc<[u64]>,
    /// 缓存带包装文本（bash / agent / swarm_wake）的模型视图消息，避免每轮重建正文与重复分词。
    pub(crate) wrapped_context_messages: Arc<HashMap<usize, moc_llm::Message>>,
    /// 与 transcript 索引同口径的上下文边界；回放/重写时重建。
    pub(crate) context_start: usize,
    /// 影响 `synthetic_messages` 输出的变更版本号，供锚点短路判断缓存有效性。
    pub(crate) synthetic_rev: u64,
    pub(crate) reset_start: usize,
    pub(crate) reasoning_start: usize,
    /// 此索引之前的图片和音视频不再进入模型上下文。
    pub(crate) media_start: usize,
    pub(crate) compact_end: usize,
    /// 继承摘要的局部裁剪不能移动原始请求的查找终点，否则新用户消息会挤掉旧摘要的依据。
    pub(crate) summary_end: usize,
    pub(crate) has_reset: bool,
    pub prompt_sequence: u64,
    pub job_sequence: u64,
    pub notices: Vec<SessionNotice>,
    /// 已经写进历史的运行时提醒：条目 key → 正文摘要。`None` 表示该条目从未注入。
    ///
    /// 由 transcript 重放得到，所以会话恢复后不会重复注入。压缩会重写可见历史，
    /// 那时整表清空，让下一次请求补一份全量的。
    pub reminder_digests: BTreeMap<String, String>,
    /// 最近一次有效主对话响应建立的上游上下文锚点；失效边界触发时清空。
    pub anchor: Option<ContextAnchor>,
    pub model_usage: BTreeMap<String, ModelUsage>,
    /// 只记协调者在当前群存续期间的调用；按日志顺序回放，退出冻结，新群重新累计。
    pub(crate) swarm_usage: BTreeMap<String, ModelUsage>,
    /// 工具执行耗时之和（毫秒）；手动 bash 与嵌套子调用不计入。
    pub tool_ms: u64,
    /// CLM 实验模式当前的工作上下文；原始 transcript 始终保留。
    pub clm_context: Option<String>,
    /// spawn 时快照的 agent preset 契约；普通会话与普通子代理为 `None`。
    pub agent: Option<super::entries::AgentSessionMeta>,
    pub(crate) swarm: Option<Box<crate::swarm::Commit>>,
    /// 当前持久目标快照；无目标或已清除为 `None`（回放自 `GoalChange` 条目）。
    pub goal: Option<super::entries::GoalSnapshot>,
    /// 当前目标已落库的续跑轮数；只统计 `goal_id` 匹配当前目标的 Message.goal 条目。
    pub goal_rounds_started: u32,
    /// 最近一条已落库对话轮次的结束原因（用于冷重启后在侧栏还原异常终态）；新轮开始时清零。
    pub last_finish_reason: Option<FinishReason>,
    /// 写入 `last_finish_reason` 对应日志条目的时间戳，避免后续元数据变更导致重启终态时间漂移。
    pub last_finish_at_ms: Option<u64>,
    /// 最近一次已持久化的子代理 `yield` 交付物；新一轮用户/代理输入写入时清零。
    pub last_yield: Option<PersistedYield>,
    pub(crate) delivery: super::delivery::DeliveryState,
    /// 顶层 Fusion 同时只允许一个执行搭档。异步交接直到报告送达 Lead 才收回。
    pub pending_sidekick: Option<String>,
    /// 当前交接的持久状态与最新证据投影。模型切换不会丢弃它。
    pub(crate) fusion_handoff: Option<super::entries::FusionHandoffRecord>,
    /// 最近一次已持久化的挂起/休眠记录；新一轮输入或重置时清零。
    pub last_suspend: Option<PersistedSuspend>,
    /// 已投影进 transcript 的疑似降智提醒波次（`wave_id` → transcript 下标），供同波原地更新与 Dismiss。
    pub(crate) degradation_waves: HashMap<String, usize>,
    /// 用户已点击 Dismiss 静音的降智波次集合（随会话持久化）。
    pub(crate) dismissed_degradation_waves: HashSet<String>,
    /// 回放阶段收集的尚未送达父模型的 `AgentResult` 通知；仅在 `finalize_replay` 转入 `notices`。
    pub(super) pending_agent_result_notices: Vec<SessionNotice>,
    /// 冷回放进行中：暂以字节长度估算历史 token，待 `finalize_replay` 仅对可见上下文执行一次精确分词。
    replaying: bool,
    pub last_entry_id: String,
}

use super::entries::ReviewTurn;

impl SessionState {
    pub(crate) fn turbo_active(&self) -> bool {
        self.turbo.as_ref().is_some_and(|s| s.phase.active())
    }
    pub(crate) fn count_tool_call_for_todo(&mut self) {
        self.tool_calls_since_todo = self.tool_calls_since_todo.saturating_add(1);
    }

    /// 到期且有未完成项时推进退避，返回本次提醒的任务数。
    pub(crate) fn take_todo_reminder(&mut self, config: &TodoConfig) -> Option<usize> {
        let interval = self
            .last_todo_reminder_interval
            .saturating_mul(2)
            .clamp(config.reminders_after, config.reminders_max_interval);
        if self.tool_calls_since_todo < interval {
            return None;
        }
        let open_items = self
            .todos
            .iter()
            .flat_map(|phase| &phase.items)
            .filter(|item| matches!(item.status, TodoStatus::Pending | TodoStatus::InProgress))
            .count();
        if open_items == 0 {
            return None;
        }
        self.tool_calls_since_todo = 0;
        self.last_todo_reminder_interval = interval;
        Some(open_items)
    }

    pub(crate) fn discard_agent_preview(&mut self, id: &str) {
        let keep = |notice: &SessionNotice| notice.agent_id.as_deref() != Some(id);
        self.notices.retain(keep);
        self.pending_agent_result_notices.retain(keep);
    }

    /// 只有显式开启的子输入是授权边界，不能把追加到收件箱或引导队列的消息当作新授权。
    pub(crate) fn child_turn(&self) -> Option<(&str, bool, Option<u32>)> {
        let mut consumed = 0u32;
        for entry in self.entries.iter().rev() {
            if let Some(super::entries::TurnCommit::Input { ask, max_turns }) = entry.turn() {
                return Some((
                    entry.id(),
                    *ask,
                    max_turns.map(|limit| limit.saturating_sub(consumed)),
                ));
            }
            if entry
                .message_entry()
                .is_some_and(|entry| entry.message.role == moc_llm::Role::Assistant)
            {
                consumed = consumed.saturating_add(1);
            }
        }
        None
    }
    pub(crate) fn transcript_mode(&self) -> crate::service::mode::Mode {
        let ask = self.session.is_subagent() && self.child_turn().is_some_and(|(_, ask, _)| ask);
        crate::service::mode::Mode::effective(
            self.plan_active,
            ask.then_some(moc_protocol::PromptMode::Ask),
        )
    }
    pub(crate) fn read_only_agent(&self) -> bool {
        self.agent.as_ref().is_some_and(|meta| meta.is_read_only())
    }
    pub(crate) fn retired_actor(&self) -> bool {
        self.agent.as_ref().is_some_and(|meta| meta.retired_actor())
    }
    /// 重写、派生或导出日志时才还原持久化记录；正文仍共享不可变存储。
    pub fn log_entries(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .map(super::stored::StoredEntry::to_entry)
            .collect()
    }

    /// 只认批准后首条提示。新会话的 sessionStart 插件可在批准记录后写入消息。
    pub(crate) fn pending_execution_id(&self, path: &str) -> Option<String> {
        use super::stored::StoredEntry;
        for entry in self.entries.iter().rev() {
            match entry {
                StoredEntry::Message {
                    entry,
                    user_input: Some(UserInput::Generated),
                    ..
                } if !entry.plan_execution => {}
                StoredEntry::Message { .. } => return None,
                StoredEntry::Other(entry) => match entry.as_ref() {
                    Entry::Plan {
                        plan_id,
                        path: approved,
                        status,
                        ..
                    } => {
                        return (*status == PlanStatus::Approved && approved == path)
                            .then(|| plan_id.clone());
                    }
                    Entry::ResetBoundary { .. } => return None,
                    _ => {}
                },
            }
        }
        None
    }

    pub(crate) fn is_opening_plan(&self, id: &str) -> bool {
        super::stored::opening_plan(&self.entries).is_some_and(|(plan_id, ..)| plan_id == id)
    }

    pub(crate) fn active_plan_run(&self) -> Option<&moc_protocol::PlanRun> {
        use moc_protocol::PlanRunStatus;
        self.plan_run.as_ref().filter(|run| {
            !matches!(
                run.status,
                PlanRunStatus::Completed | PlanRunStatus::Cancelled
            )
        })
    }

    pub(crate) fn executing_plan(&self) -> Option<(&PlanInfo, usize)> {
        let (plan, index) = self.plan_execution?;
        debug_assert!(plan < self.plans.len() && self.transcript[index].plan_execution);
        let plan = &self.plans[plan];
        (plan.status == PlanStatus::Approved).then_some((plan, index))
    }

    fn apply_plan_mode(&mut self, active: bool) {
        self.plan_active = active;
        self.session.plan_active = active;
        if active {
            return;
        }
        self.review = None;
        self.planning_strategy = Default::default();
        self.research = None;
        self.grill = GrillIntensity::Off;
        self.session.grill = GrillIntensity::Off;
        self.grill_decisions.clear();
        // 以模式切换为归档边界，重放旧日志时也不会复活上次待审的计划。
        self.session.pending_plans = 0;
        if self.plans.iter().any(|plan| plan.status.is_pending()) {
            for plan in Arc::make_mut(&mut self.plans).iter_mut() {
                if plan.status.is_pending() {
                    plan.status = PlanStatus::Archived;
                }
            }
        }
    }

    /// 旧会话的计划正文只留在原始日志，回放时把它投影为只读引用。
    fn record_plan_execution(&mut self, entry: &Entry) -> Option<moc_llm::Message> {
        let Entry::Message {
            message,
            user_input,
            ..
        } = entry
        else {
            unreachable!("只有计划执行消息带执行标记")
        };
        let (index, reference) = match user_input {
            Some(UserInput::PlanExecution(id)) => {
                (self.plans.iter().position(|p| p.plan_id == *id)?, None)
            }
            _ => message.content.with_parts(|parts| {
                let [moc_llm::ContentPart::Text(text)] = parts else {
                    return None;
                };
                let id = super::entries::legacy_plan_id(text)?;
                let index = self.plans.iter().position(|p| p.plan_id == id)?;
                let reference = moc_llm::Message::user_text(format!(
                    "Read the approved plan at {} in full.",
                    self.plans[index].path
                ));
                Some((index, Some(reference)))
            })?,
        };
        self.plan_execution = Some((index, self.transcript.len()));
        self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
        reference
    }

    /// 用户输入来源只记在日志中；按投影下标取回，旧记录没有此字段。
    pub(crate) fn user_input_source(&self, index: usize) -> Option<&super::entries::UserInput> {
        match &self.entries[self.transcript_log_indices[index]] {
            super::stored::StoredEntry::Message { user_input, .. } => user_input.as_ref(),
            super::stored::StoredEntry::Other(_) => None,
        }
    }

    /// 同批工具结果可能按调用顺序展示；回查证据和比较先后时使用原始日志顺序。
    pub(crate) fn log_index(&self, index: usize) -> usize {
        self.transcript_log_indices[index]
    }
    /// 当前可见历史在 `log_entries()` 中的最早下标；没有可见消息时返回 `None`。
    pub(crate) fn visible_log_start(&self) -> Option<usize> {
        let start = crate::compact::replay::visible_history_start(self);
        self.transcript_log_indices
            .get(start..)?
            .iter()
            .copied()
            .min()
    }

    /// 当前锚点覆盖到的最后一条 transcript 消息在 `log_entries()` 中的开区间上界；无锚点返回 `0`。
    pub(crate) fn anchor_log_end(&self) -> usize {
        let Some(anchor) = self.anchor.as_ref() else {
            return 0;
        };
        if anchor.transcript_len == 0 {
            return 0;
        }
        let end = anchor.transcript_len.min(self.transcript_log_indices.len());
        self.transcript_log_indices[..end]
            .iter()
            .copied()
            .max()
            .map_or(0, |idx| idx + 1)
    }

    pub(crate) fn review_revision(&self) -> bool {
        self.review_turn.is_some()
            && self.review.as_ref().is_some_and(|cp| {
                cp.contract == super::entries::ReviewContract::Evidence
                    && cp.step == moc_protocol::PlanReviewPhase::Revising
                    && cp.handoff.is_some()
            })
    }
    pub(crate) fn metadata(&self) -> SessionMetadata {
        SessionMetadata {
            session: self.session.clone(),
            engine: self.engine,
            plan_active: self.plan_active,
            grill: self.grill,
            permission: self.permission,
            model: self.model.clone(),
            prompt_sequence: self.prompt_sequence,
            has_history: !self.transcript.is_empty(),
            swarm: self.swarm_role(),
            isolated_swarm: self.swarm_member().is_some_and(|m| m.workspace.is_some()),
            read_only_agent: self.read_only_agent(),
            boost_root: self.boost.is_some(),
            turbo_root: self.turbo_active(),
            evidence_reviewer: crate::agents::plan_review::tracked(self.agent.as_ref()),
            review_revision: self.review_revision(),
            tool_policy: self
                .agent
                .as_ref()
                .and_then(|meta| meta.tool_policy.clone()),
            yield_schema: self
                .agent
                .as_ref()
                .and_then(|meta| meta.output_schema.clone())
                .map(Arc::new),
        }
    }

    /// 导出可随列表缓存持久化的累计用量投影，供 `session/usage` 与 `swarm/view` 复用。
    pub(crate) fn usage_snapshot(&self) -> SessionUsageSnapshot {
        SessionUsageSnapshot {
            model_usage: self.model_usage.clone(),
            swarm_usage: self.swarm_usage.clone(),
            tool_ms: self.tool_ms,
            swarm_member: self.swarm_member().cloned(),
        }
    }

    /// 从刚写入的 header 建立会话状态。
    pub fn new(header: Entry) -> Result<Self, CoreError> {
        let mut state = Self::begin_replay(header)?;
        state.finalize_replay();
        Ok(state)
    }

    /// 以回放模式从 header 初始化会话状态；调用方在推送完所有日志后必须调用 `finalize_replay`。
    pub(super) fn begin_replay(header: Entry) -> Result<Self, CoreError> {
        let Entry::Header {
            version,
            engine,
            permission,
            model,
            agent,
            ..
        } = &header
        else {
            return Err(CoreError::Session(
                t!("core.err.transcript_first_not_header").into_owned(),
            ));
        };
        if *version != 1 {
            return Err(CoreError::Session(
                t!("core.err.transcript_version", version = version).into_owned(),
            ));
        }
        let session = header
            .session_info(None)
            .ok_or_else(|| CoreError::Session(t!("core.err.header_no_info").into_owned()))?;
        let last_entry_id = header.id().to_owned();
        let mut state = Self {
            session,
            title_entry_id: None,
            title_provisional: false,
            title_automatic: false,
            manual_turns: 0,
            user_images: Arc::new(Vec::new()),
            entries: Arc::new(Vec::new()),
            transcript: Arc::new(Vec::new()),
            has_fusion: crate::config::model::is_fusion_selector(model),
            fusion_anchors: Arc::default(),
            history_turns: Arc::new(Vec::new()),
            transcript_log_indices: Arc::new(Vec::new()),
            transcript_positions: Arc::new(std::collections::HashMap::new()),
            transcript_ids_unique: true,
            transcript_token_counts: Arc::new(Vec::new()),
            transcript_token_encoding: moc_tok::Encoding::for_model(model),
            unfrozen_bytes: 0,
            engine: engine.engine(),
            plan_active: engine.legacy_enters_plan(),
            grill: GrillIntensity::Off,
            grill_decisions: Vec::new(),
            planning_strategy: Default::default(),
            research: None,
            plan_run: None,
            permission: *permission,
            model: model.clone(),
            // 以 plan 创建（旧持久模式或会话恢复）时，header 记录的就是会话自身模型。
            todos: Vec::new(),
            tool_calls_since_todo: 0,
            last_todo_reminder_interval: 0,
            plans: Arc::new(Vec::new()),
            reviews: Arc::default(),
            review: None,
            boost: None,
            turbo: None,
            boost_ended: false,
            boost_media: None,
            review_turn: None,
            plan_execution: None,
            child_calls: Arc::new(Vec::new()),
            child_calls_by_parent: Arc::new(std::collections::HashMap::new()),
            child_owners: Arc::default(),
            cancelled_children: HashMap::new(),
            ptc_state: BTreeMap::new(),
            ptc_state_bytes: 0,
            prompt_sequence: 0,
            job_sequence: 0,
            anchor: None,
            model_usage: BTreeMap::new(),
            swarm_usage: BTreeMap::new(),
            tool_ms: 0,
            summary: None,
            summary_model: None,
            summary_reminder: None,
            first_kept_id: None,
            projected_writes: Arc::default(),
            projected_write_token_counts: Arc::default(),
            wrapped_context_messages: Arc::new(HashMap::new()),
            context_start: 0,
            synthetic_rev: 0,
            reset_start: 0,
            reasoning_start: 0,
            media_start: 0,
            compact_end: 0,
            summary_end: 0,
            has_reset: false,
            clm_context: None,
            agent: agent.clone(),
            goal: None,
            swarm: None,
            goal_rounds_started: 0,
            last_finish_reason: None,
            last_finish_at_ms: None,
            last_yield: None,
            delivery: Default::default(),
            pending_sidekick: None,
            fusion_handoff: None,
            last_suspend: None,
            degradation_waves: HashMap::new(),
            dismissed_degradation_waves: HashSet::new(),
            pending_agent_result_notices: Vec::new(),
            notices: Vec::new(),
            reminder_digests: BTreeMap::new(),
            replaying: true,
            last_entry_id,
        };
        Arc::make_mut(&mut state.entries).push(super::stored::StoredEntry::new(header, None));
        Ok(state)
    }

    /// 重放 JSONL，并校验 parent 链是否连续。
    pub fn from_entries(entries: Vec<Entry>) -> Result<Self, CoreError> {
        let capacity = entries.len();
        let mut iter = entries.into_iter();
        let Some(first) = iter.next() else {
            return Err(CoreError::Session(
                t!("core.err.transcript_no_header").into_owned(),
            ));
        };
        let mut state = Self::begin_replay(first)?;
        if capacity > 1 {
            Arc::make_mut(&mut state.entries).reserve(capacity - 1);
        }
        for entry in iter {
            state.replay_entry(entry)?;
        }
        state.finalize_replay();
        Ok(state)
    }

    /// 冷回放收尾：恢复未送达的子代理终态通知，并按最终词表家族对可见历史执行一次精确分词。
    pub(super) fn finalize_replay(&mut self) {
        if !self.pending_agent_result_notices.is_empty() {
            self.notices.append(&mut self.pending_agent_result_notices);
        }
        if self.replaying {
            self.replaying = false;
            self.recompute_visible_token_counts();
        }
    }

    fn recompute_visible_token_counts(&mut self) {
        let counter = crate::compact::TokenCounter {
            encoding: self.transcript_token_encoding,
            protocol: None,
        };
        // 仅重算可见历史区间，不触碰已被压缩折叠或冻结归档的冷历史正文。
        let start = self.context_start.min(self.transcript.len());
        let counts = Arc::make_mut(&mut self.transcript_token_counts);
        for (idx, entry) in self.transcript.iter().enumerate().skip(start) {
            let msg = self
                .wrapped_context_messages
                .get(&idx)
                .cloned()
                .or_else(|| entry.context_message());
            counts[idx] = msg.as_ref().map_or(0, |message| {
                counter.entry_message_tokens(message, entry.response.as_ref())
            });
        }
        self.recompute_projected_write_tokens(counter);
    }

    /// 用日志重建投影时保留运行状态。压缩和重试可能重写历史，但不代表清单有进展。
    pub(super) fn replace_from_replay(&mut self, mut replayed: Self) {
        replayed.review_turn = self.review_turn.take();
        replayed.notices = std::mem::take(&mut self.notices);
        replayed.job_sequence = self.job_sequence;
        if replayed.todos == self.todos {
            replayed.tool_calls_since_todo = self.tool_calls_since_todo;
            replayed.last_todo_reminder_interval = self.last_todo_reminder_interval;
        }
        let runtime_errors: HashMap<String, String> = self
            .transcript
            .iter()
            .filter_map(|entry| {
                entry
                    .error
                    .as_ref()
                    .map(|err| (entry.id.clone(), err.clone()))
            })
            .collect();
        if !runtime_errors.is_empty() {
            let log_indices = Arc::clone(&replayed.transcript_log_indices);
            let transcript = Arc::make_mut(&mut replayed.transcript);
            let entries = Arc::make_mut(&mut replayed.entries);
            for (idx, item) in transcript.iter_mut().enumerate() {
                let Some(err) = runtime_errors.get(&item.id) else {
                    continue;
                };
                let mut cloned = (**item).clone();
                cloned.error = Some(err.clone());
                let updated = Arc::new(cloned);
                *item = Arc::clone(&updated);
                if let Some(&log_idx) = log_indices.get(idx)
                    && let Some(super::stored::StoredEntry::Message { entry, .. }) =
                        entries.get_mut(log_idx)
                {
                    *entry = updated;
                }
            }
        }
        *self = replayed;
    }

    pub(super) fn replay_entry(&mut self, entry: Entry) -> Result<(), CoreError> {
        entry.check_parent(&self.last_entry_id)?;
        self.apply_entry(entry);
        Ok(())
    }

    /// 把已写入的 entry 应用到会话状态。
    pub fn apply_entry(&mut self, entry: Entry) {
        self.apply_entry_with_error(entry, None);
    }

    /// 把已写入的 entry 应用到会话状态，并可选地为内存中的 `TranscriptEntry` 附着有界报错正文。
    pub(super) fn apply_entry_with_error(&mut self, entry: Entry, runtime_error: Option<String>) {
        let entry_at_ms = entry.at_ms();
        self.session.updated_at_ms = self.session.updated_at_ms.max(entry_at_ms);
        let mut projected = entry.transcript_entry().map(|mut projected| {
            if let Entry::Message {
                user_input: Some(UserInput::PlanExecution(id)),
                ..
            } = &entry
            {
                projected.plan_execution_start = self.is_opening_plan(id);
            }
            if projected.is_user_bubble() && projected.message.content.has_images() {
                let positions =
                    super::images::number(&mut projected.message, self.user_images.len());
                let index = self.transcript.len();
                Arc::make_mut(&mut self.user_images)
                    .extend(positions.into_iter().map(|part| (index, part)));
            }
            if let Some(error) = runtime_error.and_then(|raw| bound_runtime_error(&raw)) {
                projected.error = Some(error);
            }
            Arc::new(projected)
        });
        use super::entries::TurnCommit;
        self.delivery.apply(&entry, self.entries.len());
        match &entry {
            Entry::Header { .. } => {}
            Entry::Message {
                id,
                message,
                tool,
                finish_reason,
                bash,
                agent,
                agent_result,
                goal,
                reminder,
                job_notice,
                swarm_wake,
                user_input,
                turn,
                ..
            } => {
                if message.role == Role::Assistant {
                    self.cancelled_children.clear();
                }
                if matches!(
                    user_input,
                    Some(UserInput::Manual | UserInput::BeforeSkill(_))
                ) {
                    self.manual_turns += 1;
                }
                if matches!(
                    user_input,
                    Some(
                        super::entries::UserInput::Manual
                            | super::entries::UserInput::BeforeSkill(_)
                            | super::entries::UserInput::PlanExecution(_)
                    )
                ) {
                    self.review = None;
                    self.boost_ended = false;
                }
                if let Some(TurnCommit::Boost { checkpoint }) = turn.as_deref()
                    && (checkpoint.summary.task_id == *id
                        || self.boost.as_ref().is_some_and(|active| {
                            active.summary.task_id == checkpoint.summary.task_id
                        }))
                {
                    self.boost = Some(Arc::new((**checkpoint).clone()));
                }
                if let Some(TurnCommit::Turbo { summary }) = turn.as_deref()
                    && summary.task_id == *id
                {
                    self.turbo = Some(Arc::new((**summary).clone()));
                }
                // 提醒是模型内部状态，不是用户提示：算进 `prompt_sequence` 会让 prompt ID 错位。
                // goal 续跑轮与蜂群系统唤醒都是完整提示（需要独立 prompt_id 并清空上轮终态），照常计数。
                if (message.role == Role::User && bash.is_none() && reminder.is_none())
                    || swarm_wake.is_some()
                {
                    if agent.is_none() {
                        self.prompt_sequence = self.prompt_sequence.saturating_add(1);
                        // 有了第一条提示，引擎随即锁定。
                        self.session.engine_locked = true;
                    }
                    self.last_finish_reason = None;
                    self.last_finish_at_ms = None;
                    self.last_suspend = None;
                    self.last_yield = None;
                } else if job_notice.is_some() {
                    // 后台任务唤醒写入 JobNotice 后代表新一轮待处理上下文，需清空先前终态以便崩溃恢复判定。
                    self.last_finish_reason = None;
                    self.last_finish_at_ms = None;
                    self.last_suspend = None;
                } else if message.role == Role::Tool && *finish_reason != Some(FinishReason::Stop) {
                    // 工具执行进行中或刚结束但尚未形成本轮终态：清空先前遗留终态，便于崩溃恢复准确判定。
                    self.last_finish_reason = None;
                    self.last_finish_at_ms = None;
                    self.last_suspend = None;
                }
                if let Some(reason) = finish_reason {
                    if *reason == FinishReason::ToolCalls {
                        self.last_finish_reason = None;
                        self.last_finish_at_ms = None;
                        self.last_suspend = None;
                    } else {
                        self.last_finish_reason = Some(reason.clone());
                        self.last_finish_at_ms = Some(entry_at_ms);
                        // 最终答复落盘后若进程未及写入 End，冷加载也不能再发一次。
                        if self.replaying
                            && message.role == Role::Assistant
                            && matches!(reason, FinishReason::Stop | FinishReason::StopSequence)
                            && message.tool_calls().next().is_none()
                            && self.boost.as_ref().is_some_and(|cp| {
                                cp.summary.phase == moc_protocol::BoostPhase::Answer
                            })
                        {
                            self.boost = None;
                            self.boost_ended = true;
                        }
                    }
                }
                if matches!(turn.as_deref(), Some(TurnCommit::Candidate { .. })) {
                    self.last_finish_reason = None;
                    self.last_finish_at_ms = None;
                }
                if matches!(
                    turn.as_deref(),
                    Some(TurnCommit::Notifications { .. } | TurnCommit::ReviewReminder { .. })
                ) {
                    if let Some(context) = self.clm_context.as_mut() {
                        context.push('\n');
                        context.push_str(
                            &serde_json::to_string(message).expect("模型消息必须可序列化"),
                        );
                    }
                } else if let Some(meta) = agent_result {
                    if turn.is_none()
                        && self.pending_sidekick.as_deref() != Some(&meta.agent_id)
                        && let Some(notice) = replay_agent_result_notice(meta, &message.text())
                    {
                        self.pending_agent_result_notices.push(notice);
                    }
                } else if message.role == Role::Assistant
                    || reminder.as_ref().is_some_and(|stamp| {
                        stamp
                            .items
                            .iter()
                            .any(|item| item.key == crate::system_prompt::reminder::key::NOTICE)
                    })
                {
                    self.pending_agent_result_notices.clear();
                }
                // 只统计已落库且属于当前目标的轮次；其它目标或编辑前的旧轮不计。
                if let Some(meta) = goal
                    && self
                        .goal
                        .as_ref()
                        .is_some_and(|current| meta.goal_id == current.id)
                {
                    self.goal_rounds_started = self.goal_rounds_started.max(meta.round);
                }
                if let Some(stamp) = reminder {
                    for item in &stamp.items {
                        if item.key == crate::system_prompt::reminder::key::FUSION_REVIEW
                            && self.fusion_handoff.is_none()
                        {
                            // 兼容旧版只写提醒、没有 FusionHandoff 状态的交接记录。
                            self.pending_sidekick = None;
                        }
                        self.reminder_digests
                            .insert(item.key.clone(), item.digest.clone());
                    }
                }
                // 工具耗时随 transcript 持久化；手动 bash 与嵌套子调用不计入。
                if bash.is_none()
                    && let Some(duration_ms) = tool.as_ref().and_then(|tool| tool.duration_ms)
                {
                    self.tool_ms = self.tool_ms.saturating_add(duration_ms);
                }
            }
            Entry::Compaction {
                method,
                summary,
                first_kept_id,
                model,
                reminder,
                pruned_tokens,
                full,
                ..
            } => {
                self.pending_agent_result_notices.clear();
                self.compact_end = self.transcript.len();
                if full.unwrap_or(pruned_tokens.is_none()) || self.summary.is_none() {
                    self.summary_end = self.compact_end;
                }
                self.context_start = if method == "remote" {
                    self.reset_start
                } else {
                    first_kept_id
                        .as_ref()
                        .and_then(|id| {
                            if self.transcript_ids_unique {
                                self.transcript_positions.get(id).copied()
                            } else {
                                self.transcript.iter().position(|entry| &entry.id == id)
                            }
                        })
                        .unwrap_or(self.transcript.len())
                };
                if let Some(pruned) = *pruned_tokens {
                    // `shake` 只在原地裁剪旧工具结果，保留上游锚点并累加锚点前被裁掉的影子差值。
                    if let Some(anchor) = &mut self.anchor {
                        anchor.rewritten_tokens_removed =
                            anchor.rewritten_tokens_removed.saturating_add(pruned);
                    }
                } else {
                    self.anchor = None;
                }
                // 压缩重写了可见历史，旧提醒可能已经被摘要取代；清表让下一次请求补全量。
                self.reminder_digests.clear();
                if method == "remote" {
                    // 旧 remote 文本只记录文件操作，真正的摘要在已移除的加密载荷里。
                    // 作废它的截断边界，从最近 reset 重放原始历史，交给现有压缩管线处理。
                    self.first_kept_id = None;
                    self.summary_model = None;
                    self.summary_reminder = None;
                    self.summary = None;
                } else {
                    self.first_kept_id.clone_from(first_kept_id);
                    self.summary_model.clone_from(model);
                    let (body, mut snapshot) =
                        crate::compact::checkpoint::restore(summary, reminder.as_deref());
                    if matches!(method.as_str(), "eocc" | "grok_build")
                        && let Some(text) = &mut snapshot
                    {
                        crate::compact::grok_build::reminder::restore_plan_reference(self, text);
                    }
                    self.summary_reminder = snapshot;
                    self.summary = Some((method.clone(), body.to_owned()));
                }
                // 局部结果裁剪保留既有投影；折叠写入和重新摘要则须按本次检查点的边界重建。
                if pruned_tokens.is_none() {
                    let writes = crate::compact::tail::projected_writes(self, full.unwrap_or(true));
                    self.set_projected_writes(writes);
                }
                if !self.wrapped_context_messages.is_empty() {
                    let start = self.context_start;
                    Arc::make_mut(&mut self.wrapped_context_messages)
                        .retain(|&index, _| index >= start);
                }
                // 仅在真正生成摘要的完整压缩（排除 shake 原地裁剪与局部写折叠 full=false）且已接管后清理交接投影，
                // 避免在 Switch & Compact 或未生成摘要时提前丢掉交接上下文。
                if full.unwrap_or(pruned_tokens.is_none())
                    && let Some(handoff) = &mut self.fusion_handoff
                    && handoff.state == super::entries::FusionHandoffState::TakenOver
                    && handoff.context.is_some()
                {
                    handoff.context = None;
                }
                self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
            }
            Entry::ResetBoundary { .. } => {
                self.has_reset = true;
                self.plan_execution = None;
                self.reset_start = self.transcript.len();
                self.context_start = self.reset_start;
                self.reasoning_start = self.reset_start;
                self.media_start = self.reset_start;
                self.summary_end = self.reset_start;
                self.ptc_state.clear();
                self.ptc_state_bytes = 0;
                self.summary = None;
                self.summary_model = None;
                self.summary_reminder = None;
                self.first_kept_id = None;
                self.set_projected_writes(Arc::default());
                if !self.wrapped_context_messages.is_empty() {
                    Arc::make_mut(&mut self.wrapped_context_messages).clear();
                }
                self.clm_context = None;
                self.anchor = None;
                // 历史被重置，旧提醒不再生效。
                self.reminder_digests.clear();
                self.last_finish_reason = None;
                self.last_finish_at_ms = None;
                self.last_suspend = None;
                self.last_yield = None;
                self.pending_sidekick = None;
                self.fusion_handoff = None;
                self.swarm = None;
                self.boost = None;
                self.turbo = None;
                self.boost_ended = false;
                self.boost_media = None;
                self.swarm_usage.clear();
                self.pending_agent_result_notices.clear();
            }
            Entry::ReasoningBoundary { .. } => {
                self.reasoning_start = self.transcript.len();
                // 剥离旧思考块会改变下一轮实际重放的历史负载，作废旧上游锚点。
                self.anchor = None;
            }
            Entry::Boost { change, .. } => match change {
                super::entries::BoostChange::Advance(cp) => {
                    if self
                        .boost
                        .as_ref()
                        .is_some_and(|active| active.summary.task_id == cp.summary.task_id)
                    {
                        self.boost = Some(Arc::new((**cp).clone()));
                    }
                }
                super::entries::BoostChange::End { task, abandoned } => {
                    if self
                        .boost
                        .as_ref()
                        .is_some_and(|cp| cp.summary.task_id == *task)
                    {
                        self.boost = None;
                        self.boost_ended = true;
                        if *abandoned {
                            self.last_finish_reason = Some(FinishReason::Cancelled);
                            self.last_suspend = None;
                        }
                    }
                }
            },
            Entry::Turbo { summary, .. } => {
                if self.turbo.as_ref().is_some_and(|s| {
                    s.task_id == summary.task_id
                        && s.version <= summary.version
                        && (s.phase.active() || s.phase == summary.phase)
                }) {
                    self.turbo = Some(Arc::new((**summary).clone()));
                }
            }
            Entry::MediaBoundary { id, boost, .. } => {
                self.boost_media = boost.clone().map(|marker| (id.clone(), marker));
                self.media_start = self.transcript.len();
                self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
                self.anchor = None;
            }
            Entry::ClmContext { content, .. } => {
                self.clm_context = Some(content.clone());
                // CLM 整段重写当前上下文，不再满足基于旧锚点单调追加假设。
                self.anchor = None;
            }
            Entry::EngineChange {
                engine,
                plan_active,
                ..
            } => {
                // 新条目带权威 plan 投影；旧条目按持久模式值映射：`plan` 模式 =
                // Standard 引擎 + plan 模式，其余值 = 对应引擎且退出 plan。
                let next = engine.engine();
                let plan = plan_active.unwrap_or_else(|| engine.legacy_enters_plan());
                let engine_changed = self.engine != next;
                self.engine = next;
                self.session.engine = next;
                self.apply_plan_mode(plan);
                if engine_changed || next != SessionEngine::ClmExperimental {
                    self.clm_context = None;
                }
                if engine_changed {
                    self.anchor = None;
                }
            }
            Entry::AutonomyChange { autonomy, .. } => {
                self.session.autonomy = *autonomy;
            }
            Entry::FastModeChange { enabled, .. } => {
                self.session.fast_mode = *enabled;
            }
            Entry::WorktreeChange { cwd, worktree, .. } => {
                self.session.cwd = cwd.clone();
                self.session.worktree = worktree.clone();
            }
            Entry::PlanMode { active, .. } => self.apply_plan_mode(*active),
            Entry::PlanActivity { activity, .. } => {
                use super::entries::PlanActivity::*;
                match activity.as_ref() {
                    Strategy(s) => {
                        self.planning_strategy = *s;
                        self.research = None;
                    }
                    Research(r) => self.research = Some(r.clone()),
                    Run(r) if r.target_session_id == self.session.id => {
                        self.plan_run = Some(r.clone())
                    }
                    Run(_) => {}
                }
            }
            Entry::GrillChange { intensity, .. } => {
                let effective = if self.plan_active {
                    *intensity
                } else {
                    GrillIntensity::Off
                };
                self.grill = effective;
                self.session.grill = effective;
            }
            Entry::GrillDecisions { decisions, .. } => {
                if self.plan_active {
                    self.grill_decisions = decisions.clone();
                } else {
                    self.grill_decisions.clear();
                }
            }
            Entry::WorkflowActivated { .. } => {}
            Entry::SwarmCommit { commit, .. } => {
                if commit.summary.root_id == self.session.id {
                    if self
                        .swarm
                        .as_ref()
                        .is_none_or(|prior| prior.summary.swarm_id != commit.summary.swarm_id)
                    {
                        self.swarm_usage.clear();
                    }
                    self.swarm = Some(commit.clone());
                }
            }
            Entry::GoalChange { goal, .. } => {
                // 同一目标的连续变更（edit/phase 迁移）不清零轮数；
                // 新目标（id 不同）与清除墓碑才归零。
                let same_goal = self
                    .goal
                    .as_ref()
                    .is_some_and(|current| goal.as_ref().is_some_and(|next| next.id == current.id));
                self.goal = goal.clone();
                if !same_goal {
                    self.goal_rounds_started = 0;
                }
            }
            Entry::PermissionChange { permission, .. } => {
                self.permission = *permission;
                self.session.permission = *permission;
            }
            Entry::ModelChange { model, .. } => {
                // 真实发请求的模型（Fusion 的 lead 侧）没变时，用量基线仍然有效，
                // 只换 sidekick 不应重置它。
                if crate::config::model::is_fusion_selector(model) {
                    self.has_fusion = true;
                }
                let lead_changed = crate::config::model::request_selector(&self.model)
                    != crate::config::model::request_selector(model);
                self.model.clone_from(model);
                self.session.model.clone_from(model);
                if lead_changed {
                    self.anchor = None;
                }
                let next_encoding = moc_tok::Encoding::for_model(model);
                if next_encoding != self.transcript_token_encoding {
                    self.transcript_token_encoding = next_encoding;
                    if !self.replaying {
                        self.recompute_visible_token_counts();
                    }
                }
            }
            Entry::TitleChange {
                id,
                title,
                provisional,
                automatic,
                ..
            } => {
                self.session.title.clone_from(title);
                self.title_entry_id = Some(id.clone());
                self.title_provisional = *provisional;
                self.title_automatic = *automatic;
            }
            Entry::Todos { phases, .. } => {
                if self.todos != *phases {
                    self.todos.clone_from(phases);
                    self.tool_calls_since_todo = 0;
                    self.last_todo_reminder_interval = 0;
                    if self.has_reset && self.summary.is_none() {
                        self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
                    }
                }
            }
            Entry::Plan {
                plan_id,
                title,
                path,
                markdown,
                status,
                version,
                previous_plan_id,
                ..
            } => {
                // 状态变更条目只带自己关心的字段：批注与「上一版」保留已有投影，
                // 只有明确给出上一版时才覆盖，避免批准时把它们冲掉。
                let existing = self.plans.iter().find(|plan| plan.plan_id == *plan_id);
                let touches_approved = *status == PlanStatus::Approved
                    || existing.is_some_and(|plan| plan.status == PlanStatus::Approved);
                let annotations = existing
                    .map(|plan| plan.annotations.clone())
                    .unwrap_or_default();
                let previous_plan_id = previous_plan_id
                    .clone()
                    .or_else(|| existing.and_then(|plan| plan.previous_plan_id.clone()));
                let info = PlanInfo {
                    plan_id: plan_id.clone(),
                    title: title.clone(),
                    path: path.clone(),
                    markdown: markdown.clone(),
                    status: *status,
                    version: *version,
                    previous_plan_id,
                    annotations,
                };
                if let Some(existing) = Arc::make_mut(&mut self.plans)
                    .iter_mut()
                    .find(|plan| plan.plan_id == *plan_id)
                {
                    *existing = info;
                } else {
                    Arc::make_mut(&mut self.plans).push(info);
                }
                if touches_approved {
                    self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
                }
                self.session.pending_plans = self
                    .plans
                    .iter()
                    .filter(|plan| plan.status == PlanStatus::Submitted)
                    .count() as u32;
            }
            Entry::PlanReview { checkpoint, .. } => {
                let summary = &checkpoint.summary;
                let reviews = Arc::make_mut(&mut self.reviews);
                if let Some(last) = reviews
                    .last_mut()
                    .filter(|r| r.review_id == summary.review_id)
                {
                    *last = summary.clone();
                } else {
                    reviews.push(summary.clone());
                }
                if summary.phase == moc_protocol::PlanReviewPhase::Impossible {
                    Arc::make_mut(&mut self.plans).retain(|p| p.status != PlanStatus::Draft);
                }
                if checkpoint.owner == self.session.id {
                    self.review = Some(Arc::new((**checkpoint).clone()));
                }
            }
            Entry::PlanFeedback {
                plan_id,
                annotations,
                ..
            } => {
                if let Some(plan) = Arc::make_mut(&mut self.plans)
                    .iter_mut()
                    .find(|plan| plan.plan_id == *plan_id)
                {
                    if plan.status == PlanStatus::Approved {
                        self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
                    }
                    plan.annotations.clone_from(annotations);
                    plan.status = PlanStatus::Revised;
                }
                self.session.pending_plans = self
                    .plans
                    .iter()
                    .filter(|plan| plan.status == PlanStatus::Submitted)
                    .count() as u32;
            }
            Entry::ChildTool { call, .. } => {
                let owner = self
                    .transcript
                    .iter()
                    .rposition(|entry| {
                        matches!(entry.message.role, Role::Assistant | Role::User)
                            && entry.agent.is_none()
                            && entry.agent_result.is_none()
                    })
                    .filter(|&index| self.transcript[index].message.role == Role::Assistant);
                debug_assert_eq!(self.child_owners.len(), self.child_calls.len());
                let replaced = self.cancelled_children.remove(&call.id).filter(|&index| {
                    let old = &self.child_calls[index];
                    owner.is_some()
                        && self.child_owners[index].0 == owner
                        && old.parent_tool_call_id == call.parent_tool_call_id
                        && old.name == call.name
                        && old.arguments == call.arguments
                });
                let index = replaced.unwrap_or(self.child_calls.len());
                if call.status == moc_protocol::ToolStatus::Cancelled {
                    self.cancelled_children.insert(call.id.clone(), index);
                }
                if let Some(index) = replaced {
                    Arc::make_mut(&mut self.child_calls)[index] = call.clone();
                    Arc::make_mut(&mut self.child_owners)[index].1 = self.entries.len();
                } else {
                    Arc::make_mut(&mut self.child_owners).push((owner, self.entries.len()));
                    Arc::make_mut(&mut self.child_calls_by_parent)
                        .entry(call.parent_tool_call_id.clone())
                        .or_default()
                        .push(index);
                    Arc::make_mut(&mut self.child_calls).push(call.clone());
                }
            }
            Entry::PtcState { change, .. } => match change {
                PtcStateChange::Put { key, value } => {
                    if let Some(old) = self.ptc_state.insert(key.clone(), Arc::new(value.clone())) {
                        self.ptc_state_bytes -= ptc_value_bytes(key, &old);
                    }
                    self.ptc_state_bytes += ptc_value_bytes(key, value);
                }
                PtcStateChange::Delete { key } => {
                    if let Some(old) = self.ptc_state.remove(key) {
                        self.ptc_state_bytes -= ptc_value_bytes(key, &old);
                    }
                }
            },
            Entry::Usage {
                model,
                usage,
                active_ms,
                ttft_ms,
                outcome,
                ..
            } => {
                let request =
                    ModelUsage::from_entry(*usage, *active_ms, *ttft_ms, outcome.as_ref());
                self.model_usage
                    .entry(model.clone())
                    .or_default()
                    .merge(&request);
                if self.swarm.as_ref().is_some_and(|commit| {
                    commit.summary.phase != moc_protocol::methods::SwarmPhase::Off
                }) {
                    self.swarm_usage
                        .entry(model.clone())
                        .or_default()
                        .merge(&request);
                }
                // 兼容旧日志（无 `context_anchor` 字段）：仅当紧邻前一条是未带锚点的
                // 主对话成功响应且模型一致时，才用紧随其后的 `Entry::Usage` 恢复锚点，
                // 绝不被压缩摘要、prefire、失败重试等旁路请求的 `Entry::Usage` 污染。
                if usage.input_tokens > 0
                    && moc_shared::model::decision_usage_model(model).is_none()
                    && let Some(super::stored::StoredEntry::Message {
                        entry: prev,
                        context_anchor: None,
                        ..
                    }) = self.entries.last()
                    && prev.message.role == Role::Assistant
                    && let Some(meta) = prev.response.as_ref()
                    && matches!(
                        prev.finish_reason,
                        Some(
                            FinishReason::Stop
                                | FinishReason::ToolCalls
                                | FinishReason::Length
                                | FinishReason::ContentFilter
                        )
                    )
                    && crate::config::model::request_selector(model)
                        == crate::config::model::request_selector(&meta.model)
                {
                    let has_reasoning_block = prev.message.content.with_parts(|parts| {
                        parts
                            .iter()
                            .any(|part| matches!(part, moc_llm::ContentPart::Reasoning(_)))
                    });
                    let replayed_output_tokens = if has_reasoning_block {
                        usage.output_tokens
                    } else {
                        usage
                            .output_tokens
                            .saturating_sub(usage.reasoning_tokens.unwrap_or(0))
                    };
                    self.anchor = Some(ContextAnchor {
                        model: crate::config::model::request_selector(model).to_owned(),
                        input_tokens: usage.input_tokens,
                        replayed_output_tokens,
                        transcript_len: self.transcript.len(),
                        fixed_tokens: None,
                        estimated_input_tokens: None,
                        rewritten_tokens_removed: 0,
                        synthetic_rev: self.synthetic_rev,
                    });
                }
            }
            Entry::AgentYield {
                report,
                result,
                changes,
                candidate,
                at_ms,
                ..
            } => {
                if candidate.is_some() {
                    self.last_finish_reason = Some(FinishReason::Stop);
                    self.last_finish_at_ms = Some(*at_ms);
                }
                self.last_yield = Some(PersistedYield {
                    report: report.clone(),
                    result: result.clone(),
                    changes: changes.clone(),
                });
            }
            Entry::AgentDelivery {
                acknowledged,
                at_ms,
                ..
            } => {
                if !acknowledged {
                    self.last_finish_reason = Some(FinishReason::Stop);
                    self.last_finish_at_ms = Some(*at_ms);
                }
            }
            Entry::FusionAnchor { lead_entry_id, .. } => {
                Arc::make_mut(&mut self.fusion_anchors)
                    .push((self.transcript.len(), lead_entry_id.clone()));
            }
            Entry::FusionPending { agent_id, .. } => {
                if let Some(id) = agent_id {
                    self.discard_agent_preview(id);
                }
                self.pending_sidekick.clone_from(agent_id);
            }
            Entry::FusionHandoff {
                handoff_id,
                agent_id,
                lead_entry_id,
                state,
                context,
                ..
            } => {
                let active = matches!(
                    state,
                    super::entries::FusionHandoffState::Running
                        | super::entries::FusionHandoffState::Suspended
                        | super::entries::FusionHandoffState::Delivered
                );
                if active {
                    self.discard_agent_preview(agent_id);
                }
                let prev_context = self
                    .fusion_handoff
                    .as_ref()
                    .and_then(|handoff| handoff.context.as_deref());
                let context_changed = prev_context != context.as_deref();
                self.fusion_handoff = Some(super::entries::FusionHandoffRecord {
                    handoff_id: handoff_id.clone(),
                    agent_id: agent_id.clone(),
                    lead_entry_id: lead_entry_id.clone(),
                    state: *state,
                    context: context.clone(),
                });
                self.pending_sidekick = active.then(|| agent_id.clone());
                if context_changed {
                    self.anchor = None;
                }
                self.synthetic_rev = self.synthetic_rev.wrapping_add(1);
            }
            Entry::SessionSuspend {
                reason,
                detail,
                terminated_jobs,
                at_ms,
                ..
            } => {
                self.last_suspend = Some(PersistedSuspend {
                    reason: *reason,
                    detail: detail.clone(),
                    terminated_jobs: terminated_jobs.clone(),
                    at_ms: *at_ms,
                });
            }
            Entry::DegradationNotice { notice, .. } => {
                let dismissed =
                    notice.dismissed || self.dismissed_degradation_waves.contains(&notice.wave_id);
                if dismissed {
                    self.dismissed_degradation_waves
                        .insert(notice.wave_id.clone());
                }
                if let Some(&pos) = self.degradation_waves.get(&notice.wave_id) {
                    // 同波升级证据时原地更新既有条目，避免在对话流里堆叠多行。
                    if let Some(slot) = Arc::make_mut(&mut self.transcript).get_mut(pos) {
                        let mut updated = (**slot).clone();
                        let mut next = (**notice).clone();
                        next.dismissed = dismissed
                            || updated
                                .degradation
                                .as_ref()
                                .is_some_and(|old| old.dismissed);
                        updated.degradation = Some(next);
                        *slot = Arc::new(updated);
                    }
                    projected = None;
                } else {
                    if dismissed && let Some(item) = projected.as_mut() {
                        let mut updated = (**item).clone();
                        if let Some(deg) = updated.degradation.as_mut() {
                            deg.dismissed = true;
                        }
                        *item = Arc::new(updated);
                    }
                    self.degradation_waves
                        .insert(notice.wave_id.clone(), self.transcript.len());
                }
            }
            Entry::DegradationDismiss { wave_id, .. } => {
                self.dismissed_degradation_waves.insert(wave_id.clone());
                if let Some(&pos) = self.degradation_waves.get(wave_id)
                    && let Some(slot) = Arc::make_mut(&mut self.transcript).get_mut(pos)
                {
                    let mut updated = (**slot).clone();
                    if let Some(deg) = updated.degradation.as_mut() {
                        deg.dismissed = true;
                    }
                    *slot = Arc::new(updated);
                }
            }
        }
        let persisted_anchor = match &entry {
            Entry::Message {
                context_anchor: Some(anchor),
                ..
            } if anchor.input_tokens > 0 => Some((**anchor).clone()),
            _ => None,
        };
        if let Some(projected) = projected.as_ref() {
            let storage_bytes = crate::session::message_storage_bytes(&projected.message);
            self.unfrozen_bytes = self.unfrozen_bytes.saturating_add(storage_bytes);
            let reference = if projected.plan_execution {
                self.record_plan_execution(&entry)
            } else {
                None
            };
            let has_reference = reference.is_some();
            let needs_wrap = projected.bash.is_some()
                || projected.agent.is_some()
                || has_reference
                || projected.swarm_wake.is_some();
            let index = self.transcript.len();
            let tokens = if self.replaying {
                if needs_wrap
                    && let Some(message) = reference.or_else(|| projected.context_message())
                {
                    Arc::make_mut(&mut self.wrapped_context_messages).insert(index, message);
                }
                // 被压缩折叠的旧历史保留字节级保守估算供证据/护栏快速筛选；可见区间将在 finalize_replay 精确分词。
                if !projected.in_context() {
                    0
                } else {
                    (storage_bytes as u64 / 4).max(1)
                }
            } else {
                let counter = crate::compact::TokenCounter {
                    encoding: self.transcript_token_encoding,
                    protocol: None,
                };
                let context_msg = reference.or_else(|| projected.context_message());
                let tokens = context_msg.as_ref().map_or(0, |message| {
                    counter.entry_message_tokens(message, projected.response.as_ref())
                });
                if let Some(message) = context_msg
                    && needs_wrap
                {
                    Arc::make_mut(&mut self.wrapped_context_messages).insert(index, message);
                }
                tokens
            };
            Arc::make_mut(&mut self.transcript_token_counts).push(tokens);
            let is_tool = projected.message.role == Role::Tool;
            if Arc::make_mut(&mut self.transcript_positions)
                .insert(projected.id.clone(), self.transcript.len())
                .is_some()
            {
                self.transcript_ids_unique = false;
            }
            Arc::make_mut(&mut self.transcript_log_indices).push(self.entries.len());
            if let Some(mark) = super::history::TurnMark::new(self.transcript.len(), projected) {
                Arc::make_mut(&mut self.history_turns).push(mark);
            }
            Arc::make_mut(&mut self.transcript).push(Arc::clone(projected));
            if is_tool {
                self.order_tool_group();
            }
        }
        if let Some(persisted) = persisted_anchor {
            self.anchor = Some(ContextAnchor {
                model: persisted.model,
                input_tokens: persisted.input_tokens,
                replayed_output_tokens: persisted.replayed_output_tokens,
                transcript_len: self.transcript.len(),
                fixed_tokens: Some(persisted.fixed_tokens),
                estimated_input_tokens: Some(persisted.estimated_input_tokens),
                rewritten_tokens_removed: 0,
                synthetic_rev: self.synthetic_rev,
            });
        }
        self.last_entry_id = entry.id().to_owned();
        Arc::make_mut(&mut self.entries).push(super::stored::StoredEntry::new(entry, projected));
    }

    /// 把最近这组连续的工具结果按所属 assistant 的调用顺序排列。
    ///
    /// 工具结果在实际完成时即写入磁盘（并行批次里先完成的先提交），物理顺序是完成顺序；
    /// 模型协议要求结果顺序与调用顺序一致，因此只在内存投影里整理，物理日志不动。
    fn order_tool_group(&mut self) {
        let end = self.transcript.len();
        let mut start = end - 1;
        // 压缩与疑似降智展示条目不进入模型上下文，也不切断并行工具结果的配对组。
        while start > 0
            && (self.transcript[start - 1].message.role == Role::Tool
                || self.transcript[start - 1].compaction.is_some()
                || self.transcript[start - 1].degradation.is_some())
        {
            start -= 1;
        }
        let Some(owner) = start.checked_sub(1) else {
            return;
        };
        let order: Vec<&str> = self.transcript[owner]
            .message
            .content
            .tool_call_ids()
            .collect();
        if order.is_empty() {
            return;
        }
        let mut ranks = Vec::with_capacity(end - start);
        for entry in &self.transcript[start..end] {
            if entry.compaction.is_some() || entry.degradation.is_some() {
                ranks.push(None);
                continue;
            }
            let Some(result_id) = entry.message.content.tool_result_ids().next() else {
                return;
            };
            let Some(rank) = order.iter().position(|id| *id == result_id) else {
                return;
            };
            ranks.push(Some(rank));
        }
        if ranks.iter().flatten().is_sorted() {
            return;
        }
        // 组内元素很少（一次并行批次），选择排序比建置换更直白。
        for offset in 0..ranks.len() {
            if ranks[offset].is_none() {
                continue;
            }
            let mut best = offset;
            for candidate in offset + 1..ranks.len() {
                if ranks[candidate].is_some() && ranks[candidate] < ranks[best] {
                    best = candidate;
                }
            }
            if best != offset {
                ranks.swap(offset, best);
                if self.summary.is_some() && self.first_kept_id.is_some() {
                    if self.context_start == start + offset {
                        self.context_start = start + best;
                    } else if self.context_start == start + best {
                        self.context_start = start + offset;
                    }
                }
                Arc::make_mut(&mut self.transcript).swap(start + offset, start + best);
                Arc::make_mut(&mut self.transcript_log_indices).swap(start + offset, start + best);
                if self.transcript_ids_unique {
                    let positions = Arc::make_mut(&mut self.transcript_positions);
                    positions.insert(self.transcript[start + offset].id.clone(), start + offset);
                    positions.insert(self.transcript[start + best].id.clone(), start + best);
                }
                Arc::make_mut(&mut self.transcript_token_counts).swap(start + offset, start + best);
            }
        }
    }

    pub(super) fn replace_content(&mut self, index: usize, content: moc_llm::MessageContent) {
        let log_index = self.transcript_log_indices[index];
        debug_assert_eq!(self.transcript[index].id, self.entries[log_index].id());
        let super::stored::StoredEntry::Message { entry, .. } =
            &mut Arc::make_mut(&mut self.entries)[log_index]
        else {
            unreachable!("消息投影只能指向日志中的消息条目")
        };
        let projected = &mut Arc::make_mut(&mut self.transcript)[index];
        let mut replacement = (**projected).clone();
        replacement.message.content = content;
        *projected = Arc::new(replacement);
        *entry = Arc::clone(projected);
        // 归档只替换存储介质，旧计划正文对应的简短引用仍须保留。
        if !projected.plan_execution && self.wrapped_context_messages.contains_key(&index) {
            Arc::make_mut(&mut self.wrapped_context_messages).remove(&index);
        }
    }

    /// 更新 `projected_writes` 并同步按当前词表家族缓存每条投影消息的 token 数。
    pub(crate) fn set_projected_writes(&mut self, writes: Arc<[(usize, moc_llm::Message)]>) {
        self.projected_writes = writes;
        if self.replaying {
            self.projected_write_token_counts = Arc::default();
            return;
        }
        let counter = crate::compact::TokenCounter {
            encoding: self.transcript_token_encoding,
            protocol: None,
        };
        self.recompute_projected_write_tokens(counter);
    }

    fn recompute_projected_write_tokens(&mut self, counter: crate::compact::TokenCounter) {
        if self.projected_writes.is_empty() {
            self.projected_write_token_counts = Arc::default();
            return;
        }
        let counts: Vec<u64> = self
            .projected_writes
            .iter()
            .map(|(index, message)| {
                let entry = &self.transcript[*index];
                counter.entry_message_tokens(message, entry.response.as_ref())
            })
            .collect();
        self.projected_write_token_counts = counts.into();
    }

    /// 读取指定 transcript 条目的模型视图消息：带包装文本且已缓存时 O(1) 复用，否则回退即时构造。
    pub(crate) fn context_message(&self, index: usize) -> Option<moc_llm::Message> {
        let entry = self.transcript.get(index)?;
        let mut message = sanitize_context_message(
            entry,
            self.wrapped_context_messages.get(&index),
            self.suspended_wait_at(index),
        )?;
        if index < self.media_start {
            crate::compact::images::omit_media(&mut message);
        }
        Some(message)
    }

    pub(crate) fn suspended_wait_at(&self, index: usize) -> bool {
        use super::entries::ToolRecovery;
        if !self.has_fusion {
            return false;
        }
        let entry = &self.transcript[index];
        let Some(tool) = entry
            .tool
            .as_ref()
            .filter(|tool| tool.status == moc_protocol::ToolStatus::Cancelled)
        else {
            return false;
        };
        let log_index = self.transcript_log_indices[index];
        let recovery = self.entries[log_index].recovery();
        if matches!(
            recovery,
            Some(ToolRecovery::OutcomeUnknown | ToolRecovery::NotDispatched)
        ) {
            return false;
        }
        let Some(owner) = super::stored::StoredEntry::tool_owner(&self.entries[..log_index]) else {
            return false;
        };
        let mut calls = owner
            .message
            .tool_calls()
            .filter(|call| call.id == tool.tool_call_id);
        let mut results = entry.message.tool_results();
        let (Some(call), None, Some(result), None) =
            (calls.next(), calls.next(), results.next(), results.next())
        else {
            return false;
        };
        matches!(
            ToolRecovery::for_result(call, result, tool, recovery),
            Some(ToolRecovery::Suspended { .. })
        )
    }

    /// 查看归档消息后不让其完整解码副本永久驻留；近期未归档正文保持热数据。
    pub(super) fn cool_content(&mut self, index: usize) {
        if self.transcript[index]
            .message
            .content
            .archive_cache_loaded()
        {
            let content = self.transcript[index].message.content.cold_clone();
            self.replace_content(index, content);
        }
    }

    /// 按父调用定位 execute 内的实际操作，保留日志中的先后顺序。
    pub(crate) fn children_of(
        &self,
        owner: usize,
        parent: &str,
    ) -> impl DoubleEndedIterator<Item = (usize, &moc_protocol::TranscriptChildCall)> {
        self.child_calls_by_parent
            .get(parent)
            .into_iter()
            .flatten()
            .filter(move |&&index| self.child_owners[index].0 == Some(owner))
            .map(|&index| {
                debug_assert!(index < self.child_calls.len());
                (self.child_owners[index].1, &self.child_calls[index])
            })
    }
    #[cfg(test)]
    pub(crate) fn child_call_indices(
        &self,
        parents: &std::collections::HashSet<&str>,
        limit: usize,
    ) -> Vec<usize> {
        let mut indices: Vec<_> = parents
            .iter()
            .filter_map(|parent| self.child_calls_by_parent.get(*parent))
            .flat_map(|indices| indices.iter().take(limit).copied())
            .collect();
        indices.sort_unstable();
        indices.truncate(limit);
        debug_assert!(indices.iter().all(|index| *index < self.child_calls.len()));
        indices
    }

    pub(crate) fn transcript_position(&self, id: &str) -> Option<usize> {
        if !self.transcript_ids_unique {
            return self.transcript.iter().rposition(|entry| entry.id == id);
        }
        let position = self.transcript_positions.get(id).copied()?;
        debug_assert!(position < self.transcript.len());
        debug_assert_eq!(self.transcript[position].id, id);
        Some(position)
    }

    /// 当前会话的最新元信息。
    pub fn session_info(&self) -> SessionInfo {
        self.session.clone()
    }
}

/// 生成模型可见消息并清洗内部 Fusion 恢复标记（供重放、摘要和压缩归档共用）。
pub(crate) fn sanitize_context_message(
    entry: &TranscriptEntry,
    wrapped: Option<&moc_llm::Message>,
    suspended: bool,
) -> Option<moc_llm::Message> {
    if suspended {
        let Some(result) = entry.message.tool_results().next() else {
            return entry.context_message();
        };
        return Some(moc_llm::Message::tool_result(
            &result.tool_call_id,
            "Work paused before completion.",
            false,
        ));
    }
    if let Some(message) = wrapped {
        return Some(message.clone());
    }
    entry.context_message()
}

/// 从持久化的 `AgentResult` 条目重建尚未送达父模型的通知文本（严格英文，供冷重启恢复）。
fn replay_agent_result_notice(
    meta: &moc_protocol::methods::AgentResultMeta,
    report: &str,
) -> Option<SessionNotice> {
    let label = match meta.status {
        moc_protocol::methods::AgentStatus::Completed => "completed",
        moc_protocol::methods::AgentStatus::Stopped => "stopped",
        moc_protocol::methods::AgentStatus::Failed => "failed",
        _ => return None,
    };
    let trimmed = report.trim();
    let suffix = if trimmed.is_empty() {
        String::new()
    } else if let Some((idx, _)) = trimmed.char_indices().nth(500) {
        format!(
            ": {}… (truncated; inspect child session for full output)",
            &trimmed[..idx]
        )
    } else {
        format!(": {trimmed}")
    };
    Some(SessionNotice::agent(
        &meta.agent_id,
        format!(
            "Subagent \"{}\" ({}) {label}{suffix}",
            meta.title, meta.agent_id
        ),
    ))
}

/// 规范化进程内保留的提示报错正文：去首尾空白并限制字节上限，避免异常巨型报文常驻内存。
fn bound_runtime_error(raw: &str) -> Option<String> {
    const MAX_RUNTIME_ERROR_BYTES: usize = 8 * 1024;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= MAX_RUNTIME_ERROR_BYTES {
        return Some(trimmed.to_owned());
    }
    let mut end = MAX_RUNTIME_ERROR_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + '…'.len_utf8());
    out.push_str(trimmed[..end].trim_end());
    out.push('…');
    Some(out)
}

#[cfg(test)]
mod tests;
