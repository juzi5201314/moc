//! 协议无关的请求 / 响应类型。
//!
//! `moc-core` 只与本模块的类型打交道；四种线上协议（OpenAI Chat Completions、
//! OpenAI Responses、Anthropic Messages、Gemini GenerateContent）的字段差异全部在
//! [`crate::codec`] 内消化。这里的类型设计保持协议中立，可在四协议下无损表达。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::CacheConfig;
pub use moc_llm_types::{
    ContentPart, FinishReason, ImageDetail, ImageSource, Message, MessageContent, ReasoningBlock,
    ReasoningItem, Role, ToolArgumentsError, ToolCall, ToolDef, ToolResult, Usage,
};

/// 工具选择策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolChoice {
    /// 由模型决定。
    Auto,
    /// 不调用工具。
    None,
    /// 至少调用一个工具。
    Required,
    /// 必须调用指定工具。
    Tool(String),
}

/// 响应格式约束。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ResponseFormat {
    /// 自由文本。
    Text,
    /// 合法 JSON 对象，
    JsonObject,
    /// 按 JSON Schema 约束输出；Anthropic 只支持 `schema`，
    /// `name` / `description` / `strict` 会被丢弃。
    JsonSchema {
        /// Schema 名称。
        name: String,
        /// Schema 描述。
        description: Option<String>,
        /// Schema 本体。
        schema: serde_json::Value,
        /// 是否启用严格模式。
        strict: Option<bool>,
    },
}

/// 推理强度。
///
/// 内置强度在线上默认取小写名（`xhigh` / `max`），厂商差异由
/// [`crate::config::ThinkingWire::effort_map`] 改写；`Custom` 承载配置里的自定义
/// 等级名并原样发送。序列化形式统一是字符串。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Effort {
    /// 关闭推理。
    None,
    /// 最低强度。
    Minimal,
    /// 低强度。
    Low,
    /// 中强度。
    Medium,
    /// 高强度。
    High,
    /// 极高强度。
    XHigh,
    /// 最高强度。
    Max,
    /// 按截止时间持续推理，仅用于 Responses，不作为固定强度发送。
    Persistent,
    /// 自定义强度名；经 [`Effort::from`] 构造时不会与内置名重复。
    Custom(String),
}

impl Effort {
    /// 线上默认字符串。
    pub fn as_str(&self) -> &str {
        match self {
            Effort::None => "none",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
            Effort::Persistent => "persistent",
            Effort::Custom(name) => name,
        }
    }
}

impl From<String> for Effort {
    /// 内置名归一到对应变体，其余名字作为自定义强度。
    fn from(name: String) -> Self {
        match name.as_str() {
            "none" => Effort::None,
            "minimal" => Effort::Minimal,
            "low" => Effort::Low,
            "medium" => Effort::Medium,
            "high" => Effort::High,
            "xhigh" => Effort::XHigh,
            "max" => Effort::Max,
            "persistent" => Effort::Persistent,
            _ => Effort::Custom(name),
        }
    }
}

impl From<Effort> for String {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Custom(name) => name,
            builtin => builtin.as_str().to_owned(),
        }
    }
}

impl std::fmt::Display for Effort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 思维链摘要粒度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningSummary {
    /// 由模型决定。
    Auto,
    /// 简洁。
    Concise,
    /// 详细。
    Detailed,
    /// 已摘要。
    Summarized,
    /// 不返回摘要。
    Omitted,
}

/// 思维链请求配置。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ReasoningConfig {
    /// 是否开启思维链；`false` 时按协议发送 `disabled` 或不发送相关字段。
    pub enabled: bool,
    /// 推理强度。
    pub effort: Option<Effort>,
    /// 摘要粒度（Anthropic 的 `display` / Responses 的 `reasoning.summary`）。
    pub summary: Option<ReasoningSummary>,
}

impl ReasoningConfig {
    pub(crate) fn persistent(&self) -> bool {
        self.enabled && self.effort == Some(Effort::Persistent)
    }
    /// 开启思维链、其余字段留空的配置。
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Default::default()
        }
    }
}

/// 思维链回传策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEcho {
    /// 按协议默认规则回传（见 [`crate::codec::echo`]）：Chat 仅在携带工具时回传，
    /// Anthropic、Responses 与 Gemini 总是回传。
    #[default]
    Protocol,
    /// 无论协议规则如何都回传。
    Always,
    /// 一律不回传。
    Never,
}

/// 单次请求的可选行为。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestOptions {
    /// 思维链回传策略。
    pub echo_reasoning: ReasoningEcho,
    /// 是否让上游保存本次会话（Chat / Responses 的 `store`）；`None` 表示不发送。
    pub store: Option<bool>,
    /// 提示缓存配置。
    pub cache: Option<CacheConfig>,
    /// 终端用户标识（Anthropic 的 `metadata.user_id`）。
    pub user_id: Option<String>,
    /// 是否把原始响应体存入 [`ChatResponse::raw`]。
    pub capture_raw: bool,
    /// 本地流式循环检测，不改变线上请求字段。
    #[serde(default)]
    pub stream_guard: crate::StreamGuardConfig,
    /// 连接与重试时限（秒）：流式请求约束到响应头到达为止，非流式请求约束整个
    /// 请求；模型生成阶段不受此限制，只由调用方按需发耗时警告。
    pub connect_deadline_secs: u64,
    /// 最终 HTTP 请求体字节上限；留空使用 50 MiB，图片另有累计预算。
    #[serde(default)]
    pub max_request_bytes: Option<u64>,
    /// 覆盖 [`crate::LlmConfig::headers`] 中的同名请求头。
    pub headers: BTreeMap<String, String>,
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            echo_reasoning: ReasoningEcho::default(),
            store: None,
            cache: None,
            user_id: None,
            capture_raw: false,
            stream_guard: crate::StreamGuardConfig::default(),
            connect_deadline_secs: 900,
            max_request_bytes: None,
            headers: BTreeMap::new(),
        }
    }
}

/// 一次对话请求。
///
/// 没有 `stream` 字段：是否流式由 [`crate::Client::stream`] 与
/// [`crate::Client::complete`] 决定。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ChatRequest {
    /// 对话历史，按时间顺序。
    pub messages: Vec<Message>,
    /// 可用工具；为空表示不启用工具调用。
    pub tools: Vec<ToolDef>,
    /// 工具选择策略。
    pub tool_choice: Option<ToolChoice>,
    /// 输出长度上限。
    pub max_output_tokens: Option<u32>,
    /// 采样温度。
    ///
    /// 用 `f64` 而不是 `f32`：JSON 数字经 `f32` 中转会展开成
    /// `0.20000000298023224` 这类长尾形态，`f64` 才能得到 `0.2` 这样的线上原文。
    pub temperature: Option<f64>,
    /// 核采样。
    pub top_p: Option<f64>,
    /// top-k 采样。
    pub top_k: Option<u32>,
    /// 停止序列。
    pub stop: Vec<String>,
    /// 思维链配置。
    pub reasoning: Option<ReasoningConfig>,
    /// 响应格式约束。
    pub response_format: Option<ResponseFormat>,
    /// 是否允许并行工具调用。
    pub parallel_tool_calls: Option<bool>,
    /// 其余请求选项。
    pub options: RequestOptions,
}

/// 一次对话响应。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ChatResponse {
    /// 上游响应 ID。
    pub id: Option<String>,
    /// 实际使用的模型名。
    pub model: Option<String>,
    /// 上游回显的推理强度原文；`None` 表示上游没有回显（与「回显为空」不区分）。
    ///
    /// 各网关位置不一（OpenAI 新版 `reasoning.effort`、旧版顶层
    /// `reasoning_effort`、Anthropic 风格 `output_config.effort`），解码器统一
    /// 归一化到这里，供 core 与本地请求值比对。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// assistant 消息，可直接 push 进下一轮请求的 [`ChatRequest::messages`]。
    pub message: Message,
    /// 流式内容各部分的原始块序号，与 message.content 一一对应；非流式响应为空。
    /// 仅供 core 将流式展示身份绑定到最终内容，不发送给模型或外部 API。
    #[serde(skip)]
    pub content_indices: Vec<usize>,
    /// 结束原因。
    pub finish_reason: FinishReason,
    /// 上游提供的终态补充说明（如 Gemini 的 `promptFeedback.blockReason` / `finishMessage`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_detail: Option<String>,
    /// token 用量。
    pub usage: Usage,
    /// 原始响应体，仅在 [`RequestOptions::capture_raw`] 为真时填充。
    pub raw: Option<Box<serde_json::Value>>,
}

/// 流式增量事件。
///
/// 增量事件中的 `index` 表示同一响应内该内容块的位置，取值由各协议
/// 自己的块序号给出（Chat 文本恒为 0、工具调用用 `tool_calls[].index`；
/// Anthropic 用 `content_block` 的 `index`；Responses 用 `output_index`；
/// Gemini 按响应块顺序编号）。
/// 消费方按 `(块种类, index)` 归组，因此取值差异不影响正确性。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StreamEvent {
    /// 流开始。
    ///
    /// 上游通常把「实际使用的模型」与「实际生效的推理强度」放在首个载荷里；
    /// 两者都可能缺失，也可能被上游原样回显。累加器只在字段尚未见过时写入，
    /// 因此同一字段的后续取值不会覆盖首次取值。
    Start {
        /// 上游响应 ID。
        id: Option<String>,
        /// 实际上使用的模型名。
        model: Option<String>,
        /// 上游回显的推理强度原文；`None` 表示上游没有回显。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// 文本增量。
    TextDelta {
        /// 内容块序号。
        index: usize,
        /// 增量文本。
        text: String,
    },
    /// 完整正文快照；ChatStream 对照已收正文，只向调用方交付缺失的后缀增量。
    TextSnapshot {
        /// 内容块序号。
        index: usize,
        /// 该块的完整正文（含拒绝文本）。
        text: String,
    },
    /// Responses assistant 消息的阶段；按 output_index 绑定到正文块。
    ResponsePhase {
        /// 输出消息序号。
        index: usize,
        /// commentary 或 final_answer；未知值原样保留。
        phase: String,
    },
    /// 思维链文本增量。
    ReasoningDelta {
        /// 内容块序号。
        index: usize,
        /// 增量文本。
        text: String,
    },
    /// 思维链签名增量（Anthropic / Gemini 思考块）。
    ReasoningSignature {
        /// 内容块序号。
        index: usize,
        /// 签名分片；需要按序拼接。
        signature: String,
    },
    /// Gemini 的 part 级思维签名（附着在紧邻前一个正文或工具调用块上）。
    ThoughtSignature {
        /// 内容块序号。
        index: usize,
        /// 不透明签名原文。
        signature: String,
    },
    /// 完整思维链条目（Anthropic 的 `redacted_thinking`、Responses 的 reasoning item）。
    ///
    /// [`crate::ChatStream`] 的累加器把 Anthropic 的 `redacted_thinking` 折成
    /// [`ReasoningBlock::Redacted`]（编码器只接受该形态），Responses 的 reasoning
    /// item 原样保留为 [`ReasoningBlock::Item`]。
    ReasoningItem {
        /// 内容块序号。
        index: usize,
        /// 条目原文。
        item: Box<serde_json::Value>,
    },
    /// 工具调用开始。
    ///
    /// 每个 `index` 恰好发出一次，且发出时 `id` 与 `name` 都已齐备：少数兼容网关
    /// 会把名字或 ID 拆到后续 chunk，解码器累积到两者齐备再发，避免消费方拿空 ID
    /// 给同一个调用建两次块。消费方是累加器（回灌历史）与流守卫（重复调用检测）；
    /// 前端看到的工具名字与参数由执行阶段的 `tool_started` / `tool_finished` 给出。
    ToolCallStart {
        /// 内容块序号。
        index: usize,
        /// 调用 ID。
        id: String,
        /// 当前已收到的工具名；后续变化由 ToolCallSnapshot 覆盖。
        name: String,
    },
    /// 工具调用参数增量（JSON 片段）。
    ToolCallArgumentsDelta {
        /// 内容块序号。
        index: usize,
        /// JSON 片段。
        json: String,
    },
    /// 工具调用的权威字段快照；已有字段覆盖而非拼接，缺失字段保持不变。
    ///
    /// Responses 的参数终态只有 arguments，完整 item 还会携带 id/name；
    /// Chat 名称分片的后续修正与 Anthropic 无增量 input 共用此语义。
    ToolCallSnapshot {
        /// 内容块序号。
        index: usize,
        /// 工具调用 ID，不是 Responses 的输出 item ID。
        id: Option<String>,
        /// 完整工具名。
        name: Option<String>,
        /// 完整参数 JSON。
        arguments: Option<String>,
    },
    /// token 用量。
    Usage(Usage),
    /// 流结束。
    Done {
        /// 结束原因。
        finish_reason: FinishReason,
    },
}

impl StreamEvent {
    /// 这个事件是否意味着模型已经产出第一段内容；用于统计首 token 等待（TTFT）。
    ///
    /// `Start` 只是 HTTP 流建立，`Usage` 可能早于正文到达；参数增量不单独计作首 token。
    /// 完整工具快照可能是该调用的首个事件；正文快照由 ChatStream 转为普通增量。
    pub fn starts_output(&self) -> bool {
        matches!(
            self,
            Self::TextDelta { .. }
                | Self::ReasoningDelta { .. }
                | Self::ReasoningItem { .. }
                | Self::ToolCallStart { .. }
                | Self::ToolCallSnapshot { .. }
        )
    }
}
