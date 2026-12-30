//! `session/update` 通知：core 单向推送提示过程。
//!
//! 通知**不透传** `moc_llm::StreamEvent`：那是供应商细节（内容块序号、签名、
//! 上游响应 ID），前端既无法渲染也不需要。core 负责把它投影成 UI 友好的
//! [`AssistantDelta`]，只保留前端能直接渲染的文本类内容。
//!
//! # `StreamEvent` → `AssistantDelta` 投影表
//!
//! | `moc_llm::StreamEvent` | 动作 |
//! |---|---|
//! | `Start { id, model, effort }` | 丢弃（`model` 已由 `prompt_started` 给出，上游 `id` 前端不需要）。`model` / `effort` 被累加进完整响应，core 在响应结束后与请求值比对，不一致时另发 `upstream_mismatch` |
//! | `TextDelta { index, text }` | `Text { delta: text }` |
//! | `ReasoningDelta { index, text }` | `Reasoning { delta: text }` |
//! | `ReasoningSignature { index, signature }` | 丢弃（不透明，前端无法渲染；完整内容随 `prompt_finished.message` 给出） |
//! | `ReasoningItem { index, item }` | 丢弃（同上） |
//! | 工具开始、参数增量、参数快照 | 投影为有限的 ToolPreview；不作为执行参数 |
//! | `Usage(usage)` | `Usage { usage }` |
//!
//! `index` 是同一响应内内容块的位置，只在一次流内有效。
//!
//! # 工具调用参数
//!
//! 正式参数经 [`SessionUpdate::ToolStarted`] / [`SessionUpdate::ToolFinished`] 的
//! `arguments` 下发并覆盖临时预览；前端不解析半截 JSON，也不执行预览内容。
//! 模型直发的调用与 `execute` 沙盒里的嵌套调用共用这两个
//! 更新：嵌套调用的 `parent_tool_call_id` 指向发起它的 `execute`，其余字段含义相同。
//!
//! # 兼容规则
//!
//! [`SessionUpdate`] 与 [`AssistantDelta`] 是会增长的枚举：core 可以新增变体
//! （不升 major），前端遇到不认识的 `type` 必须**整条丢弃**而不是报错或断开连接。

use serde::{Deserialize, Serialize};

use super::diff::ToolDiff;
use super::session::{SessionAutonomy, SessionLockInfo, ToolStatus};
use super::{session::SessionEngine, todo::TodoPhase};
use crate::method::{Method, ServerNotification};
use crate::{FinishReason, Message, ToolResult, Usage};

/// `session/update` 的方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUpdateMethod;

impl Method for SessionUpdateMethod {
    const NAME: &'static str = "session/update";
    type Params = SessionUpdateParams;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

// 通知不返回结果；`Result` 只是 `Method` 的形状要求。
impl ServerNotification for SessionUpdateMethod {}

/// `session/update` 的参数（协议 2.0 封装：带订阅身份、epoch、单调 seq 与可选操作 ID）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionUpdateParams {
    /// 会话 ID。
    pub session_id: String,
    /// 目标订阅 ID。
    pub subscription_id: String,
    /// 会话 runtime 代际；runtime 重建时递增。
    pub epoch: u64,
    /// 同 epoch 内严格递增的事件序号。
    pub seq: u64,
    /// 操作相关事件携带 Core 分配的操作 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// 本次更新。
    pub update: SessionUpdate,
}
/// 同一模型响应返回的一批工具调用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolBatchCall {
    /// 调用 ID。
    pub tool_call_id: String,
    /// 工具名。
    pub name: String,
}

/// 流式预览里的命名文本块（用于 `spawn_agent` 任务、`yield` 报告、`message_agent` 消息等）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolPreviewEntry {
    /// 块标题（可为空，由前端按工具名回退默认标签）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// 已达到最小渲染单位（完整行或闭合字符串）的正文。
    pub text: String,
}

/// `execute` 脚本流式解析出的单个子工具调用预览（非递归，PTC 不允许嵌套 `execute`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolPreviewCall {
    /// 子工具名（如 `read`、`grep`、`edit`、`write`、`bash`、`mcp__...`）。
    pub name: String,
    /// 从静态字面量参数归一化的有效 JSON 对象字符串（仅含已闭合字段）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arguments: String,
    /// 该子调用的调用括号 `)` 是否已闭合；未闭合说明其长正文仍在流式生成。
    #[serde(default)]
    pub complete: bool,
    /// 子调用自身的可视目标（与 [`ToolPreviewContent::target`] 同口径）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// 子调用自身的摘要（如 `bash` 的 `description`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// 子调用自身已就绪的正文（如 `bash` 的 `command`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// 子调用的增量结构化 diff（`write` / `edit`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ToolDiff>,
    /// 子调用的增量任务条目（`todo`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<TodoPhase>,
    /// 子调用的增量文本块（`spawn_agent` / `yield` / `message_agent`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ToolPreviewEntry>,
}

/// 已解码的临时工具预览；正文与元数据有界，不代表工具已经执行。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolPreviewContent {
    pub target: String,
    pub summary: String,
    pub body: String,
    pub language: Option<String>,
    pub truncated: bool,
    /// `execute` 脚本里增量解析出的计划子工具调用（按最小渲染单位逐条产出）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<ToolPreviewCall>,
    /// `write` / `edit` 按完整行增量投影出的结构化 diff 预览。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ToolDiff>,
    /// `todo` 增量解析出的已完成任务条目快照。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<TodoPhase>,
    /// `spawn_agent` / `yield` / `message_agent` 等按完整行增量产出的文本块。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ToolPreviewEntry>,
}

/// 本轮临时身份到权威调用身份的映射。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolPreviewResolution {
    pub preview_id: String,
    pub tool_call_id: String,
}

/// 一条会话更新。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionUpdate {
    /// 增量只传可比较的版本和水位，按需补读名册、消息。
    SwarmChanged {
        summary: super::SwarmSummary,
    },
    /// 蜂群成员瞬时实时活动变化（仅更新展示短语，不触发全量 `swarm/view` 重拉）。
    SwarmActivityChanged {
        swarm_id: String,
        member: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<String>,
    },
    /// 蜂群调度器向成员写入了一条系统唤醒消息（`Role::Custom` + 结构化元信息）。
    ///
    /// 前端据此渲染为紧凑活动行，而不是用户消息气泡。
    SwarmWake {
        entry_id: String,
        at_ms: u64,
        meta: super::SwarmWakeMeta,
        body: String,
    },
    /// 父会话中的子代理卡片已创建。
    AgentStarted {
        agent: super::agent::AgentInfo,
    },
    /// 子代理运行状态或最新输出变化。
    AgentStatusChanged {
        agent_id: String,
        status: super::agent::AgentStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suspend_reason: Option<super::agent::SuspendReasonKind>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        auto_recovering: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at_ms: Option<u64>,
    },
    /// 其它代理向本会话投递了一条消息（已写入 transcript）。
    AgentMessage {
        /// 来源元信息。
        meta: super::agent::AgentMessageMeta,
        /// 消息正文。
        body: String,
    },
    /// 子代理的完整终态结果已写入父会话；与代理间通信消息区分。
    AgentResult {
        entry_id: String,
        at_ms: u64,
        meta: super::agent::AgentResultMeta,
        body: String,
    },
    /// Fusion Lead 正在收回未显式等待的异步交接；`None` 表示恢复工作。
    FusionWait {
        prompt_id: String,
        agent_id: Option<String>,
    },
    /// 当前会话是否存在尚未收回或未接管的 Fusion 搭档交接。
    FusionPendingChanged {
        pending: bool,
    },
    /// 运行中工具的进度快照（`wait_agent` 和阻塞 `sidekick`）。
    ToolProgress {
        /// 提示 ID。
        prompt_id: String,
        /// 调用 ID，与 [`SessionUpdate::ToolFinished`] 配对。
        tool_call_id: String,
        /// 进度行。
        rows: Vec<super::agent::ToolProgressRow>,
    },
    /// 一批工具调用开始执行；前端可按工具名聚合展示。
    ToolBatchStarted {
        /// 提示 ID。
        prompt_id: String,
        /// 批次 ID。
        batch_id: String,
        /// 批次内的调用，保持模型返回顺序。
        calls: Vec<ToolBatchCall>,
    },
    /// 提示开始。
    PromptStarted {
        /// prompt ID。
        prompt_id: String,
        /// 实际使用的模型 ID。
        model: String,
        /// 开始时间的 UNIX 毫秒时间戳。
        at_ms: u64,
        /// 该次提示写入的用户消息 entry ID；retry、后台唤醒或非用户消息为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_entry_id: Option<String>,
    },
    /// assistant 增量。
    AssistantDelta {
        /// prompt ID。
        prompt_id: String,
        /// 增量内容。
        delta: AssistantDelta,
        /// 正文或思考块的稳定展示 ID，跨增量、运行态快照与最终响应保持一致。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block_id: Option<String>,
    },
    /// 模型仍在生成工具参数；同一 preview_id 的内容采用替换语义。
    ToolPreview {
        prompt_id: String,
        preview_id: String,
        tool_call_id: Option<String>,
        name: Option<String>,
        preview: ToolPreviewContent,
    },
    /// 当前生成结束；仅保留获确认的预览，空列表撤销全部未执行预览。
    ToolPreviewsResolved {
        prompt_id: String,
        calls: Vec<ToolPreviewResolution>,
    },
    /// 当前提示正在等待这些 MCP server 完成首次握手；空列表、随后的
    /// [`SessionUpdate::GenerationStarted`] 或提示结束表示等待已结束。
    McpConnecting {
        prompt_id: String,
        servers: Vec<String>,
    },
    /// 当前提示正在供应商调度门禁排队（限流冷却、并发上限或恢复探活）；
    /// `wait: None`、随后的 [`SessionUpdate::GenerationStarted`] 或提示结束表示等待已结束。
    ProviderWaiting {
        prompt_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<super::lifecycle::LiveProviderWait>,
    },
    /// 新一轮模型生成开始；前端据此限定失败预览的清除边界。
    GenerationStarted {
        prompt_id: String,
    },
    /// 只撤销未提交的生成预览，不显示重试通知。
    GenerationDiscarded {
        prompt_id: String,
    },
    /// 丢弃当前生成的未提交预览，等待自动重试；已完成的工具和会话内容不受影响。
    ///
    /// `message` 是面向人的精简说明（供不解析结构化字段的前端直接展示）；`retry_in_ms`、
    /// `attempt`、`max_attempts` 与 `reason` 供需要本地倒计时与自定义排版的前端直接使用。
    GenerationRetry {
        prompt_id: String,
        message: String,
        /// 距下次重试的等待毫秒数；缺省视为 0（旧 core 未提供时立即倒数到零）。
        #[serde(default)]
        retry_in_ms: u64,
        /// 即将执行的尝试序号（含首次）；缺省表示旧 core 未提供。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        /// 本次重试预算允许的最大尝试次数。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_attempts: Option<u32>,
        /// 单行精简失败原因（不含倒计时与多行诊断）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 用户手动执行的命令开始；后续仍以 `ToolFinished` 回填结果。
    BashStarted {
        tool_call_id: String,
        command: super::bash::BashCommand,
    },
    /// 一次工具调用开始执行（模型直发与 `execute` 沙盒内的嵌套调用共用）。
    ToolStarted {
        /// prompt ID。
        prompt_id: String,
        /// 调用 ID，与后续 [`SessionUpdate::ToolFinished`] 配对。
        tool_call_id: String,
        /// 工具名。
        name: String,
        /// 父调用 ID；`Some` 表示这是 `execute` 沙盒里发起、以该调用为父的嵌套调用。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_call_id: Option<String>,
        /// 参数 JSON 原文：core 实际执行的那一份，前端直接展示。
        arguments: String,
    },
    /// 一次工具调用结束。
    ToolFinished {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval: Option<crate::ApprovalSummary>,
        /// prompt ID。
        prompt_id: String,
        /// 调用 ID。
        tool_call_id: String,
        /// 工具名；与 [`SessionUpdate::ToolStarted`] 同源，前端补建缺席的调用块时据此命名。
        name: String,
        /// 父调用 ID；与 [`SessionUpdate::ToolStarted`] 同源。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_call_id: Option<String>,
        /// 参数 JSON 原文；与 [`SessionUpdate::ToolStarted`] 同源，供前端补建缺席的调用块。
        arguments: String,
        /// 终态。
        status: ToolStatus,
        /// 工具回灌给模型的结果原文。
        result: ToolResult,
        /// 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<String>,
        /// 执行耗时毫秒；`None` 表示不计时。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// 文件变更的结构化 diff；仅 `edit` / `write` 成功时由 core 给出，
        /// 授权弹窗与 transcript 的 diff 渲染都以此为准。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<ToolDiff>,
    },
    /// core 正在等前端授权（与 [`SessionUpdate::PermissionResolved`] 成对）。
    ///
    /// 这两条镜像更新由 **core** 负责发：`ask_permission` 只发反向请求，
    /// 不隐式发通知，好让 transcript 里能内联渲染「等待授权」状态。
    PermissionRequested {
        /// prompt ID。
        prompt_id: String,
        /// 授权请求 ID。
        request_id: String,
        /// 相关调用 ID。
        tool_call_id: String,
    },
    /// 授权询问结束。
    PermissionResolved {
        /// prompt ID。
        prompt_id: String,
        /// 授权请求 ID。
        request_id: String,
        /// 前端选中的选项；`None` 表示前端没给选择（未注册处理器、选项非法、连接中断），core 按拒绝处理。
        option_id: Option<String>,
    },
    /// 提示结束；`message` 与 `session/prompt` 响应的 [`super::prompt::PromptResult::message`] 相同。
    PromptFinished {
        /// prompt ID。
        prompt_id: String,
        /// 权威 assistant 消息。
        message: Message,
        /// 结束原因。
        finish_reason: FinishReason,
        /// token 用量。
        usage: Usage,
    },
    /// 本地循环纠偏、慢请求警告或循环终止；终止时丢弃尚未提交的生成预览。
    GuardNotice {
        prompt_id: String,
        message: String,
        terminal: bool,
        /// 瞬态过程提醒（如等待首字节超时）；一旦开始输出、重试或结束应由前端自动移除。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        transient: bool,
    },
    /// 插件失败：加载或调用出错，且插件因此在本进程内停用。
    ///
    /// 修复插件后需要 `plugin/reload` 或重启 moc 才能恢复；`message` 面向人，
    /// 有 JS 调用栈时是多行文本。
    PluginNotice {
        /// 插件名。
        plugin: String,
        /// 稳定错误码（`E_PLUGIN_*`）。
        code: String,
        /// 失败原因。
        message: String,
    },
    /// 标题变化（core 自动命名或 `session/rename` 之后）。
    TitleChanged {
        /// 新标题。
        title: String,
    },
    /// 锁投影变化。
    LockChanged {
        /// 新的锁投影；`None` 表示锁已释放。
        lock: Option<SessionLockInfo>,
    },
    /// 会话命令执行权限变化。
    PermissionChanged {
        permission: super::session::SessionPermission,
    },
    /// 会话引擎变化（`session/set_engine`；只在空白会话期可能发生）。
    EngineChanged {
        engine: SessionEngine,
    },
    /// 会话自主程度变化（`session/set_autonomy`）。
    AutonomyChanged {
        autonomy: SessionAutonomy,
    },
    /// plan 模式变化（`session/plan_mode`，或计划批准退出 plan）。
    PlanModeChanged {
        active: bool,
    },
    /// Plan 模式下的 Grill 访谈强度变化（`session/set_grill`，或退出 plan 自动归零）。
    GrillChanged {
        intensity: super::plan::GrillIntensity,
    },
    /// 当前 Plan 周期内的访谈决策面包屑列表更新。
    GrillDecisionsUpdated {
        decisions: Vec<super::plan::GrillDecision>,
    },
    /// 会话模型变化（`session/set_model`，或计划模式切换引起的模型覆盖与恢复）。
    ModelChanged {
        model: String,
    },
    /// Fast Mode 开关变化（`session/set_fast_mode`）。
    FastModeChanged {
        enabled: bool,
    },
    /// 会话目标变化（`session/goal` 或 `update_goal` 工具）；`None` 表示目标被清除。
    GoalChanged {
        /// 变更后的当前目标投影。
        goal: Option<super::session::GoalView>,
    },
    /// 当前 Boost 的接力进度；结束或放弃时清空。
    BoostChanged {
        boost: Option<super::BoostSummary>,
    },
    TurboChanged {
        turbo: super::TurboSummary,
    },
    /// core 自动续跑的一轮 goal round 已写入会话（作为一条带来源标记的用户消息）。
    ///
    /// 前端把它渲染成带 `goal round N` 标记的消息块；轮次上限不存在，`round` 只作计数。
    GoalRoundMessage {
        /// 本轮的来源元信息。
        meta: super::session::GoalRoundMeta,
        /// 写入会话的正文。
        body: String,
    },
    /// Todo 清单变化。
    TodoChanged {
        phases: Vec<TodoPhase>,
    },
    /// 隐式注入了一次 todo 提醒；前端按工具样式展示占位行，提醒本身无参数与结果。
    TodoReminder {
        /// prompt ID。
        prompt_id: String,
        /// 仍未完成的待办数。
        open_items: usize,
    },
    /// 提交新计划；`plan` 是该版本的完整投影。
    PlanSubmitted {
        plan: super::plan::PlanInfo,
    },
    /// 计划投影变化（收到批注、被新版取代、批准或拒绝）。
    ///
    /// 前端按 `plan.plan_id` 覆盖本地投影，不要自己推断状态迁移。
    PlanUpdated {
        plan: super::plan::PlanInfo,
    },
    PlanReviewUpdated {
        review: Box<super::PlanReviewSummary>,
    },
    PlanImpossible {
        conclusion: Box<super::PlanImpossible>,
    },
    /// 上下文压缩开始：前端应开始计时，并在完成或失败时原位替换这条提示。
    ///
    /// 只有需要等待上游模型的压缩（`soft` / `grok_build` / `eocc`）才发这条；纯本地裁剪
    /// （`shake`）瞬时可成，不单独占用一条进行中提示。
    ContextCompactionStarted,
    /// 上下文压缩完成。
    ContextCompacted {
        /// 与历史投影同一条 checkpoint 的 ID，用于快照和实时事件去重。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        method: String,
        /// 本次摘要使用的模型选择器；纯本地裁剪或旧服务端省略。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        tokens_before: u64,
        tokens_after: u64,
        /// 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史（`shake`）。
        full: bool,
        /// 逐阶段 token 变化；旧服务端与无操作的压缩省略。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stages: Vec<super::session::CompactStage>,
    },
    /// 上下文压缩失败，用来终止一次 [`SessionUpdate::ContextCompactionStarted`]。
    ContextCompactionFailed {
        /// 失败原因。
        message: String,
    },
    /// 一条 bash 命令开始运行并登记为任务（前台命令同样登记，`origin=foreground`）。
    JobStarted {
        job: super::job::JobInfo,
    },
    /// 任务的非终态变化：转入后台、开始/结束停滞、正在终止。
    JobUpdated {
        job: super::job::JobInfo,
    },
    /// 运行中任务的最新输出尾部；每个任务最多每秒一条，只在有新输出时发送。
    JobOutput {
        job_id: String,
        tool_call_id: String,
        /// 最后几行输出（整段替换，不是增量）。
        tail: String,
    },
    /// 任务结束；`job.status` 为终态。
    JobFinished {
        job: super::job::JobInfo,
    },
    /// 一条任务通知已写入历史、将随本轮提示送达模型。
    ///
    /// 与 `JobFinished` 的区别：后者是进程终态事件（通知可能还在排队）；
    /// 本条在通知真正进上下文时发送，`body` 是送达原文，`job` 是投递时的任务快照。
    /// 前端把它渲染成卡片而不是便签，让人看到模型被告知了什么。
    JobNotified {
        /// 对应 transcript entry ID。
        entry_id: String,
        /// 写入时间的 UNIX 毫秒时间戳。
        at_ms: u64,
        /// 投递时的任务快照。
        job: super::job::JobInfo,
        /// 通知原文（含 `<system-reminder>` 外壳）。
        body: String,
    },
    /// 持续推理截止时间（RFC 3339），同一轮按最新值替换。
    PersistentDeadline {
        prompt_id: String,
        deadline: String,
        /// Codex 在客户端计时，不代表上游已确认托管时钟。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        local: bool,
    },
    /// 上游实际使用的模型或推理强度与本地请求不一致。
    ///
    /// 网关可能静默改写模型（降级 / 映射）或降低推理强度；每次上游请求完成后由
    /// core 比对一次，只在不一致时推送。前端应把它渲染成醒目的告警，并在重复
    /// 出现时替换而非堆叠。
    UpstreamMismatch {
        /// prompt ID。
        prompt_id: String,
        /// 每一处不一致；至少一项（空列表没有任何意义，core 不会发送）。
        fields: Vec<UpstreamFieldMismatch>,
    },
    /// 疑似上游路由异常或模型降智的实验性检测提醒（首次命中或同波升级证据时推送）。
    DegradationNotice {
        /// 对应的会话日志条目 ID。
        entry_id: String,
        /// 写入时间的 UNIX 毫秒时间戳。
        at_ms: u64,
        /// 结构化提醒与实测证据。
        notice: super::session::DegradationNoticeInfo,
    },
    /// 用户已点击 Dismiss 静音某一波疑似降智提醒（广播给同会话在线前端同步隐藏）。
    DegradationDismissed {
        wave_id: String,
    },
    /// 一条补充消息已经由 core 写入当前会话。
    ///
    /// 前端收到前将该消息保留在待发送区，收到后移入转写。
    /// `id` 为 `session/steer` 返回的 core ID，`text` 用于事件先于 RPC 响应到达时直接展示。
    SteeringApplied {
        /// core 分配的 steering ID。
        id: u64,
        /// 已写入会话的正文文本；图片消息可能为空。
        text: String,
        /// 已写入会话的用户消息 entry ID；缺失时为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_id: Option<String>,
    },
    /// 提示内不可恢复错误。
    Error {
        prompt_id: String,
        message: String,
        retryable: bool,
    },
    /// `session/retry` 已剪除前一次未完成的尾部输出，前端应撤回对应预览块。
    ///
    /// 该事件紧跟在进行中的重试之前到达，被剪除内容已从会话日志中移除。
    /// `replayed_tools` 为 `true` 时表示对应工具调用保留重放，其所属 assistant 消息仍有效。
    PromptRewound {
        replayed_tools: bool,
    },
    /// 浏览器会话状态变化（启动、导航、控制权切换、人工介入暂停、关闭）。
    BrowserStateChanged {
        state: super::browser::BrowserStateSnapshot,
    },
    /// 浏览器原子动作视觉提示（点击/输入/滚动/导航），驱动前端 AI 光标与步骤胶囊。
    BrowserActionHint {
        hint: super::browser::BrowserActionHint,
    },
    /// Core 受理并开始执行一项操作。
    OperationStarted {
        operation_id: String,
        kind: super::lifecycle::OperationKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
        started_at_ms: u64,
    },
    /// Core 托管的操作完成持久化与清理后的终态通知。
    OperationFinished {
        outcome: super::lifecycle::OperationOutcomeSummary,
    },
    /// 主操作槽取得、原子交接或真正释放。
    MainSlotChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    QueueChanged {
        queue: super::QueueSnapshot,
    },
    /// 用户消息已提交落库（多端在线观察者据此同步另一端发出的输入，发起端按 `entry.id` 合并）。
    UserMessageCommitted {
        entry: Box<super::session::TranscriptEntry>,
    },
    /// 单轮 assistant 模型响应已提交落库（完成多轮工具调用中间轮次 live → 持久化交接）。
    AssistantResponseCommitted {
        prompt_id: String,
        entry: Box<super::session::TranscriptEntry>,
    },
    /// 历史被截断或重写（rewind / redo / reask / compacted），通知在线观察者同步最新历史。
    HistoryReset {
        reason: super::lifecycle::HistoryResetReason,
    },
    /// Core 登记了一条待处理用户交互（ask / 权限确认）。
    InteractionRequested {
        interaction: Box<super::lifecycle::PendingInteraction>,
    },
    /// 待处理用户交互已原子结算（作答、跳过、取消或前端不支持），所有前端应关闭对应交互界面。
    InteractionResolved {
        interaction_id: String,
        source_session_id: String,
        operation_id: String,
        resolution: super::lifecycle::InteractionResolution,
    },
    /// 旁路问答事件（统一进入带 `epoch`/`seq` 的有序会话事件流）。
    BtwEvent {
        operation_id: String,
        request_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        update: super::btw::BtwUpdate,
    },
    /// 工作树创建与依赖复原阶段进度。
    WorktreePrepareProgress {
        phase: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default)]
        done: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// 会话关联的工作树状态或目录发生变化（就绪、失败结算、回收、重建或切回主仓库）。
    WorktreeChanged {
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<super::worktree::SessionWorktreeMeta>,
    },
    /// 会话已被显式卸载或删除，旧订阅随之失效。
    SessionUnloaded,
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    SessionUpdate,
    tag = "type",
    deny_unknown = false,
    variants = [
        "swarm_changed" => SwarmChanged { summary: req },
        "swarm_activity_changed" => SwarmActivityChanged { swarm_id: req, member: req, activity: opt },
        "swarm_wake" => SwarmWake { entry_id: req, at_ms: req, meta: req, body: req },
        "agent_started" => AgentStarted { agent: req },
        "agent_status_changed" => AgentStatusChanged {
            agent_id: req,
            status: req,
            last_message: opt,
            suspend_reason: opt,
            auto_recovering: opt,
            retry_at_ms: opt,
        },
        "agent_message" => AgentMessage { meta: req, body: req },
        "agent_result" => AgentResult { entry_id: req, at_ms: req, meta: req, body: req },
        "fusion_wait" => FusionWait { prompt_id: req, agent_id: opt },
        "fusion_pending_changed" => FusionPendingChanged { pending: req },
        "tool_progress" => ToolProgress { prompt_id: req, tool_call_id: req, rows: req },
        "tool_batch_started" => ToolBatchStarted { prompt_id: req, batch_id: req, calls: req },
        "prompt_started" => PromptStarted { prompt_id: req, model: req, at_ms: req, user_entry_id: opt },
        "assistant_delta" => AssistantDelta { prompt_id: req, delta: req, block_id: opt },
        "tool_preview" => ToolPreview { prompt_id: req, preview_id: req, tool_call_id: opt, name: opt, preview: req },
        "tool_previews_resolved" => ToolPreviewsResolved { prompt_id: req, calls: req },
        "mcp_connecting" => McpConnecting { prompt_id: req, servers: req },
        "provider_waiting" => ProviderWaiting { prompt_id: req, wait: opt },
        "generation_started" => GenerationStarted { prompt_id: req },
        "generation_discarded" => GenerationDiscarded { prompt_id: req },
        "generation_retry" => GenerationRetry {
            prompt_id: req,
            message: req,
            retry_in_ms: opt,
            attempt: opt,
            max_attempts: opt,
            reason: opt,
        },
        "bash_started" => BashStarted { tool_call_id: req, command: req },
        "tool_started" => ToolStarted {
            prompt_id: req,
            tool_call_id: req,
            name: req,
            parent_tool_call_id: opt,
            arguments: req,
        },
        "tool_finished" => ToolFinished {
            approval: opt,
            prompt_id: req,
            tool_call_id: req,
            name: req,
            parent_tool_call_id: opt,
            arguments: req,
            status: req,
            result: req,
            display: opt,
            duration_ms: opt,
            diff: opt,
        },
        "permission_requested" => PermissionRequested { prompt_id: req, request_id: req, tool_call_id: req },
        "permission_resolved" => PermissionResolved { prompt_id: req, request_id: req, option_id: opt },
        "prompt_finished" => PromptFinished { prompt_id: req, message: req, finish_reason: req, usage: req },
        "guard_notice" => GuardNotice { prompt_id: req, message: req, terminal: req, transient: opt },
        "plugin_notice" => PluginNotice { plugin: req, code: req, message: req },
        "title_changed" => TitleChanged { title: req },
        "lock_changed" => LockChanged { lock: opt },
        "permission_changed" => PermissionChanged { permission: req },
        "engine_changed" => EngineChanged { engine: req },
        "autonomy_changed" => AutonomyChanged { autonomy: req },
        "plan_mode_changed" => PlanModeChanged { active: req },
        "grill_changed" => GrillChanged { intensity: req },
        "grill_decisions_updated" => GrillDecisionsUpdated { decisions: req },
        "model_changed" => ModelChanged { model: req },
        "fast_mode_changed" => FastModeChanged { enabled: req },
        "goal_changed" => GoalChanged { goal: opt },
        "boost_changed" => BoostChanged { boost: opt },
        "turbo_changed" => TurboChanged { turbo: req },
        "goal_round_message" => GoalRoundMessage { meta: req, body: req },
        "todo_changed" => TodoChanged { phases: req },
        "todo_reminder" => TodoReminder { prompt_id: req, open_items: req },
        "plan_submitted" => PlanSubmitted { plan: req },
        "plan_updated" => PlanUpdated { plan: req },
        "plan_review_updated" => PlanReviewUpdated { review: req },
        "plan_impossible" => PlanImpossible { conclusion: req },
        "context_compaction_started" => ContextCompactionStarted,
        "context_compacted" => ContextCompacted {
            entry_id: opt,
            duration_ms: opt,
            method: req,
            model: opt,
            tokens_before: req,
            tokens_after: req,
            full: req,
            stages: opt,
        },
        "context_compaction_failed" => ContextCompactionFailed { message: req },
        "job_started" => JobStarted { job: req },
        "job_updated" => JobUpdated { job: req },
        "job_output" => JobOutput { job_id: req, tool_call_id: req, tail: req },
        "job_finished" => JobFinished { job: req },
        "job_notified" => JobNotified { entry_id: req, at_ms: req, job: req, body: req },
        "persistent_deadline" => PersistentDeadline { prompt_id: req, deadline: req, local: opt },
        "upstream_mismatch" => UpstreamMismatch { prompt_id: req, fields: req },
        "degradation_notice" => DegradationNotice { entry_id: req, at_ms: req, notice: req },
        "degradation_dismissed" => DegradationDismissed { wave_id: req },
        "steering_applied" => SteeringApplied { id: req, text: req, entry_id: opt },
        "error" => Error { prompt_id: req, message: req, retryable: req },
        "prompt_rewound" => PromptRewound { replayed_tools: req },
        "browser_state_changed" => BrowserStateChanged { state: req },
        "browser_action_hint" => BrowserActionHint { hint: req },
        "operation_started" => OperationStarted {
            operation_id: req,
            kind: req,
            prompt_id: opt,
            started_at_ms: req,
        },
        "operation_finished" => OperationFinished { outcome: req },
        "main_slot_changed" => MainSlotChanged { operation_id: opt },
        "queue_changed" => QueueChanged { queue: req },
        "user_message_committed" => UserMessageCommitted { entry: req },
        "assistant_response_committed" => AssistantResponseCommitted { prompt_id: req, entry: req },
        "history_reset" => HistoryReset { reason: req },
        "interaction_requested" => InteractionRequested { interaction: req },
        "interaction_resolved" => InteractionResolved {
            interaction_id: req,
            source_session_id: req,
            operation_id: req,
            resolution: req,
        },
        "btw_event" => BtwEvent {
            operation_id: req,
            request_id: req,
            question: opt,
            update: req,
        },
        "worktree_prepare_progress" => WorktreePrepareProgress {
            phase: req,
            detail: opt,
            done: opt,
            error: opt,
        },
        "worktree_changed" => WorktreeChanged {
            cwd: req,
            worktree: opt,
        },
        "session_unloaded" => SessionUnloaded,
    ]
);

/// 一处「本地请求值 ≠ 上游回显值」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UpstreamFieldMismatch {
    /// 被改写的字段。
    pub field: UpstreamField,
    /// 本地写入请求的值。
    pub requested: String,
    /// 上游回显的值。
    pub reported: String,
}

/// 可能被上游静默改写的请求字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum UpstreamField {
    /// 模型 id（上游 `model` 字段）。
    Model,
    /// 推理强度（线上原文，未经 moc-llm 侧的名称映射还原）。
    Effort,
}

/// assistant 增量。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantDelta {
    /// 正文增量。
    Text {
        /// 增量文本。
        delta: String,
    },
    /// 思维链增量。
    Reasoning {
        /// 增量文本。
        delta: String,
    },
    /// token 用量刷新。
    Usage {
        /// 用量。
        usage: Usage,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    AssistantDelta,
    tag = "type",
    deny_unknown = false,
    variants = [
        "text" => Text { delta: req },
        "reasoning" => Reasoning { delta: req },
        "usage" => Usage { usage: req },
    ]
);

/// `session/prompt` 的提示结束通知与响应共用的构造。
impl SessionUpdate {
    /// 提示开始。
    pub fn prompt_started(
        prompt_id: impl Into<String>,
        model: impl Into<String>,
        at_ms: u64,
    ) -> Self {
        Self::PromptStarted {
            prompt_id: prompt_id.into(),
            model: model.into(),
            at_ms,
            user_entry_id: None,
        }
    }

    /// assistant 增量。
    pub fn delta(prompt_id: impl Into<String>, delta: AssistantDelta) -> Self {
        Self::AssistantDelta {
            prompt_id: prompt_id.into(),
            delta,
            block_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentPart, Role};
    use serde_json::json;

    fn usage() -> Usage {
        Usage {
            input_tokens: 12,
            output_tokens: 3,
            ..Usage::default()
        }
    }

    #[test]
    fn notification_shape() {
        assert_eq!(<SessionUpdateMethod as Method>::NAME, "session/update");
        let params = SessionUpdateParams {
            session_id: "ses_7f3a".into(),
            subscription_id: "sub_1".into(),
            epoch: 1,
            seq: 2,
            operation_id: Some("op_1".into()),
            update: SessionUpdate::delta(
                "prompt_1",
                AssistantDelta::Text {
                    delta: "好的".into(),
                },
            ),
        };
        assert_eq!(
            serde_json::to_value(&params).expect("可序列化"),
            json!({
                "session_id": "ses_7f3a",
                "subscription_id": "sub_1",
                "epoch": 1,
                "seq": 2,
                "operation_id": "op_1",
                "update": {
                    "type": "assistant_delta",
                    "prompt_id": "prompt_1",
                    "delta": { "type": "text", "delta": "好的" }
                }
            })
        );
    }

    #[test]
    fn every_variant_shape() {
        let agent_info = crate::methods::AgentInfo {
            id: "ses_child".into(),
            parent_id: "ses_parent".into(),
            title: "child".into(),
            model: "p/model".into(),
            cwd: "/tmp".into(),
            preset: None,
            status: crate::methods::AgentStatus::Queued,
            created_at_ms: 1,
            updated_at_ms: 1,
            last_message: None,
            suspend_reason: None,
            auto_recovering: false,
            retry_at_ms: None,
        };
        let cases = [
            (
                SessionUpdate::prompt_started("prompt_1", "deepseek-flash", 1_724_000_000_000),
                json!({ "type": "prompt_started", "prompt_id": "prompt_1", "model": "deepseek-flash", "at_ms": 1_724_000_000_000u64 }),
            ),
            (
                SessionUpdate::delta(
                    "prompt_1",
                    AssistantDelta::Reasoning {
                        delta: "想".into()
                    },
                ),
                json!({ "type": "assistant_delta", "prompt_id": "prompt_1", "delta": { "type": "reasoning", "delta": "想" } }),
            ),
            (
                SessionUpdate::delta("prompt_1", AssistantDelta::Usage { usage: usage() }),
                json!({ "type": "assistant_delta", "prompt_id": "prompt_1", "delta": { "type": "usage", "usage": { "input_tokens": 12, "output_tokens": 3, "total_tokens": null, "cached_input_tokens": null, "cache_creation_input_tokens": null, "reasoning_tokens": null } } }),
            ),
            (
                SessionUpdate::ToolStarted {
                    prompt_id: "prompt_1".into(),
                    tool_call_id: "call_9".into(),
                    name: "bash".into(),
                    parent_tool_call_id: None,
                    arguments: "{\"command\":\"ls\"}".into(),
                },
                json!({ "type": "tool_started", "prompt_id": "prompt_1", "tool_call_id": "call_9", "name": "bash", "arguments": "{\"command\":\"ls\"}" }),
            ),
            (
                SessionUpdate::ToolStarted {
                    prompt_id: "prompt_1".into(),
                    tool_call_id: "call_0:1".into(),
                    name: "read".into(),
                    parent_tool_call_id: Some("call_0".into()),
                    arguments: "{\"path\":\"a.rs\"}".into(),
                },
                json!({ "type": "tool_started", "prompt_id": "prompt_1", "tool_call_id": "call_0:1", "name": "read", "parent_tool_call_id": "call_0", "arguments": "{\"path\":\"a.rs\"}" }),
            ),
            (
                SessionUpdate::ToolFinished {
                    approval: None,
                    prompt_id: "prompt_1".into(),
                    tool_call_id: "call_9".into(),
                    name: "bash".into(),
                    parent_tool_call_id: None,
                    arguments: "{\"command\":\"cargo test\"}".into(),
                    status: ToolStatus::Denied,
                    result: ToolResult {
                        tool_call_id: "call_9".into(),
                        content: "用户拒绝".into(),
                        is_error: true,

                        images: Vec::new(),
                    },
                    display: None,
                    duration_ms: None,
                    diff: None,
                },
                json!({ "type": "tool_finished", "prompt_id": "prompt_1", "tool_call_id": "call_9", "name": "bash", "arguments": "{\"command\":\"cargo test\"}", "status": "denied", "result": { "tool_call_id": "call_9", "content": "用户拒绝", "is_error": true } }),
            ),
            (
                SessionUpdate::ToolFinished {
                    approval: None,
                    prompt_id: "prompt_1".into(),
                    tool_call_id: "call_9".into(),
                    name: "edit".into(),
                    parent_tool_call_id: Some("call_8".into()),
                    arguments: "{\"path\":\"/tmp/a.rs\"}".into(),
                    status: ToolStatus::Completed,
                    result: ToolResult {
                        tool_call_id: "call_9".into(),
                        content: "已编辑".into(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    display: None,
                    duration_ms: Some(12),
                    diff: Some(ToolDiff {
                        files: vec![super::super::diff::ToolFileDiff {
                            path: "/tmp/a.rs".into(),
                            hunks: vec![super::super::diff::DiffHunk {
                                old_start: 1,
                                new_start: 1,
                                lines: vec![super::super::diff::DiffLine {
                                    kind: super::super::diff::DiffLineKind::Delete,
                                    old_no: Some(1),
                                    new_no: None,
                                    text: "旧行".into(),
                                }],
                            }],
                        }],
                        truncated: false,
                    }),
                },
                json!({ "type": "tool_finished", "prompt_id": "prompt_1", "tool_call_id": "call_9", "name": "edit", "parent_tool_call_id": "call_8", "arguments": "{\"path\":\"/tmp/a.rs\"}", "status": "completed", "result": { "tool_call_id": "call_9", "content": "已编辑", "is_error": false }, "duration_ms": 12, "diff": { "files": [{ "path": "/tmp/a.rs", "hunks": [{ "old_start": 1, "new_start": 1, "lines": [{ "kind": "delete", "old_no": 1, "text": "旧行" }] }] }], "truncated": false } }),
            ),
            (
                SessionUpdate::PermissionRequested {
                    prompt_id: "prompt_1".into(),
                    request_id: "perm_1".into(),
                    tool_call_id: "call_9".into(),
                },
                json!({ "type": "permission_requested", "prompt_id": "prompt_1", "request_id": "perm_1", "tool_call_id": "call_9" }),
            ),
            (
                SessionUpdate::PermissionResolved {
                    prompt_id: "prompt_1".into(),
                    request_id: "perm_1".into(),
                    option_id: None,
                },
                json!({ "type": "permission_resolved", "prompt_id": "prompt_1", "request_id": "perm_1", "option_id": null }),
            ),
            (
                SessionUpdate::PromptFinished {
                    prompt_id: "prompt_1".into(),
                    message: Message {
                        role: Role::Assistant,
                        content: crate::message_content![ContentPart::Text("好的".into())],
                    },
                    finish_reason: FinishReason::Stop,
                    usage: usage(),
                },
                json!({ "type": "prompt_finished", "prompt_id": "prompt_1", "message": { "role": "Assistant", "content": [{ "Text": "好的" }] }, "finish_reason": "Stop", "usage": { "input_tokens": 12, "output_tokens": 3, "total_tokens": null, "cached_input_tokens": null, "cache_creation_input_tokens": null, "reasoning_tokens": null } }),
            ),
            (
                SessionUpdate::TitleChanged {
                    title: "新标题".into(),
                },
                json!({ "type": "title_changed", "title": "新标题" }),
            ),
            (
                SessionUpdate::LockChanged {
                    lock: Some(SessionLockInfo {
                        pid: 7,
                        frontend: "tui".into(),
                        process_name: None,
                        acquired_at_ms: 5,
                    }),
                },
                json!({ "type": "lock_changed", "lock": { "pid": 7, "frontend": "tui", "acquired_at_ms": 5 } }),
            ),
            (
                SessionUpdate::LockChanged { lock: None },
                json!({ "type": "lock_changed", "lock": null }),
            ),
            (
                SessionUpdate::EngineChanged {
                    engine: SessionEngine::Ptc,
                },
                json!({ "type": "engine_changed", "engine": "ptc" }),
            ),
            (
                SessionUpdate::AutonomyChanged {
                    autonomy: SessionAutonomy::Unattended,
                },
                json!({ "type": "autonomy_changed", "autonomy": "unattended" }),
            ),
            (
                SessionUpdate::PlanModeChanged { active: true },
                json!({ "type": "plan_mode_changed", "active": true }),
            ),
            (
                SessionUpdate::GrillChanged {
                    intensity: crate::GrillIntensity::Balanced,
                },
                json!({ "type": "grill_changed", "intensity": "balanced" }),
            ),
            (
                SessionUpdate::GrillDecisionsUpdated {
                    decisions: Vec::new(),
                },
                json!({ "type": "grill_decisions_updated", "decisions": [] }),
            ),
            (
                SessionUpdate::FastModeChanged { enabled: true },
                json!({ "type": "fast_mode_changed", "enabled": true }),
            ),
            (
                SessionUpdate::ModelChanged {
                    model: "deepseek-v4".into(),
                },
                json!({ "type": "model_changed", "model": "deepseek-v4" }),
            ),
            (
                SessionUpdate::TodoChanged { phases: Vec::new() },
                json!({ "type": "todo_changed", "phases": [] }),
            ),
            (
                SessionUpdate::TodoReminder {
                    prompt_id: "p1".into(),
                    open_items: 3,
                },
                json!({ "type": "todo_reminder", "prompt_id": "p1", "open_items": 3 }),
            ),
            (
                SessionUpdate::PlanSubmitted {
                    plan: crate::methods::plan::PlanInfo {
                        plan_id: "plan_1".into(),
                        title: "标题".into(),
                        path: "/tmp/plan.md".into(),
                        markdown: "# 计划".into(),
                        status: crate::methods::plan::PlanStatus::Submitted,
                        version: 1,
                        previous_plan_id: None,
                        annotations: Vec::new(),
                    },
                },
                json!({
                    "type": "plan_submitted",
                    "plan": {
                        "plan_id": "plan_1", "title": "标题", "path": "/tmp/plan.md",
                        "markdown": "# 计划", "status": "submitted", "version": 1
                    }
                }),
            ),
            (
                SessionUpdate::ContextCompactionStarted,
                json!({ "type": "context_compaction_started" }),
            ),
            (
                SessionUpdate::ContextCompacted {
                    entry_id: None,
                    duration_ms: None,
                    method: "soft".into(),
                    model: None,
                    tokens_before: 10,
                    tokens_after: 4,
                    full: true,
                    stages: Vec::new(),
                },
                json!({ "type": "context_compacted", "method": "soft", "tokens_before": 10, "tokens_after": 4, "full": true }),
            ),
            (
                SessionUpdate::ContextCompacted {
                    entry_id: None,
                    duration_ms: None,
                    method: "shake".into(),
                    model: None,
                    tokens_before: 10,
                    tokens_after: 7,
                    full: false,
                    stages: Vec::new(),
                },
                json!({ "type": "context_compacted", "method": "shake", "tokens_before": 10, "tokens_after": 7, "full": false }),
            ),
            (
                SessionUpdate::ContextCompacted {
                    entry_id: None,
                    duration_ms: None,
                    method: "soft".into(),
                    model: Some("test/compact:low".into()),
                    tokens_before: 10,
                    tokens_after: 4,
                    full: true,
                    stages: vec![
                        crate::CompactStage {
                            method: "shake".into(),
                            tokens_before: 10,
                            tokens_after: 7,
                        },
                        crate::CompactStage {
                            method: "soft".into(),
                            tokens_before: 7,
                            tokens_after: 4,
                        },
                    ],
                },
                json!({ "type": "context_compacted", "method": "soft", "model": "test/compact:low", "tokens_before": 10, "tokens_after": 4, "full": true,
                    "stages": [
                        { "method": "shake", "tokens_before": 10, "tokens_after": 7 },
                        { "method": "soft", "tokens_before": 7, "tokens_after": 4 }
                    ] }),
            ),
            (
                SessionUpdate::ContextCompactionFailed {
                    message: "上游不可用".into(),
                },
                json!({ "type": "context_compaction_failed", "message": "上游不可用" }),
            ),
            (
                SessionUpdate::JobOutput {
                    job_id: "job_1".into(),
                    tool_call_id: "call_1".into(),
                    tail: "Compiling moc".into(),
                },
                json!({ "type": "job_output", "job_id": "job_1", "tool_call_id": "call_1", "tail": "Compiling moc" }),
            ),
            (
                SessionUpdate::UpstreamMismatch {
                    prompt_id: "prompt_1".into(),
                    fields: vec![
                        UpstreamFieldMismatch {
                            field: UpstreamField::Model,
                            requested: "glm-5.3".into(),
                            reported: "glm-5.3-air".into(),
                        },
                        UpstreamFieldMismatch {
                            field: UpstreamField::Effort,
                            requested: "max".into(),
                            reported: "high".into(),
                        },
                    ],
                },
                json!({ "type": "upstream_mismatch", "prompt_id": "prompt_1", "fields": [
                    { "field": "model", "requested": "glm-5.3", "reported": "glm-5.3-air" },
                    { "field": "effort", "requested": "max", "reported": "high" },
                ] }),
            ),
            (
                SessionUpdate::DegradationNotice {
                    entry_id: "e_deg".into(),
                    at_ms: 42,
                    notice: crate::methods::DegradationNoticeInfo {
                        wave_id: "wave_1".into(),
                        model: "p/m".into(),
                        signals: vec!["upstream_tokens".into()],
                        summary: "token 2.15×".into(),
                        evidence: vec!["detail".into()],
                        dismissed: false,
                    },
                },
                json!({
                    "type": "degradation_notice",
                    "entry_id": "e_deg",
                    "at_ms": 42,
                    "notice": {
                        "wave_id": "wave_1",
                        "model": "p/m",
                        "signals": ["upstream_tokens"],
                        "summary": "token 2.15×",
                        "evidence": ["detail"],
                    }
                }),
            ),
            (
                SessionUpdate::DegradationDismissed {
                    wave_id: "wave_1".into(),
                },
                json!({ "type": "degradation_dismissed", "wave_id": "wave_1" }),
            ),
            (
                SessionUpdate::AgentStarted {
                    agent: agent_info.clone(),
                },
                json!({"type":"agent_started","agent":serde_json::to_value(&agent_info).unwrap()}),
            ),
            (
                SessionUpdate::AgentStatusChanged {
                    agent_id: "ses_child".into(),
                    status: crate::methods::AgentStatus::Running,
                    last_message: None,
                    suspend_reason: None,
                    auto_recovering: false,
                    retry_at_ms: None,
                },
                json!({"type":"agent_status_changed","agent_id":"ses_child","status":"running"}),
            ),
            (
                SessionUpdate::AgentMessage {
                    meta: crate::methods::AgentMessageMeta {
                        from_id: "ses_parent".into(),
                        from_title: "主会话".into(),
                        delivery: crate::methods::AgentMessageOutcome::Injected,
                    },
                    body: "继续处理".into(),
                },
                json!({
                    "type": "agent_message",
                    "meta": {
                        "from_id": "ses_parent",
                        "from_title": "主会话",
                        "delivery": "injected"
                    },
                    "body": "继续处理"
                }),
            ),
            (
                SessionUpdate::ToolProgress {
                    prompt_id: "prompt_1".into(),
                    tool_call_id: "call_9".into(),
                    rows: vec![crate::methods::ToolProgressRow {
                        activity: None,
                        agent_id: "ses_child".into(),
                        title: "子代理 A".into(),
                        status: crate::methods::AgentStatus::Running,
                        elapsed_ms: 1_200,
                        suspend_reason: None,
                        auto_recovering: false,
                        retry_at_ms: None,
                    }],
                },
                json!({
                    "type": "tool_progress",
                    "prompt_id": "prompt_1",
                    "tool_call_id": "call_9",
                    "rows": [{
                        "agent_id": "ses_child",
                        "title": "子代理 A",
                        "status": "running",
                        "elapsed_ms": 1200
                    }]
                }),
            ),
            (
                SessionUpdate::SteeringApplied {
                    id: 7,
                    text: "先保留原文件".into(),
                    entry_id: Some("entry_7".into()),
                },
                json!({ "type": "steering_applied", "id": 7, "text": "先保留原文件", "entry_id": "entry_7" }),
            ),
            (
                SessionUpdate::ProviderWaiting {
                    prompt_id: "prompt_1".into(),
                    wait: Some(crate::methods::lifecycle::LiveProviderWait {
                        provider: "cpa-cx".into(),
                        kind: crate::methods::lifecycle::ProviderWaitKind::Cooldown,
                        wait_ms: Some(12_000),
                        in_flight: None,
                        limit: None,
                        message: "12.0s 后发送请求 · 供应商 cpa-cx 限流冷却中".into(),
                        at_ms: 1_700_000_000_000,
                    }),
                },
                json!({
                    "type": "provider_waiting",
                    "prompt_id": "prompt_1",
                    "wait": {
                        "provider": "cpa-cx",
                        "kind": "cooldown",
                        "wait_ms": 12_000,
                        "message": "12.0s 后发送请求 · 供应商 cpa-cx 限流冷却中",
                        "at_ms": 1_700_000_000_000u64
                    }
                }),
            ),
            (
                SessionUpdate::GenerationDiscarded {
                    prompt_id: "prompt_1".into(),
                },
                json!({"type": "generation_discarded", "prompt_id": "prompt_1"}),
            ),
            (
                SessionUpdate::GenerationRetry {
                    prompt_id: "prompt_1".into(),
                    message: "2.5s 后重试（2/10）· HTTP 502 网关收到无效上游响应".into(),
                    retry_in_ms: 2500,
                    attempt: Some(2),
                    max_attempts: Some(10),
                    reason: Some("HTTP 502 网关收到无效上游响应".into()),
                },
                json!({
                    "type": "generation_retry",
                    "prompt_id": "prompt_1",
                    "message": "2.5s 后重试（2/10）· HTTP 502 网关收到无效上游响应",
                    "retry_in_ms": 2500,
                    "attempt": 2,
                    "max_attempts": 10,
                    "reason": "HTTP 502 网关收到无效上游响应"
                }),
            ),
            (
                SessionUpdate::GuardNotice {
                    prompt_id: "prompt_1".into(),
                    message: "等待响应".into(),
                    terminal: false,
                    transient: true,
                },
                json!({
                    "type": "guard_notice",
                    "prompt_id": "prompt_1",
                    "message": "等待响应",
                    "terminal": false,
                    "transient": true
                }),
            ),
            (
                SessionUpdate::Error {
                    prompt_id: "prompt_1".into(),
                    message: "失败".into(),
                    retryable: false,
                },
                json!({ "type": "error", "prompt_id": "prompt_1", "message": "失败", "retryable": false }),
            ),
            (
                SessionUpdate::PromptRewound {
                    replayed_tools: false,
                },
                json!({ "type": "prompt_rewound", "replayed_tools": false }),
            ),
            (
                SessionUpdate::BrowserStateChanged {
                    state: crate::methods::browser::BrowserStateSnapshot {
                        session_id: "ses_1".into(),
                        active: true,
                        url: "https://example.com".into(),
                        title: "Example".into(),
                        viewport_width: 1280,
                        viewport_height: 800,
                        tab_count: 1,
                        tabs: Vec::new(),
                        control_mode: crate::methods::browser::BrowserControlMode::Agent,
                        pause_reason: None,
                        cursor_state: crate::methods::browser::BrowserCursorState::Browsing,
                        last_action_label: Some("Navigate".into()),
                        headless: true,
                        agent_busy: false,
                        agent_waiting_control: false,
                        console_error_count: 0,
                        network_error_count: 0,
                        is_loading: false,
                        can_go_back: false,
                        can_go_forward: false,
                        favicon: None,
                        security: crate::methods::browser::BrowserSecurityLevel::Secure,
                        load_error: None,
                        page_theme: crate::methods::browser::BrowserPageTheme::Light,
                        click_seq: 0,
                        scroll_direction: None,
                        step_started_at_ms: None,
                    },
                },
                json!({
                    "type": "browser_state_changed",
                    "state": {
                        "session_id": "ses_1",
                        "active": true,
                        "url": "https://example.com",
                        "title": "Example",
                        "viewport_width": 1280,
                        "viewport_height": 800,
                        "tab_count": 1,
                        "control_mode": "agent",
                        "cursor_state": "browsing",
                        "last_action_label": "Navigate",
                        "headless": true,
                        "agent_busy": false,
                        "agent_waiting_control": false,
                        "console_error_count": 0,
                        "network_error_count": 0,
                        "is_loading": false,
                        "can_go_back": false,
                        "can_go_forward": false,
                        "security": "secure",
                        "page_theme": "light",
                        "click_seq": 0
                    }
                }),
            ),
            (
                SessionUpdate::BrowserActionHint {
                    hint: crate::methods::browser::BrowserActionHint {
                        session_id: "ses_1".into(),
                        action: "click".into(),
                        label: "Click Sign in".into(),
                        x: Some(120.5),
                        y: Some(64.0),
                        width: Some(80.0),
                        height: Some(32.0),
                        cursor_state: crate::methods::browser::BrowserCursorState::Clicking,
                        timestamp_ms: 42,
                        click_seq: 1,
                        scroll_direction: None,
                        page_theme: crate::methods::browser::BrowserPageTheme::Light,
                    },
                },
                json!({
                    "type": "browser_action_hint",
                    "hint": {
                        "session_id": "ses_1",
                        "action": "click",
                        "label": "Click Sign in",
                        "x": 120.5,
                        "y": 64.0,
                        "width": 80.0,
                        "height": 32.0,
                        "cursor_state": "clicking",
                        "timestamp_ms": 42,
                        "click_seq": 1,
                        "page_theme": "light"
                    }
                }),
            ),
        ];
        for (update, expected) in cases {
            let actual = serde_json::to_value(&update).expect("可序列化");
            assert_eq!(actual, expected);
            let round_trip: SessionUpdate = serde_json::from_value(actual).expect("可反序列化");
            assert_eq!(round_trip, update);
        }
        // 旧 core 的 generation_retry 没有 retry_in_ms：按缺省 0 接收。
        let legacy: SessionUpdate = serde_json::from_value(
            json!({ "type": "generation_retry", "prompt_id": "prompt_1", "message": "重试" }),
        )
        .expect("缺省字段兼容");
        assert!(matches!(
            legacy,
            SessionUpdate::GenerationRetry { retry_in_ms: 0, .. }
        ));
    }

    #[test]
    fn unknown_type_is_rejected() {
        // 前端「忽略未知更新」的落地方式：解析失败即整条丢弃，不让连接受影响
        assert!(
            serde_json::from_value::<SessionUpdate>(json!({ "type": "future_thing", "x": 1 }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<AssistantDelta>(json!({ "type": "future_delta" })).is_err()
        );
    }
}
