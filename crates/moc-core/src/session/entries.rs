//! JSONL transcript 的 entry 结构，以及它到协议类型的转换。

use moc_llm::{FinishReason, Message};
use moc_protocol::methods::{
    GrillDecision, GrillIntensity, JobInfo, PlanAnnotation, PlanStatus, SessionAutonomy,
    SessionEngine, SessionPermission, SuspendReasonKind, TodoPhase, ToolExecution,
};
use serde::{Deserialize, Serialize};

mod boost;
mod evidence;
pub use boost::*;
pub use evidence::{AskRecord, AskSource, ToolEvidence};
mod recovery;
pub use recovery::{FusionWait, ToolRecovery, ToolWait};
pub(crate) use recovery::{NOT_EXECUTED, SUSPENDED_SIDEKICK_PREFIX, SUSPENDED_WAIT};

/// transcript 里持久化的引擎值。
///
/// 与 [`SessionEngine`] 不完全同构：旧版本曾把 `ask` / `plan` 当成会话模式
/// 直接写进 transcript，引擎的 `normal` 在更早的版本里也写作 `normal` 字段值。
/// 新代码只写出三个引擎值，但读取旧 transcript 时必须能接受全部五种取值
/// 并按旧语义映射回引擎与 plan 模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedEngine {
    /// 旧记录写作 `normal`；读取按别名映射，写入一律 `standard`。
    #[serde(alias = "normal")]
    Standard,
    /// 旧记录的持久 ask 模式；回放为 Standard 引擎。
    Ask,
    /// 旧记录的 plan 模式；回放为 Standard 引擎 + plan 模式。
    Plan,
    Ptc,
    ClmExperimental,
}

impl PersistedEngine {
    /// 持久化值对应的会话引擎。
    pub fn engine(self) -> SessionEngine {
        match self {
            Self::Standard | Self::Ask | Self::Plan => SessionEngine::Standard,
            Self::Ptc => SessionEngine::Ptc,
            Self::ClmExperimental => SessionEngine::ClmExperimental,
        }
    }

    /// 旧值的语义是否等价于「进入 plan」。
    pub fn legacy_enters_plan(self) -> bool {
        matches!(self, Self::Plan)
    }
}

impl From<SessionEngine> for PersistedEngine {
    fn from(engine: SessionEngine) -> Self {
        match engine {
            SessionEngine::Standard => Self::Standard,
            SessionEngine::Ptc => Self::Ptc,
            SessionEngine::ClmExperimental => Self::ClmExperimental,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PtcStateChange {
    Put {
        key: String,
        value: serde_json::Value,
    },
    Delete {
        key: String,
    },
}

/// 日志专用的输入来源。旧记录没有此字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserInput {
    Manual,
    Generated,
    /// 实际启动执行的计划 ID；插件可以改写指令正文。
    PlanExecution(String),
    /// `/skill:` 展开前的用户正文，已经过插件改写。
    BeforeSkill(String),
}

/// 仅写入日志，不出现在协议与模型消息中。输入条目自身的 ID 即本轮锚点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnCommit {
    Input {
        ask: bool,
        max_turns: Option<u32>,
    },
    Boost {
        checkpoint: Box<BoostCheckpoint>,
    },
    Turbo {
        summary: Box<moc_protocol::TurboSummary>,
    },
    /// 候选和继续执行的决定与同一条工具结果或正文提交。
    Candidate {
        input: String,
        yielded: Option<crate::agents::Yielded>,
        // 无最终路由的结果仍需续答，不能仅凭 Stop 把它提升为终态。
        route: Option<DeliveryRoute>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pending: Vec<PendingInput>,
    },
    Receipt {
        key: String,
        notice: Option<String>,
    },
    Notifications {
        keys: Vec<String>,
    },
    ReviewReminder {
        handoff: String,
    },
    ReviewTool {
        handoff: String,
        assistant: String,
        call: String,
        snapshot: Box<ReviewTurn>,
    },
    ReviewExit {
        handoff: String,
        assistant: String,
        call: String,
        child: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRoute {
    Local,
    Parent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingInput {
    pub id: String,
    pub message: Message,
    pub agent: Option<moc_protocol::AgentMessageMeta>,
}
const PLAN_PREFIX: &str = "Read the approved plan at ";
const PLAN_SUFFIX: &str = " in full, then implement it.";

pub(crate) fn plan_execution_prompt(path: &str) -> String {
    format!("{PLAN_PREFIX}{path}{PLAN_SUFFIX}")
}

pub(crate) fn execution_path(text: &str) -> Option<&str> {
    text.strip_prefix(PLAN_PREFIX)?.strip_suffix(PLAN_SUFFIX)
}

pub(crate) fn legacy_plan_id(text: &str) -> Option<&str> {
    let body = text
        .strip_prefix("<active-plan id=\"")?
        .strip_suffix("</active-plan>")?;
    body.split_once("\">").map(|(id, _)| id)
}

/// 旧日志只标注 Generated，按当时的两种固定格式识别。
pub(crate) fn is_plan_execution_text(text: &str) -> bool {
    text == "Execute the approved plan." || legacy_plan_id(text).is_some()
}

/// 主对话响应时刻的上游上下文实测锚点，随 `Entry::Message` 持久化。
///
/// 冷重启或会话重放时直接恢复上游实测基准，并记录该轮本地估算与固定开销，
/// 供后续轮次做 `fixed_delta` 差分、在线比例校准及异常低值守卫。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedContextAnchor {
    /// 发往上游的规范模型选择器（`request_selector` 口径）。
    pub model: String,
    /// 上游实测输入 token 总数（含系统提示、工具定义、历史及缓存命中/写入）。
    pub input_tokens: u64,
    /// 该轮输出中下一轮会继续重放进输入的 token 数（不回传的思考 token 已扣除）。
    pub replayed_output_tokens: u64,
    /// 该轮发出时的本地固定开销估算（系统提示 + 工具定义）。
    pub fixed_tokens: u64,
    /// 该轮发出时的本地总输入估算（固定开销 + 历史消息）。
    pub estimated_input_tokens: u64,
}

/// Fusion 交接的持久状态。模型选择变化不会改变交接所有权。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FusionHandoffState {
    Running,
    Suspended,
    Delivered,
    Collected,
    TakenOver,
    Cancelled,
}

impl Default for FusionHandoffState {
    fn default() -> Self {
        Self::Running
    }
}

/// 主会话当前交接的不可变身份和最新上下文投影。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FusionHandoffRecord {
    pub handoff_id: String,
    pub agent_id: String,
    pub lead_entry_id: String,
    pub state: FusionHandoffState,
    /// 只保存可复核的进展证据，不保存供应商错误或模型私有推理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

pub use moc_protocol::methods::{FailureCategory, FailurePhase, PromptFailure};
/// 一个会话 JSONL 文件的一行记录。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Entry {
    /// 文件首行的稳定会话元信息。
    Header {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        version: u32,
        session_id: String,
        cwd: String,
        model: String,
        /// 旧记录字段名是 `mode`；读取按别名映射，写入一律 `engine`。
        #[serde(alias = "mode")]
        engine: PersistedEngine,
        #[serde(default)]
        permission: SessionPermission,
        /// 只有 `spawn_agent` 创建的子代理才有父会话，其它会话为 `null`。模型侧据此
        /// 决定是否使用子代理约定和工具，所以不能借这个字段表达其它关系。
        parent_session_id: Option<String>,
        /// 消息回退分叉的来源会话；只给用户看，模型侧完全不可见。旧记录没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forked_from: Option<String>,
        /// spawn 时的委托深度；旧子代理 header 没有它，读取按 1 处理。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegation_depth: Option<u32>,
        /// spawn 时解析的 agent preset 快照；普通子代理为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentSessionMeta>,
        /// 受管工作树元信息；普通目录会话与旧日志为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
        title: String,
        created_at_ms: u64,
    },
    /// 对话消息及可选工具/结束信息。
    Message {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        message: Message,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<ToolExecution>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovery: Option<ToolRecovery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<Box<ToolEvidence>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish_reason: Option<FinishReason>,
        /// 仅供历史诊断，不投影进模型消息；旧会话没有该字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<PromptFailure>,
        /// 手动命令的来源以及是否进入上下文；普通对话没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bash: Option<moc_protocol::BashCommand>,
        /// 代理间消息的来源信息；普通输入没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<moc_protocol::methods::AgentMessageMeta>,
        /// 子代理终态结果，仅供前端展示。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_result: Option<moc_protocol::methods::AgentResultMeta>,
        /// goal 续跑轮的来源信息；普通输入没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<moc_protocol::methods::GoalRoundMeta>,
        /// 运行时提醒标记；`None` 表示普通对话消息。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reminder: Option<moc_protocol::ReminderStamp>,
        /// 已送达模型的任务通知的任务快照；`None` 表示非任务通知消息。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_notice: Option<JobInfo>,
        /// 蜂群调度的系统唤醒元信息；普通输入没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swarm_wake: Option<moc_protocol::methods::SwarmWakeMeta>,
        /// 模型响应的展示元信息；其它消息与旧日志没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<moc_protocol::ResponseMeta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_input: Option<UserInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<Box<TurnCommit>>,
        /// 主对话成功响应时的上游上下文实测锚点；非主对话消息与旧日志为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_anchor: Option<Box<PersistedContextAnchor>>,
    },
    /// 根会话是提交点，附属日志中的未引用记录不属于当前分支。
    SwarmCommit {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        commit: Box<crate::swarm::Commit>,
    },
    /// 会话目标的完整快照（`session/goal` 与 `update_goal` 工具的每次变更写一条）；
    /// `goal` 为 `None` 是清除墓碑。
    GoalChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        goal: Option<GoalSnapshot>,
    },
    /// 一次上下文压缩。
    Compaction {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        method: String,
        summary: String,
        first_kept_id: Option<String>,
        tokens_before: u64,
        tokens_after: u64,
        /// 压缩实际耗时；旧日志省略，回放时不推算。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        instructions: Option<String>,
        /// 仅用于读取旧会话的原生载荷；不参与回放，新 checkpoint 不写此字段。
        #[serde(default, skip_serializing)]
        native: Option<Box<serde_json::Value>>,
        /// 生成该 checkpoint 的模型；旧记录没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// 本次压缩的归档入口及运行时快照；旧版可内嵌在 `summary` 中。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reminder: Option<String>,
        /// `Some` 为锚点之前裁掉的工具结果 token；`None` 作废锚点并重建模型视图，
        /// 其中 `full = false` 表示本地折叠已归档的写入，其余为摘要检查点。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pruned_tokens: Option<u64>,
        /// 本次是否由模型重新生成了摘要；`false` 表示只裁剪历史。旧记录没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full: Option<bool>,
        /// 逐阶段 token 变化，按执行顺序首尾相接；旧记录没有这个字段。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stages: Vec<moc_protocol::CompactStage>,
    },
    /// 会话引擎变化（`session/set_engine`；只会出现在空白会话期）。
    ///
    /// 旧记录条目类型是 `mode_change`、字段是 `mode`；读取按别名映射，写入一律新名。
    #[serde(alias = "mode_change")]
    EngineChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        #[serde(alias = "mode")]
        engine: PersistedEngine,
        /// 写入时的 plan 模式权威投影；旧记录没有这个字段，回放按旧模式值映射。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_active: Option<bool>,
    },
    /// plan 模式变化（`session/plan_mode`）。
    PlanMode {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        active: bool,
    },
    /// Plan 模式下的 Grill 访谈强度变化（`session/set_grill`）。
    GrillChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        intensity: GrillIntensity,
    },
    /// 当前 Plan 周期内的访谈决策短签快照。
    GrillDecisions {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        decisions: Vec<GrillDecision>,
    },
    /// 旧版激活条目，仅为保留历史链路的身份与顺序；回放时不启用任何功能。
    WorkflowActivated {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        active: bool,
    },
    /// 会话自主程度变化（`session/set_autonomy`）。
    AutonomyChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        autonomy: SessionAutonomy,
    },
    /// 命令执行权限变化。
    PermissionChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        permission: SessionPermission,
    },
    /// 模型变化。
    ModelChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        model: String,
    },
    /// Fast Mode 开关变化（`session/set_fast_mode`）。
    FastModeChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        enabled: bool,
    },
    /// 标题变化。
    TitleChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        title: String,
        /// 首条输入尚无主题，后续明确请求可替换这个临时标题。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        provisional: bool,
        /// 只有明确由系统生成的标题才可随主题更新，旧记录按手动命名保护。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        automatic: bool,
    },
    /// Todo 清单快照。
    Todos {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        phases: Vec<TodoPhase>,
    },
    /// 计划状态变化。
    Plan {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        plan_id: String,
        title: String,
        path: String,
        markdown: String,
        status: PlanStatus,
        /// 审阅版本号；起草中的计划为 0。
        #[serde(default)]
        version: u32,
        /// 本次修订基于的上一版；旧记录没有这个字段。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_plan_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<Box<ReviewOrigin>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contract: Option<Box<moc_protocol::PlanContract>>,
    },
    PlanActivity {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        activity: Box<PlanActivity>,
    },
    PlanReview {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        checkpoint: Box<ReviewCheckpoint>,
    },
    Boost {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        change: BoostChange,
    },
    Turbo {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        summary: Box<moc_protocol::TurboSummary>,
    },
    /// 用户对某个计划版本提交的一批批注。
    PlanFeedback {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        plan_id: String,
        annotations: Vec<PlanAnnotation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// PTC 子工具结果；独立于模型 transcript。
    ChildTool {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        call: moc_protocol::methods::session::TranscriptChildCall,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<Box<ReviewChild>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<Box<ToolEvidence>>,
    },
    PtcState {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        parent_tool_call_id: String,
        change: PtcStateChange,
    },
    /// 一次模型请求的累计用量、激活耗时与首 token 等待。
    Usage {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        model: String,
        usage: moc_llm::Usage,
        active_ms: u64,
        /// 首 token 等待（TTFT）。非流式或收到首包前已终止的请求为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttft_ms: Option<u64>,
        /// 旧日志没有请求结果，不能用 token 或首包时间推测成败。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<crate::service::CallOutcome>,
    },
    /// CLM 模式当前实时上下文的版本快照；不进入普通 transcript。
    ClmContext {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        content: String,
    },
    /// `/clear` 后模型上下文重建边界。
    ResetBoundary {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
    },
    /// 旧思考内容剥离边界：此条之前（`transcript` 索引 `< reasoning_start`）的思考块与签名
    /// 不再重放给上游，原始记录仍保留在会话日志与前端展示中。
    ReasoningBoundary {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
    },
    /// 此前的媒体只保留在原始日志和前端，后续模型请求仅回放文本。
    MediaBoundary {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        boost: Option<Box<BoostMedia>>,
    },
    /// 子代理 `yield` 交付结果持久化快照；跨重启仍可为父会话提供完整报告、结构化输出与文件变更。
    AgentYield {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        report: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        candidate: Option<String>,
    },
    /// 正文交付或父日志已收件的确认，不代表一次 yield 调用。
    AgentDelivery {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        candidate: String,
        acknowledged: bool,
    },
    /// 搭档本轮操作所属的主会话消息。回退后只展示仍在当前分支上的交接。
    FusionAnchor {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        lead_entry_id: String,
    },
    /// Lead 尚未收回的交接。只记录引用，不复制任务、报告或模型上下文。
    FusionPending {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        agent_id: Option<String>,
    },
    /// Fusion 交接状态及供主会话使用的最新证据投影。
    FusionHandoff {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        handoff_id: String,
        agent_id: String,
        lead_entry_id: String,
        #[serde(default)]
        state: FusionHandoffState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
    },
    /// 会话挂起或休眠原因与被终止的后台命令清单；不进入模型对话，供前端展示与续跑提醒。
    SessionSuspend {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        reason: SuspendReasonKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        terminated_jobs: Vec<String>,
    },
    /// 受管工作树状态或目录变更（准备完成/失败、回收、重建、切回主仓库）。
    WorktreeChange {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
    },
    /// 疑似上游路由异常或模型降智的实验性检测提醒（同 `wave_id` 的后续条目原地更新证据，不重复展示）。
    DegradationNotice {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        notice: Box<moc_protocol::DegradationNoticeInfo>,
    },
    /// 用户手动静音某一波疑似降智提醒的持久化记录。
    DegradationDismiss {
        id: String,
        parent_id: Option<String>,
        at_ms: u64,
        wave_id: String,
    },
}

/// 非 header entry 的载荷；公共 ID 和 parent 链由 store 分配。
#[derive(Debug, Clone, PartialEq)]
pub enum EntryPayload {
    /// 提示级终态，保留空 Custom 消息用于既有回放和重试判定。
    /// `error` 仅保留在进程内投影供前端展示，不写入磁盘 JSONL。
    PromptEnd {
        finish_reason: FinishReason,
        failure: Option<PromptFailure>,
        error: Option<String>,
    },
    Message {
        message: Message,
        tool: Option<ToolExecution>,
        finish_reason: Option<FinishReason>,
        /// 代理间消息的来源信息；普通输入为 `None`。
        agent: Option<moc_protocol::methods::AgentMessageMeta>,
        /// goal 续跑轮的来源信息；普通输入为 `None`。
        goal: Option<moc_protocol::methods::GoalRoundMeta>,
    },
    ToolMessage {
        message: Message,
        tool: ToolExecution,
        finish_reason: Option<FinishReason>,
        recovery: Option<ToolRecovery>,
        evidence: Option<Box<ToolEvidence>>,
    },
    UserInput {
        message: Message,
        source: UserInput,
    },
    /// 一次完整的模型响应；比普通消息多带模型、正文段时间窗以及可选的上游上下文锚点。
    Response {
        message: Message,
        finish_reason: FinishReason,
        meta: moc_protocol::ResponseMeta,
        context_anchor: Option<PersistedContextAnchor>,
    },
    /// 完整结果与模型提醒分离，避免长报告重复进入上下文。
    AgentResult {
        meta: moc_protocol::methods::AgentResultMeta,
        report: String,
    },
    /// 运行时提醒：一段按条目差分后写入历史的 `Role::Custom` 消息。
    ///
    /// 与 `Message` 分开，是因为提醒不是对话内容：它要带条目摘要供重放时判断
    /// 「哪些条目已经在历史里」，而且不能参与用户消息的计数。
    Reminder {
        message: Message,
        /// 本条消息合并了哪些条目；只记摘要，正文在 `message` 里。
        items: Vec<moc_protocol::ReminderItem>,
    },
    /// 一条已送达模型的任务通知：`Role::Custom` 消息 + 投递时的任务快照。
    ///
    /// 快照挂在 `Message.job_notice` 上，供前端渲染成任务卡片；消息本身照常
    /// 进入模型上下文。
    JobNotice {
        /// 投递时的任务快照。
        job: JobInfo,
        /// 通知原文（含 `<system-reminder>` 外壳）。
        body: String,
    },
    /// 蜂群调度器派发的系统唤醒消息：`Role::Custom` 正文 + 结构化元信息。
    SwarmWake {
        meta: moc_protocol::methods::SwarmWakeMeta,
        body: String,
    },
    Bash {
        command: moc_protocol::BashCommand,
        output: String,
        tool: ToolExecution,
    },
    Compaction {
        method: String,
        summary: String,
        first_kept_id: Option<String>,
        tokens_before: u64,
        tokens_after: u64,
        duration_ms: Option<u64>,
        instructions: Option<String>,
        /// 生成该 checkpoint 的模型；复用上一份 checkpoint 时保留原来的来源。
        model: Option<String>,
        /// 与长期摘要分开保存的归档入口及运行时快照。
        reminder: Option<String>,
        /// `shake` 局部裁剪在锚点之前释放的本地 token 差值；完整摘要压缩为 `None`。
        pruned_tokens: Option<u64>,
        /// 本次是否由模型重新生成了摘要；`false` 表示只裁剪历史。
        full: bool,
        /// 逐阶段 token 变化，按执行顺序首尾相接。
        stages: Vec<moc_protocol::CompactStage>,
    },
    /// 引擎变化；`plan_active` 是写入时的 plan 状态投影，供回放直接采用。
    EngineChange {
        engine: SessionEngine,
        plan_active: bool,
    },
    /// plan 模式变化。
    PlanMode {
        active: bool,
    },
    /// Plan 模式下的 Grill 访谈强度变化。
    GrillChange {
        intensity: GrillIntensity,
    },
    /// 当前 Plan 周期内的访谈决策短签快照。
    GrillDecisions {
        decisions: Vec<GrillDecision>,
    },
    /// 自主程度变化。
    AutonomyChange {
        autonomy: SessionAutonomy,
    },
    PermissionChange {
        permission: SessionPermission,
    },
    ModelChange {
        model: String,
    },
    FastModeChange {
        enabled: bool,
    },
    WorktreeChange {
        cwd: String,
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
    },
    TitleChange {
        title: String,
        provisional: bool,
        automatic: bool,
    },
    Todos {
        phases: Vec<TodoPhase>,
    },
    Plan {
        plan_id: String,
        title: String,
        path: String,
        markdown: String,
        status: PlanStatus,
        version: u32,
        previous_plan_id: Option<String>,
        review: Option<Box<ReviewOrigin>>,
        contract: Option<Box<moc_protocol::PlanContract>>,
    },
    PlanActivity {
        activity: Box<PlanActivity>,
    },
    PlanReview {
        checkpoint: Box<ReviewCheckpoint>,
    },
    Boost {
        change: BoostChange,
    },
    /// 用户提交的审阅批注；只更新计划投影，不进入模型 transcript。
    PlanFeedback {
        plan_id: String,
        annotations: Vec<PlanAnnotation>,
        note: Option<String>,
    },
    ChildTool {
        call: moc_protocol::methods::session::TranscriptChildCall,
        review: Option<Box<ReviewChild>>,
        evidence: Option<Box<ToolEvidence>>,
    },
    PtcState {
        parent_tool_call_id: String,
        change: PtcStateChange,
    },
    Usage {
        model: String,
        usage: moc_llm::Usage,
        active_ms: u64,
        ttft_ms: Option<u64>,
        outcome: crate::service::CallOutcome,
    },
    ClmContext {
        content: String,
    },
    ResetBoundary,
    ReasoningBoundary,
    MediaBoundary,
    BoostMedia(BoostMedia),
    Turbo {
        summary: Box<moc_protocol::TurboSummary>,
    },
    SwarmCommit {
        commit: Box<crate::swarm::Commit>,
    },
    /// 目标变更；`None` 载荷是清除墓碑。
    GoalChange {
        goal: Option<GoalSnapshot>,
    },
    /// 子代理 `yield` 交付结果持久化快照。
    AgentYield {
        report: String,
        result: Option<serde_json::Value>,
        changes: Vec<String>,
        candidate: Option<String>,
    },
    AgentDelivery {
        candidate: String,
        acknowledged: bool,
    },
    /// 仅在搭档会话记录交接边界，不进入模型上下文。
    FusionAnchor {
        lead_entry_id: String,
    },
    /// `None` 表示已由显式等待或后续阻塞交接收回。
    FusionPending {
        agent_id: Option<String>,
    },
    FusionHandoff {
        handoff_id: String,
        agent_id: String,
        lead_entry_id: String,
        state: FusionHandoffState,
        context: Option<String>,
    },
    /// 会话挂起或休眠原因与被终止的后台命令清单。
    SessionSuspend {
        reason: SuspendReasonKind,
        detail: Option<String>,
        terminated_jobs: Vec<String>,
    },
    /// 疑似降智/上游路由异常提醒（首次命中或同波升级证据）。
    DegradationNotice {
        notice: Box<moc_protocol::DegradationNoticeInfo>,
    },
    /// 静音某一波疑似降智提醒。
    DegradationDismiss {
        wave_id: String,
    },
}

/// 目标快照的可持久化部分；`rounds_started` 由带 `goal` 标记的 Message 条目回放
/// 得到，`armed` 是进程内属性，两者都不进条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalSnapshot {
    pub id: String,
    pub revision: u32,
    pub objective: String,
    pub phase: moc_protocol::methods::GoalPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<moc_protocol::methods::GoalBlockReason>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewContract {
    #[default]
    Legacy,
    Evidence,
}
/// 审查推进时清空在途交接。旧日志没有 journaled，须先从历史定位派发边界。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewCheckpoint {
    #[serde(default)]
    pub contract: ReviewContract,
    pub owner: String,
    pub operation: String,
    pub summary: moc_protocol::PlanReviewSummary,
    pub focus: Option<String>,
    pub child: Option<String>,
    pub planner: Option<moc_protocol::PlanImpossibility>,
    pub reviewer: Option<moc_protocol::PlanImpossibility>,
    pub step: moc_protocol::PlanReviewPhase,
    pub unchanged: u32,
    pub round: Option<moc_protocol::PlanReviewRound>,
    #[serde(default)]
    pub journaled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Box<ReviewHandoff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_cursor: Option<ReviewUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_delivery: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewUsage {
    pub actor: String,
    pub handoff: String,
    pub entry: String,
}

/// 派发前的父子日志位置和不可变输入。仲裁的 actor 与常驻审查者不同。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewHandoff {
    pub id: String,
    pub review_id: String,
    pub step: moc_protocol::PlanReviewPhase,
    pub round: u32,
    pub actor: String,
    pub model: String,
    pub tail: String,
    pub parent_tail: String,
    pub plan: Option<moc_protocol::PlanInfo>,
    pub planner: Option<moc_protocol::PlanImpossibility>,
    pub reviewer: Option<moc_protocol::PlanImpossibility>,
    pub input: ReviewInput,
    pub legacy: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewInput {
    Reviewer { task: String, requirements: String },
    Revision { reminder: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanActivity {
    Strategy(moc_protocol::PlanStrategy),
    Research(moc_protocol::PlanResearch),
    Run(moc_protocol::PlanRun),
}
/// 只信任随成功工具结果写入的快照，不从工作文件或展示文案推断提交。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewTurn {
    pub draft: Option<moc_protocol::PlanInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<Box<moc_protocol::PlanContract>>,
    pub response: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<moc_protocol::PlanEvidence>,
    pub impossible: Option<moc_protocol::PlanImpossibility>,
}

/// 子调用与审查快照同条写入；重放还要核对外层助手、实际参数与终止结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewChild {
    pub handoff: String,
    pub assistant: String,
    pub outer: String,
    /// 插件改写过的外层脚本必须按实际执行参数接续。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    pub operation: moc_llm::ToolCall,
    pub snapshot: ReviewTurn,
    pub result: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewOrigin {
    pub review_id: String,
    pub handoff: String,
    pub base: Option<(String, u32)>,
    pub delivery: String,
}

impl EntryPayload {
    /// 由计划投影构造一条计划状态条目。
    ///
    /// 所有写计划状态的地方都走这里，`Plan` 条目新增字段时不必逐个调用点补。
    /// 批注不进入条目：它只由 [`EntryPayload::PlanFeedback`] 写入，回放时保留
    /// 已有投影。
    pub fn plan(plan: &moc_protocol::methods::PlanInfo, status: PlanStatus) -> Self {
        Self::Plan {
            plan_id: plan.plan_id.clone(),
            title: plan.title.clone(),
            path: plan.path.clone(),
            markdown: plan.markdown.clone(),
            status,
            version: plan.version,
            previous_plan_id: plan.previous_plan_id.clone(),
            review: None,
            contract: None,
        }
    }
}

/// 会话的来源。两个字段互斥：
///
/// - `parent_session_id`：`spawn_agent` 创建的子代理。模型侧据此获得 `<subagent>` 约定、
///   `yield` 和代理通信能力，所以只有真正的 spawn 才能写入。
/// - `forked_from`：从已有会话派生出的独立会话（如计划执行新会话）。派生会话在模型侧
///   和普通会话完全一致，这个字段只给用户标出来源，永远不参与提示词、工具或代理列表的判断。
///
/// spawn 时解析并快照进 header 的委托契约。
///
/// 固定角色的定义在创建时冻结。
/// 后续消息不能修改角色提示、模型选择规则或工具权限。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionMeta {
    /// 固定角色名（含 Fusion sidekick）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// 角色和上级委托共同确定的只读上限，独立于会话当前的沙盒档位。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// preset 注入 `<subagent>` 块的系统提示片段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// preset 的工具面策略（白名单或拒绝列表）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<crate::agents::ToolPolicy>,
    /// `yield` 交付物必须满足的 JSON Schema；省略为自由文本交付。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    /// 旧版编排角色所属运行 ID。仅用于识别不可再执行的历史子会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<crate::swarm::MemberRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost: Option<BoostOwner>,
}

impl AgentSessionMeta {
    pub(crate) fn is_read_only(&self) -> bool {
        use crate::agents::preset;
        // 旧会话没有只读字段，只认保留角色和真实蜂群身份。
        self.read_only
            || matches!(
                self.preset.as_deref(),
                Some(preset::EXPLORER_ROLE | preset::PLAN_REVIEWER)
            )
            || self
                .swarm
                .as_ref()
                .and_then(|member| member.kind)
                .is_some_and(preset::read_only_member)
    }
    pub fn retired_actor(&self) -> bool {
        self.workflow_run.is_some()
            || self
                .swarm
                .as_ref()
                .is_some_and(|member| member.kind.is_none())
    }
    /// 契约字段全空时不向会话头写入 agent。
    pub fn is_empty(&self) -> bool {
        self.preset.is_none()
            && !self.read_only
            && self.prompt.is_none()
            && self.tool_policy.is_none()
            && self.output_schema.is_none()
            && self.workflow_run.is_none()
            && self.swarm.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionOrigin {
    pub parent_session_id: Option<String>,
    pub forked_from: Option<String>,
    /// spawn 时的委托深度；非子代理为 `None`。
    pub delegation_depth: Option<u32>,
    /// spawn 的 preset 快照；普通子代理与普通会话为 `None`。
    pub agent: Option<AgentSessionMeta>,
}

impl SessionOrigin {
    /// 顶层会话：既不是子代理，也不是分叉。
    pub fn root() -> Self {
        Self::default()
    }

    /// 子代理：由 `parent_session_id` 指定的会话在第 `delegation_depth` 层 spawn。
    pub fn spawned(
        parent_session_id: impl Into<String>,
        delegation_depth: u32,
        agent: Option<AgentSessionMeta>,
    ) -> Self {
        Self {
            parent_session_id: Some(parent_session_id.into()),
            forked_from: None,
            delegation_depth: Some(delegation_depth),
            agent,
        }
    }

    /// 派生会话：从 `source` 会话派生出的独立会话（如计划执行新会话）。
    pub fn forked(source: impl Into<String>) -> Self {
        Self {
            parent_session_id: None,
            forked_from: Some(source.into()),
            delegation_depth: None,
            agent: None,
        }
    }
}

/// [`Entry::header_fields`] 投影出的会话头字段，顺序与 `Entry::header` 的参数一致。
pub type HeaderFields<'a> = (
    &'a str,
    &'a str,
    &'a str,
    SessionEngine,
    SessionPermission,
    &'a str,
    u64,
    u64,
);

mod constructors;
mod tagged_de;

/// 收集 transcript 条目里引用到的子代理会话 id 集合。
///
/// `spawn_agent` 的结果正文是 `{"agents":[{"agent_id": ...}], "errors": [...]}`，
/// 批量与嵌套形状都可能变化，所以对工具结果 JSON 递归找 `agent_id` 键；
/// 代理投递消息另用 `agent.from_id`、结果卡片用 `agent_result.agent_id` 记入。
/// 回退后仍被历史引用的子会话才在代理名册中可见，引用全部截掉的子会话即孤儿。
pub fn referenced_agent_ids(entries: &[Entry]) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for entry in entries {
        if let Entry::Boost {
            change: BoostChange::Advance(cp),
            ..
        } = entry
        {
            ids.extend(
                cp.summary
                    .worker
                    .iter()
                    .chain(&cp.summary.improver)
                    .cloned(),
            );
            continue;
        }
        if let Entry::PlanReview { checkpoint, .. } = entry {
            ids.extend(checkpoint.child.iter().cloned());
            continue;
        }
        if let Entry::SwarmCommit { commit, .. } = entry {
            ids.extend(
                commit
                    .sessions
                    .iter()
                    .filter(|id| **id != commit.summary.root_id)
                    .cloned(),
            );
            continue;
        }
        if let Entry::FusionPending {
            agent_id: Some(id), ..
        } = entry
        {
            ids.insert(id.clone());
            continue;
        }
        if let Entry::FusionHandoff { agent_id, .. } = entry {
            ids.insert(agent_id.clone());
            continue;
        }
        let Entry::Message {
            message,
            agent,
            agent_result,
            ..
        } = entry
        else {
            continue;
        };
        if let Some(meta) = agent {
            ids.insert(meta.from_id.clone());
        }
        if let Some(meta) = agent_result {
            ids.insert(meta.agent_id.clone());
        }
        if message.content.tool_result_ids().next().is_some() {
            message.content.with_parts(|parts| {
                for part in parts {
                    if let moc_llm::ContentPart::ToolResult(result) = part
                        && let Ok(value) =
                            serde_json::from_str::<serde_json::Value>(&result.content)
                    {
                        collect_agent_id_keys(&value, &mut ids);
                    }
                }
            });
        }
    }
    ids
}

fn collect_agent_id_keys(value: &serde_json::Value, ids: &mut std::collections::BTreeSet<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                if key == "agent_id" {
                    if let Some(id) = item.as_str() {
                        ids.insert(id.to_owned());
                    }
                } else {
                    collect_agent_id_keys(item, ids);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_agent_id_keys(item, ids);
            }
        }
        _ => {}
    }
}
