//! 会话共享生命周期方法：订阅附着（`session/attach` / `session/detach`）、
//! 统一交互结算（`session/interaction_reply`）、工作区状态推送（`session/status_updated`）、
//! 慢订阅重同步通知（`session/subscription_lagged`）与运行时能力更新（`client/update_capabilities`）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::agent::{AgentInfo, SuspendReasonKind, ToolProgressRow};
use super::ask::{AskParams, AskResult};
use super::btw::BtwResult;
use super::initialize::ClientCapabilities;
use super::job::JobInfo;
use super::permission::{PermissionRequestParams, PermissionResult};
use super::session::{PlanPageParams, RedoPageParams, SessionInfo, SessionLoadPageResult};
use super::skills::{SkillsCompactAction, SkillsCompactResult};
use super::update::ToolPreviewContent;
use crate::FinishReason;
use crate::method::{ClientRequest, Method, ServerNotification};

/// Core 托管的长操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Prompt,
    Retry,
    Bash,
    Compact,
    Reask,
    PlanApprove,
    Btw,
    SkillsCompact,
    PluginCommand,
}

/// Core 托管操作的当前阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    Queued,
    Running,
    WaitingInteraction,
    Compacting,
    Completed,
    Cancelled,
    Failed,
}

/// 历史重写原因；在线观察者收到 `HistoryReset` 后按需重同步快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HistoryResetReason {
    Rewind,
    Redo,
    Reask,
    Compacted,
}

/// 正在执行的模型请求自动重试倒计时快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveRetryNotice {
    pub message: String,
    pub retry_in_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at_ms: u64,
}

/// 供应商调度门禁排队原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProviderWaitKind {
    /// 共享限流冷却中（带预计剩余等待毫秒数）。
    Cooldown,
    /// 供应商并发槽位已满，排队等待空位。
    Concurrency,
    /// 冷却结束后单探针在飞，排队等待探活确认。
    Probing,
}

/// 正在供应商调度门禁中排队等待许可的运行态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveProviderWait {
    pub provider: String,
    pub kind: ProviderWaitKind,
    /// 预计剩余等待毫秒数（冷却态有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    /// 当前在飞请求数（并发/探活排队态有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<u32>,
    /// 当前有效并发上限（并发/探活排队态有效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// 供不支持结构化渲染的前端直接展示的精简说明。
    pub message: String,
    pub at_ms: u64,
}

/// 正在进行中的循环护栏或慢请求提示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveGuardNotice {
    pub message: String,
    pub terminal: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transient: bool,
}

/// 尚未落库的运行中工具调用状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LiveToolStatus {
    /// 正在流式生成参数预览，尚未进入正式执行。
    Previewing,
    /// 工具已进入执行阶段。
    Running,
}

/// 尚未落库或正在运行中的工具调用快照（含流式预览与进度行）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveToolSnapshot {
    pub tool_call_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub arguments: String,
    pub status: LiveToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<ToolPreviewContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress: Vec<ToolProgressRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    /// 首次出现的会话事件序号，用于与未提交正文/思考按原顺序恢复。
    #[serde(default)]
    pub sequence: u64,
}

/// 尚未提交的正文或思考块；delta 中保存该块的累计全文，不合并不同身份的块。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveAssistantBlock {
    pub id: String,
    pub sequence: u64,
    pub delta: super::update::AssistantDelta,
}
/// 正在执行的主操作投影（用于 `session/attach` 恢复未落库状态）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LiveOperationSnapshot {
    pub operation_id: String,
    pub kind: OperationKind,
    pub phase: OperationPhase,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pending_text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pending_reasoning: String,
    /// 带稳定身份的未提交块，按首次出现顺序排列。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_blocks: Vec<LiveAssistantBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_connecting: Vec<String>,
    /// 自动收回异步交接时等待的 Sidekick；显式等待仍走工具进度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fusion_wait: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_notice: Option<LiveRetryNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_wait: Option<LiveProviderWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_notice: Option<LiveGuardNotice>,
    /// 当前轮持续推理截止时间（RFC 3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_deadline: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persistent_local: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_tools: Vec<LiveToolSnapshot>,
}

/// 最近一次已完成操作的有限终态摘要；正文归入持久化历史或旁路投影。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OperationOutcomeSummary {
    pub operation_id: String,
    pub kind: OperationKind,
    pub phase: OperationPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub finished_at_ms: u64,
}

/// 旁路问答单轮状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BtwTurnStatus {
    Waiting,
    Generating,
    Done,
    Cancelled,
    Failed,
}

/// Core 内存中保留的有界旁路问答轮次投影（`btw` 不写入 JSONL，靠它跨断线恢复完整问答）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BtwTurnSnapshot {
    pub operation_id: String,
    pub request_id: u64,
    pub question: String,
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub reasoning: String,
    pub status: BtwTurnStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<BtwResult>,
}

/// 全局技能摘要压缩阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkillsCompactStatePhase {
    Preparing,
    Generating,
    Committing,
    Cleaning,
    Done,
    Cancelled,
    Failed,
}

/// 全局 `skills/compact` 投影快照与进度载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SkillsCompactSnapshot {
    pub operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub action: SkillsCompactAction,
    pub phase: SkillsCompactStatePhase,
    #[serde(default)]
    pub completed: usize,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub skipped: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<SkillsCompactResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Core 持有的待处理交互载荷。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InteractionPayload {
    Ask { params: AskParams },
    Permission { params: PermissionRequestParams },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    InteractionPayload,
    tag = "kind",
    deny_unknown = false,
    variants = [
        "ask" => Ask { params: req },
        "permission" => Permission { params: req },
    ]
);

/// Core 持有的一条待处理用户交互记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PendingInteraction {
    pub interaction_id: String,
    /// 挂载展示的会话 ID（主会话交互为自身；子代理交互上浮到顶层根会话）。
    pub session_id: String,
    /// 实际发起该交互的会话 ID（主会话时与 `session_id` 相同，子代理时为子代理会话 ID）。
    pub source_session_id: String,
    pub operation_id: String,
    pub created_at_ms: u64,
    pub payload: InteractionPayload,
}

/// 正常作答的结构化答案载荷。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InteractionAnswer {
    Ask { result: AskResult },
    Permission { result: PermissionResult },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    InteractionAnswer,
    tag = "kind",
    deny_unknown = false,
    variants = [
        "ask" => Ask { result: req },
        "permission" => Permission { result: req },
    ]
);

/// 交互结算形态：区分正常作答、用户跳过/取消与前端能力不支持。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InteractionResolution {
    Answered {
        answer: InteractionAnswer,
    },
    Dismissed,
    Cancelled,
    Unavailable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    InteractionResolution,
    tag = "status",
    deny_unknown = false,
    variants = [
        "answered" => Answered { answer: req },
        "dismissed" => Dismissed,
        "cancelled" => Cancelled,
        "unavailable" => Unavailable { reason: opt },
    ]
);

/// `session/interaction_reply`：向 Core 提交结构化交互结算。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionInteractionReply;

impl Method for SessionInteractionReply {
    const NAME: &'static str = "session/interaction_reply";
    type Params = SessionInteractionReplyParams;
    type Result = SessionInteractionReplyResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionInteractionReply {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInteractionReplyParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub interaction_id: String,
    pub resolution: InteractionResolution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInteractionReplyResult {
    /// 本次回复是否成为该交互的唯一有效结算。
    pub settled: bool,
    /// 交互已由其他连接或取消路径先行结算。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_settled: bool,
}

/// `session/attach` 的访问模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionAttachMode {
    /// 请求控制权（写租约 + 允许取消/回复交互/发提示）。
    #[default]
    Control,
    /// 仅只读观察（不抢写租约，不允许提交控制动作）。
    Observe,
}

/// `session/attach`：订阅会话实时事件并原子获取同一游标时刻的冻结快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionAttach;

impl Method for SessionAttach {
    const NAME: &'static str = "session/attach";
    type Params = SessionAttachParams;
    type Result = SessionAttachResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionAttach {}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionAttachParams {
    pub session_id: String,
    #[serde(default)]
    pub mode: SessionAttachMode,
    /// 请求 `Control` 但无法取得写租约时，自动降级为只读 `Observe` 订阅而非报错。
    #[serde(default)]
    pub fallback_observe: bool,
    /// 是否包含同一时点的历史页；`false` 仅获取运行态投影并建立订阅。
    #[serde(default = "default_true")]
    pub include_history: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_message_bytes: Option<u32>,
    #[serde(default)]
    pub full_messages: bool,
    /// Web 对话历史的按需工具投影；不改变订阅或快照游标。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_page: Option<RedoPageParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_page: Option<PlanPageParams>,
    /// 是否一并采集上下文占用、插件清单与 MCP 状态，减少首次附着时的串行往返。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_side_data: bool,
}

/// 会话挂起或中断后尚未完成的可恢复工作摘要（供前端提示一键继续）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RecoverableWorkSummary {
    /// 主会话当前回合是否处于挂起/未正常结束状态。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_suspended: bool,
    /// 可恢复挂起或崩溃中断的子代理数量。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub suspended_agents: u32,
    /// 是否存在处于活跃态但暂停续跑的会话目标。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active_goal: bool,
    /// 运行中的蜂群是否因暂停或进程重启而解除调度与监控布防（无挂起工蜂时仍需提示恢复）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub swarm_paused: bool,
    /// 主导挂起原因（用于向用户说明为何停在此处）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SuspendReasonKind>,
}

/// 同一一致性边界冻结的完整会话快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSnapshot {
    pub session: SessionInfo,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<super::QueueSnapshot>,
    /// 与流式输出分离。生成结束后，收尾和交接期间仍有主操作。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Box<SessionLoadPageResult>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_operation: Option<LiveOperationSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<OperationOutcomeSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub btw_turns: Vec<BtwTurnSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_interactions: Vec<PendingInteraction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<JobInfo>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub job_outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_compact: Option<SkillsCompactSnapshot>,
    /// 挂起/中断后的可恢复工作摘要；无可恢复项或当前仍在运行时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recoverable: Option<RecoverableWorkSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<super::SwarmSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost: Option<super::BoostSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turbo: Option<super::TurboSummary>,
    /// 当前会话是否存在尚未收回或未接管的 Fusion 搭档交接。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fusion_pending: bool,
    /// 当前 Plan 周期内累计的访谈决策短签（`include_history = false` 时亦可独立同步）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grill_decisions: Vec<super::plan::GrillDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan_reviews: Vec<super::PlanReviewSummary>,
    /// 附带采集的上下文占用摘要（仅在 `include_side_data` 为真且采集成功时返回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<super::session::ContextUsageResult>,
    /// 附带采集的项目插件列表（仅在 `include_side_data` 为真且采集成功时返回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<super::plugin::PluginInfo>>,
    /// 附带采集的 MCP 运行态快照（仅在 `include_side_data` 为真且采集成功时返回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_status: Option<super::mcp::McpStatusSnapshot>,
}

/// 冻结快照传输封装：小快照直接内联，大快照复用 `session/history` 的 `read`/`close` 分块读取。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(rename = "SessionAttachSnapshotPayload")
)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionAttachSnapshotPayload<T = Box<SessionSnapshot>> {
    Inline {
        snapshot: T,
    },
    /// `data` 与后续 `session/history(read)` 块按序拼接后反序列化为 `SessionSnapshot`。
    Chunk {
        transfer_id: String,
        offset: u64,
        data: String,
        next_offset: Option<u64>,
    },
}

impl<'de, T: serde::de::DeserializeOwned> serde::Deserialize<'de>
    for SessionAttachSnapshotPayload<T>
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (tag, mut map) =
            crate::methods::tagged_de::deserialize_object_and_tag(deserializer, "type")?;
        let result = match tag.as_str() {
            "inline" => (|| {
                let snapshot = crate::methods::tagged_de::take_required(&mut map, "snapshot")?;
                crate::methods::tagged_de::ensure_empty(&map, &["snapshot"])?;
                Ok(Self::Inline { snapshot })
            })(),
            "chunk" => (|| {
                let transfer_id =
                    crate::methods::tagged_de::take_required(&mut map, "transfer_id")?;
                let offset = crate::methods::tagged_de::take_required(&mut map, "offset")?;
                let data = crate::methods::tagged_de::take_required(&mut map, "data")?;
                let next_offset = crate::methods::tagged_de::take_default(&mut map, "next_offset")?;
                crate::methods::tagged_de::ensure_empty(
                    &map,
                    &["transfer_id", "offset", "data", "next_offset"],
                )?;
                Ok(Self::Chunk {
                    transfer_id,
                    offset,
                    data,
                    next_offset,
                })
            })(),
            other => Err(crate::methods::tagged_de::unknown_variant(
                other,
                &["inline", "chunk"],
            )),
        };
        result.map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(rename = "SessionAttachResult")
)]
#[serde(
    deny_unknown_fields,
    bound(deserialize = "T: serde::de::DeserializeOwned")
)]
pub struct SessionAttachResult<T = Box<SessionSnapshot>> {
    pub subscription_id: String,
    pub epoch: u64,
    pub seq: u64,
    pub read_only: bool,
    pub snapshot: SessionAttachSnapshotPayload<T>,
}

/// `session/detach`：注销本连接的会话订阅，不影响正在执行的 Core 操作与写租约。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionDetach;

impl Method for SessionDetach {
    const NAME: &'static str = "session/detach";
    type Params = SessionDetachParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for SessionDetach {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDetachParams {
    pub session_id: String,
    pub subscription_id: String,
}

/// `session/subscription_lagged`：订阅队列溢出被注销，提示前端仅重附着该会话。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSubscriptionLagged;

impl Method for SessionSubscriptionLagged {
    const NAME: &'static str = "session/subscription_lagged";
    type Params = SessionSubscriptionLaggedParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ServerNotification for SessionSubscriptionLagged {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSubscriptionLaggedParams {
    pub session_id: String,
    pub subscription_id: String,
    pub epoch: u64,
    pub expected_seq: u64,
    pub latest_seq: u64,
}

/// 会话简要运行态（供侧栏感知未打开会话）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionRunState {
    #[default]
    Idle,
    Running,
    WaitingInteraction,
    Deleted,
}

/// 会话当前阻塞等待人工处理的具体类别（优先级：`Permission > Browser > Ask > Plan`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionWaitingKind {
    Permission,
    Browser,
    Ask,
    Plan,
}

/// 会话运行态的细分子阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionActivityKind {
    Working,
    Retrying,
    RateLimited,
    Queued,
    Compacting,
}

/// 最近一次主操作或冷扫描持久化的精简终态摘要（供侧栏感知失败、护栏停止与取消）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionOutcomeStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub phase: OperationPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// 供侧栏展示的精简蜂群状态（仅含阶段、暂停标记与人数脉冲，不含名册与消息）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSwarmStatus {
    pub phase: super::SwarmPhase,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    #[serde(default)]
    pub pulse: super::SwarmPulse,
}

/// 单个会话带单调版本号的简要运行状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionStatusSummary {
    pub session_id: String,
    /// 按 `session_id` 单调递增的状态版本，防止晚返回的 `session/list` 覆盖较新通知。
    pub version: u64,
    pub state: SessionRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_operation_kind: Option<OperationKind>,
    /// 当前主操作的开始时间，运行中的进度更新不改变此值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_operation_started_at_ms: Option<u64>,
    #[serde(default)]
    pub pending_interactions: u32,
    #[serde(default)]
    pub pending_plans: u32,
    /// 当前最高优先级的待人工处理类别（含待审计划与浏览器人工暂停）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_kind: Option<SessionWaitingKind>,
    /// 浏览器当前是否处于等待人工介入态（登录、验证码、2FA 等）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser_waiting: bool,
    /// 运行态下的细分子阶段（重试中 / 压缩中 / 常规工作）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_kind: Option<SessionActivityKind>,
    /// 自动重试时的当前尝试序号（1 起）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_attempt: Option<u32>,
    /// 自动重试时的最大尝试次数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_max_attempts: Option<u32>,
    /// 最近一次已完成主操作或持久化回放的精简终态（失败/护栏停止/取消）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<SessionOutcomeStatus>,
    /// 根会话关联蜂群的精简运行态（不覆盖协调者自身的 `state`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SessionSwarmStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
}
/// `session/status_updated`：工作区会话简要状态推送。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStatusUpdated;

impl Method for SessionStatusUpdated {
    const NAME: &'static str = "session/status_updated";
    type Params = SessionStatusSummary;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ServerNotification for SessionStatusUpdated {}

/// `client/update_capabilities`：连接建立后更新动态协商出的客户端能力（供 `moc-acp` 等桥接使用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientUpdateCapabilities;

impl Method for ClientUpdateCapabilities {
    const NAME: &'static str = "client/update_capabilities";
    type Params = ClientUpdateCapabilitiesParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for ClientUpdateCapabilities {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ClientUpdateCapabilitiesParams {
    pub capabilities: ClientCapabilities,
}

/// `session/continuation_hold`：声明本控制连接在目标会话上有待发的本地排队提示（如 `/ask` 或排队的后续提示），
/// 请求 Core 在当前主操作收尾时先让出主槽位，不立即原子交接给 Goal 等自动续跑循环；
/// 连接断开时由 Core 自动释放并重新评估续跑。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionContinuationHold;

impl Method for SessionContinuationHold {
    const NAME: &'static str = "session/continuation_hold";
    type Params = SessionContinuationHoldParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for SessionContinuationHold {}

/// `session/continuation_hold` 参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionContinuationHoldParams {
    /// 目标会话。
    pub session_id: String,
    /// `true` 表示当前连接有本地排队项需要优先执行；`false` 表示已清空并交回自动续跑权。
    pub held: bool,
}
