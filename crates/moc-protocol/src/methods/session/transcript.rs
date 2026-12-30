use super::super::diff::ToolDiff;
use super::super::job::JobInfo;
use super::GoalRoundMeta;
use serde::Deserialize;
use serde::Serialize;

/// PTC 中由 JavaScript 发起的嵌套工具调用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TranscriptChildCall {
    pub id: String,
    pub parent_tool_call_id: String,
    pub name: String,
    pub arguments: String,
    pub result: String,
    pub status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// edit/write 的结构化 diff；旧会话日志没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ToolDiff>,
    /// 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

/// 一条运行时提醒里的一条目。
///
/// 只记摘要不记正文：正文就是消息本身，摘要只用来判断「这个条目是否已经在历史里」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReminderItem {
    /// 稳定条目键，例如 `sandbox`、`mode`、`mcp-index`。
    pub key: String,
    /// 该条目正文的摘要；正文变了才重新注入。
    pub digest: String,
}

/// 挂在一条 `Custom` 消息上的提醒标记。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReminderStamp {
    /// 本条消息合并了哪些条目。
    pub items: Vec<ReminderItem>,
}

/// 一段 assistant 正文从首个到末个流式增量的墙钟时间窗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TextSpan {
    /// 首个增量到达的 UNIX 毫秒时间戳。
    pub start_ms: u64,
    /// 末个增量到达的 UNIX 毫秒时间戳。
    pub end_ms: u64,
}

/// 一次模型响应的展示元信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResponseMeta {
    /// 生成该响应的模型选择器（`provider/model[:level]`）。
    pub model: String,
    /// 与 message.content 对齐的稳定展示 ID，覆盖正文、思考和工具预览；其他部分为空，旧日志无此字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_ids: Vec<Option<String>>,
    /// 各正文段的流式时间窗，与 `message` 中的 Text 部分按序一一对应。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_spans: Vec<TextSpan>,
    /// 本次响应思考阶段总耗时（毫秒）；无思考内容或旧会话日志为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_duration_ms: Option<u64>,
    /// 本次响应上游报告的思考 token 数（存在思考内容且非零时记录）；无思考或旧会话日志为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}

/// 一次压缩尝试里的一个阶段：本地裁剪或模型摘要。
///
/// 阶段按执行顺序首尾相接：首段 `tokens_before` 等于整次压缩的起点，末段 `tokens_after`
/// 等于整次压缩的终点。旧日志没有阶段链。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CompactStage {
    /// 本阶段实际执行的方法：`shake` / `soft` / `grok_build` / `eocc`。
    pub method: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

impl CompactStage {
    /// 整次压缩的 token 轨迹：起点、逐阶段终点；阶段链为空时只有起点和终点。
    ///
    /// 各段首尾相接，所以单阶段压缩的轨迹就是 `[tokens_before, tokens_after]`。
    pub fn trail(tokens_before: u64, tokens_after: u64, stages: &[CompactStage]) -> Vec<u64> {
        debug_assert!(
            stages
                .last()
                .is_none_or(|stage| stage.tokens_after == tokens_after)
        );
        let mut trail = Vec::with_capacity(stages.len() + 2);
        trail.push(tokens_before);
        trail.extend(stages.iter().map(|stage| stage.tokens_after));
        if stages.is_empty() {
            trail.push(tokens_after);
        }
        trail
    }
}

/// 上下文压缩的展示信息；不包含摘要正文，也不进入模型上下文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CompactionInfo {
    pub method: String,
    /// 本次摘要使用的模型选择器；旧日志或纯本地裁剪未记录时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// 压缩开始至 checkpoint 提交前的耗时；旧日志没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史。旧日志没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<bool>,
    /// 逐阶段 token 变化；旧日志没有此字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<CompactStage>,
}

/// 提示终态的脱敏诊断字段；只接受有限枚举与数值，不接受异常原文或请求内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PromptFailure {
    pub category: FailureCategory,
    pub phase: FailurePhase,
    /// 表示根因是否允许重新尝试，不代表本轮还剩自动重试预算。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// 含首次请求；未进入请求阶段时不填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

/// 提示失败的根因类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    Transport,
    Api,
    Stream,
    Decode,
    Encode,
    Capacity,
    Persistent,
    Guard,
    Validation,
    Session,
    Io,
    Protocol,
    Tool,
    Unknown,
}

/// 提示失败所处的执行阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FailurePhase {
    Preparation,
    Request,
    Stream,
    Compaction,
    ToolDispatch,
    Local,
    Unknown,
}

/// 疑似上游路由异常或模型降智的实验性检测提醒（仅供前端展示与静音，不进入模型上下文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DegradationNoticeInfo {
    /// 同一波异常的稳定标识；后续升级证据与点击 Dismiss 均按此 ID 原地关联。
    pub wave_id: String,
    /// 触发该提醒时的模型选择器。
    pub model: String,
    /// 命中的检测通道（如 `"upstream_tokens"`、`"behavior_loop"`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<String>,
    /// 折叠态单行展示的核心指标简写。
    pub summary: String,
    /// 展开 `Details` 展示的详细数值证据。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// 用户是否已手动忽略当前这一波提醒。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
}

/// 一条 transcript 条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TranscriptEntry {
    /// 条目 ID，由 core 生成。
    pub id: String,
    /// 记录时间的 UNIX 毫秒时间戳。
    pub at_ms: u64,
    /// 内容；复用 `moc-llm` 的消息类型。
    pub message: crate::Message,
    /// 该消息对应的工具执行状态；`None` 表示与工具无关。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolExecution>,
    /// 用户手动执行的命令；与 agent 工具调用区分，并控制模型可见性。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bash: Option<super::super::bash::BashCommand>,
    /// 代理间消息的来源元信息；`None` 表示本地输入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<super::super::agent::AgentMessageMeta>,
    /// 子代理交付的完整结果；仅供展示，不重复进入模型上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_result: Option<super::super::agent::AgentResultMeta>,
    /// goal 续跑轮的来源元信息；`None` 表示非续跑消息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_round: Option<GoalRoundMeta>,
    /// 运行时提醒的来源标记；`None` 表示普通对话消息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<ReminderStamp>,
    /// 批准计划时注入的正文或执行指令，不属于手动输入。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan_execution: bool,
    /// 新会话以已批准计划开场时，执行指令显示为只读气泡；原地执行仍沿用计划卡。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan_execution_start: bool,
    /// 已送达模型的任务通知的任务快照；`None` 表示非任务通知消息。
    ///
    /// 消息本身是 `Role::Custom` 的送达原文，参与模型上下文；这个字段只给
    /// 前端把投递渲染成卡片用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_notice: Option<JobInfo>,
    /// 蜂群调度器的系统唤醒元信息；`None` 表示非蜂群唤醒消息。
    ///
    /// 消息本身以 `Role::Custom` 落库并参与模型上下文，前端据此渲染为紧凑活动行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_wake: Option<super::super::swarm::SwarmWakeMeta>,
    /// 模型响应的展示元信息；其它消息与旧会话日志没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ResponseMeta>,
    /// 压缩 checkpoint 的展示投影，message 为空 Custom 消息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionInfo>,
    /// 疑似降智/上游路由异常提醒的展示投影，message 为空 Custom 消息，不进入模型上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degradation: Option<DegradationNoticeInfo>,
    /// 该消息对应的结束原因；用于回放时区分正常收尾（含 `EndTurn` 工具）与异常中断。
    /// 空 `Custom` 消息携带此字段时是提示级终态记录，只供展示，不进入模型上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<crate::FinishReason>,
    /// 提示失败终态的脱敏诊断元数据；随 JSONL 持久化，仅供展示与排查，不进入模型上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<PromptFailure>,
    /// 进程内保留的提示失败报错正文；不写入 JSONL 日志，也不进入模型上下文，供同进程回放与切换会话展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TranscriptEntry {
    /// 用户气泡、实时输入通知和历史轮次共用的判定。
    pub fn is_user_bubble(&self) -> bool {
        self.is_plain_user() || self.plan_execution_start
    }

    /// 普通用户输入，排除计划执行指令等运行时消息。
    pub fn is_plain_user(&self) -> bool {
        self.message.role == crate::Role::User
            && self.bash.is_none()
            && self.agent.is_none()
            && self.agent_result.is_none()
            && self.compaction.is_none()
            && self.degradation.is_none()
            && self.goal_round.is_none()
            && self.job_notice.is_none()
            && self.swarm_wake.is_none()
            && self.reminder.is_none()
            && !self.plan_execution
    }

    pub fn in_context(&self) -> bool {
        self.compaction.is_none()
            && self.degradation.is_none()
            && self.agent_result.is_none()
            && !(self.message.role == crate::Role::Custom && self.finish_reason.is_some())
            && !self
                .bash
                .as_ref()
                .is_some_and(|bash| bash.exclude_from_context)
    }

    /// 模型视图：`!!` 不产生消息，`!` 带上命令来源，代理消息包上来源标签，
    /// 其余消息保持原样。
    pub fn context_message(&self) -> Option<crate::Message> {
        if !self.in_context() {
            return None;
        }
        if let Some(agent) = &self.agent {
            return Some(crate::Message::user_text(format!(
                "<agent-message from=\"{}\" id=\"{}\">\n{}\n</agent-message>",
                agent.from_title,
                agent.from_id,
                self.message.text()
            )));
        }
        if let Some(wake) = &self.swarm_wake {
            return Some(crate::Message::custom(
                wake.context_text(&self.message.text()),
            ));
        }
        Some(match &self.bash {
            Some(bash) => bash.context_message(&self.message),
            None => self.message.clone(),
        })
    }
}

/// 一次执行权限裁决的摘要，不含请求、证据及模型自由文本。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ApprovalSummary {
    pub model: String,
    pub verdict: String,
    pub fallback: Option<String>,
    pub source: String,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}
/// 一次工具执行的终态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolExecution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalSummary>,
    /// 对应的 [`crate::ToolCall::id`]。
    pub tool_call_id: String,
    /// 终态。
    pub status: ToolStatus,
    /// 执行耗时毫秒；`None` 表示不计时（拒绝、取消等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 工具产出的结构化 diff；随 transcript 持久化，历史回放据此显示改动。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ToolDiff>,
    /// 界面展示用的结果原文（保留终端着色等控制序列）；模型看到的是消息里清理后的结果。
    /// `None` 表示两者相同。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

/// 工具执行终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// 正常结束。
    Completed,
    /// 执行失败（工具报错、超时等）。
    Error,
    /// 未获授权。
    Denied,
    /// 提示被取消。
    Cancelled,
}
