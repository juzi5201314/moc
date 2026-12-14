//! 协议无关的请求 / 响应类型。
//!
//! `moc-core` 只与本模块的类型打交道；四种线上协议（OpenAI Chat Completions、
//! OpenAI Responses、Anthropic Messages、Gemini GenerateContent）的字段差异全部在
//! [`crate::codec`] 内消化。这里的类型设计保持协议中立，可在四协议下无损表达。

use std::collections::BTreeMap;

use moc_i18n::t;
use serde::{Deserialize, Serialize};

use crate::config::CacheConfig;
use crate::error::LlmError;

/// 消息角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Role {
    /// 系统提示。
    System,
    /// 开发者提示（Chat 的 `developer` 角色）。
    Developer,
    /// 用户输入。
    User,
    /// 模型输出。
    Assistant,
    /// 工具执行结果；一条消息恰好承载一个 [`ToolResult`]。
    Tool,
    /// 本地注入的运行时消息（提醒、中断通知），不作为用户输入展示。
    ///
    /// 各线上协议均无对应角色，编码时按协议映射：Chat 在支持时用 `developer`（否则 `user`），
    /// Anthropic 并入相邻 `user` 消息，Responses 用 `developer`，Gemini 映射为 `user`。
    /// 独立角色用于在压缩、回放与前端展示中区分运行时注入与真实用户输入。
    Custom,
}

impl Role {
    /// 线上角色字符串（Chat / Responses 使用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::Custom => "custom",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub use crate::content::MessageContent;

/// 按数组字面量构造共享消息内容；保持内容块顺序。
#[macro_export]
macro_rules! message_content {
    ($($tokens:tt)*) => {
        $crate::MessageContent::from(::std::vec![$($tokens)*])
    };
}

/// 一条对话消息。
///
/// 角色与内容块合法组合（编码器在历史完整性校验中强制执行）：
///
/// | 角色 | 允许的内容块 |
/// |---|---|
/// | `System` / `Developer` | `Text` |
/// | `User` | `Text`、`Image`、`Media` |
/// | `Assistant` | `Text`、`Reasoning`、`ToolCall` |
/// | `Tool` | 恰好一个 `ToolResult` |
/// | `Custom` | `Text` |
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Message {
    /// 消息角色。
    pub role: Role,
    /// 内容块，顺序即线上顺序（Anthropic 下与线上块顺序一致）。
    pub content: MessageContent,
}

impl Default for Message {
    /// 空 assistant 消息：角色为 [`Role::Assistant`]、内容为空，用作流式累加器
    /// 与 [`ChatResponse`] 的初始状态。未提供 `Role::default()`，避免角色本身出现
    /// 隐含默认值。
    fn default() -> Self {
        Self {
            role: Role::Assistant,
            content: MessageContent::default(),
        }
    }
}

impl Message {
    /// 系统提示。
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: vec![ContentPart::Text(text.into())].into(),
        }
    }

    /// 开发者提示。
    pub fn developer(text: impl Into<String>) -> Self {
        Self {
            role: Role::Developer,
            content: vec![ContentPart::Text(text.into())].into(),
        }
    }

    /// 用户纯文本消息。
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentPart::Text(text.into())].into(),
        }
    }

    /// 模型纯文本消息。
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: vec![ContentPart::Text(text.into())].into(),
        }
    }

    /// 本地注入的运行时纯文本消息。
    pub fn custom(text: impl Into<String>) -> Self {
        Self {
            role: Role::Custom,
            content: vec![ContentPart::Text(text.into())].into(),
        }
    }

    /// 一条工具结果消息。
    ///
    /// 每个工具调用各配一条消息，即使模型一次并行返回多个调用——合并成一条消息是
    /// Anthropic 编码器的职责，core 侧始终用同一种写法。
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::tool_result_with_images(tool_call_id, content, is_error, Vec::new())
    }

    /// 带图片的工具结果消息；图片随结果一起呈现给模型。
    pub fn tool_result_with_images(
        tool_call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
        images: Vec<ImageSource>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: vec![ContentPart::ToolResult(ToolResult {
                tool_call_id: tool_call_id.into(),
                content: content.into(),
                is_error,
                images,
            })]
            .into(),
        }
    }

    /// 按顺序遍历本消息中的工具调用。
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.content.iter().filter_map(|part| match part {
            ContentPart::ToolCall(call) => Some(call),
            _ => None,
        })
    }

    /// 按顺序遍历本消息中的工具结果。
    pub fn tool_results(&self) -> impl Iterator<Item = &ToolResult> {
        self.content.iter().filter_map(|part| match part {
            ContentPart::ToolResult(result) => Some(result),
            _ => None,
        })
    }

    /// 拼接全部文本块；思维链、图片与工具调用不参与。
    pub fn text(&self) -> String {
        self.content.with_parts(|parts| {
            let mut out = String::new();
            for part in parts {
                if let ContentPart::Text(text) = part {
                    out.push_str(text);
                }
            }
            out
        })
    }

    /// 系统/开发者指令的文本形态：内容块之间以空行分隔。
    ///
    /// [`Message::text`] 按原样拼接；系统提示的块边界本身携带分隔语义，多块提示
    /// 拍平成单串时必须补回空行，才能与单块形态逐字一致。
    pub fn instruction_text(&self) -> String {
        self.content.with_parts(|parts| {
            let mut out = String::new();
            let mut first = true;
            for part in parts {
                if let ContentPart::Text(text) = part {
                    if !first {
                        out.push_str("\n\n");
                    }
                    out.push_str(text);
                    first = false;
                }
            }
            out
        })
    }
}

/// 消息内容块。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ContentPart {
    /// 文本。
    Text(String),
    /// 紧随其后的 assistant 文本的 Responses phase；不属于可见正文。
    ResponsePhase(String),
    /// 图片；只允许出现在 user 消息中。
    Image {
        /// 图片来源。
        source: ImageSource,
        /// 精度提示，仅 Chat / Responses 支持。
        detail: Option<ImageDetail>,
    },
    /// 用户明确附加的本地音视频；请求准备时才读取，不持久化上游文件凭据。
    Media(Box<crate::media::Media>),
    /// 思维链块；只允许出现在 assistant 消息中。
    Reasoning(ReasoningBlock),
    /// 工具调用；只允许出现在 assistant 消息中，一条消息内可出现多个（并行调用）。
    ToolCall(ToolCall),
    /// 工具结果；只允许出现在 `Role::Tool` 消息中且每条消息恰好一个。
    ToolResult(ToolResult),
}

/// 图片来源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ImageSource {
    /// 远端 URL。
    Url(String),
    /// 内联 base64 数据。
    Base64 {
        /// MIME 类型，如 `image/png`。
        media_type: String,
        /// 不含 `data:` 前缀的 base64 载荷。
        data: String,
    },
}

/// 图片精度提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ImageDetail {
    /// 由上游自行决定。
    Auto,
    /// 低精度。
    Low,
    /// 高精度。
    High,
}

impl ImageDetail {
    /// 线上字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            ImageDetail::Auto => "auto",
            ImageDetail::Low => "low",
            ImageDetail::High => "high",
        }
    }
}

/// 一次工具调用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ToolCall {
    /// 调用 ID；工具结果靠它与调用配对。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 参数 JSON 字符串，原样保留线上字节（流式增量拼接、回传时逐字节一致）。
    pub arguments: String,
}

impl ToolCall {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    /// 把 `arguments` 解析为 JSON；参数不完整或非法时返回 [`LlmError::Encode`]。
    pub fn arguments_json(&self) -> Result<serde_json::Value, LlmError> {
        serde_json::from_str(&self.arguments).map_err(|err| {
            LlmError::Encode(
                t!(
                    "llm.err.tool_args_json",
                    name = self.name.as_str(),
                    err = err
                )
                .into_owned(),
            )
        })
    }
}

/// 一条工具执行结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ToolResult {
    /// 对应的 [`ToolCall::id`]。
    pub tool_call_id: String,
    /// 结果文本；多模态结果由 core 转成文本描述后传入。
    pub content: String,
    /// 是否为失败结果（Anthropic 有对应字段，其余协议由 core 拼进文本）。
    pub is_error: bool,
    /// 结果携带的图片。Anthropic 原生随 tool_result 传递；Chat / Responses 的
    /// tool 角色只收文本，编码器会把图片转成紧随其后的 user 消息。
    /// 仅允许 [`ImageSource::Base64`]：URL 来源对 tool 结果无意义。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageSource>,
}

/// 思维链块。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ReasoningBlock {
    /// Chat 的 `reasoning_content`；Anthropic 的 `thinking`（`signature` 原样回传）。
    Text {
        /// 思维链文本。
        text: String,
        /// Anthropic 的签名；其余协议为 `None`。
        signature: Option<String>,
    },
    /// Anthropic 的 `redacted_thinking`。
    Redacted {
        /// 上游返回的不透明数据。
        data: String,
    },
    /// Responses 的原样线上 item 与本地展示摘要；本地摘要不参与上游回传。
    Item(Box<ReasoningItem>),
    /// Gemini 的 part 级思维签名（`thoughtSignature`），紧随宿主内容块（`Text` / `ToolCall`）之后保存。
    ThoughtSignature {
        /// 上游返回的不透明签名。
        signature: String,
    },
}

/// Responses reasoning 的持久化表示。flatten 保持既有会话的 Item JSON 可读，
/// 本地字段独立于 raw，编码请求时只发送 raw，绝不改写 summary 或加密数据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReasoningItem {
    /// 原始线上对象（包括未来增加的字段）。
    #[serde(flatten)]
    pub raw: serde_json::Value,
    /// 仅用于展示的流式文本，终态缺摘要时保留已收到的内容。
    #[serde(
        default,
        rename = "_moc_display_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_text: Option<String>,
}

impl From<serde_json::Value> for ReasoningItem {
    fn from(raw: serde_json::Value) -> Self {
        Self {
            raw,
            display_text: None,
        }
    }
}

impl ReasoningItem {
    /// 仅认可协议返回的绝对截止时间，不能用请求回显或普通报时推断启用成功。
    pub fn deadline(raw: &serde_json::Value) -> Option<&str> {
        if raw.get("type")?.as_str()? != "reasoning_deadline" {
            return None;
        }
        let deadline = raw.get("deadline")?.as_str()?;
        chrono::DateTime::parse_from_rfc3339(deadline).ok()?;
        Some(deadline)
    }
    /// 摘要优先；reasoning_text 是另一种文档定义的可见内容，不能和摘要重复显示。
    pub fn visible_text(raw: &serde_json::Value) -> String {
        let texts = |key| {
            raw.get(key)
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
        };
        let summary: String = texts("summary").collect::<Vec<_>>().join("\n\n");
        if summary.is_empty() {
            texts("content").collect::<Vec<_>>().join("\n\n")
        } else {
            summary
        }
    }
}

impl ReasoningBlock {
    /// 构造纯文本思维链块（`signature` 为空）。
    pub fn text(text: impl Into<String>) -> Self {
        ReasoningBlock::Text {
            text: text.into(),
            signature: None,
        }
    }

    /// 供 UI 展示的思维链文本；`Item` 取 `summary[].text` 拼接，无摘要时返回 `None`。
    pub fn display_text(&self) -> Option<String> {
        match self {
            ReasoningBlock::Text { text, .. } => Some(text.clone()),
            ReasoningBlock::Redacted { .. } | ReasoningBlock::ThoughtSignature { .. } => None,
            ReasoningBlock::Item(item) => {
                let text = item
                    .display_text
                    .clone()
                    .unwrap_or_else(|| ReasoningItem::visible_text(&item.raw));
                (!text.is_empty()).then_some(text)
            }
        }
    }
}

/// 工具定义。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ToolDef {
    /// 工具名。
    pub name: String,
    /// 工具用途描述。
    pub description: Option<String>,
    /// 参数的 JSON Schema 对象。
    pub parameters: serde_json::Value,
    /// 是否启用工具 schema 严格模式（OpenAI Chat / Responses 与 Anthropic 支持；未指定时不强制开启）。
    pub strict: Option<bool>,
}

impl ToolDef {
    /// 只带名字与参数 Schema 的工具定义。
    pub fn new(name: impl Into<String>, parameters: serde_json::Value) -> Self {
        Self {
            name: name.into(),
            description: None,
            parameters,
            strict: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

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

/// 结束原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FinishReason {
    /// 自然结束。
    Stop,
    /// 命中停止序列。
    StopSequence,
    /// 达到输出长度上限。
    Length,
    /// 模型请求调用工具。
    ToolCalls,
    /// 内容被安全策略拦截。
    ContentFilter,
    /// 模型拒绝回答。
    Refusal,
    /// Anthropic 暂停回合，需要原样重发请求续跑。
    PauseTurn,
    /// 上游取消。
    Cancelled,
    /// 仅由 [`crate::ChatStream::interrupt`] 产生，永不来自线上字段。
    Interrupted,
    /// 本地检测到模型循环，当前提示不可自动继续。
    LoopDetected,
    /// 达到单次提示的轮数上限（`session/prompt` 的 `max_turns`），停止继续请求。
    MaxTurns,
    /// 其余线上取值，原样保留。
    Other(String),
}

impl FinishReason {
    /// 是否以工具调用结束。
    pub fn is_tool_calls(&self) -> bool {
        matches!(self, FinishReason::ToolCalls)
    }

    /// 本地保护已结束提示，不允许自动续写或重试。
    pub fn is_guard_stop(&self) -> bool {
        matches!(self, Self::LoopDetected | Self::MaxTurns)
    }
}

impl std::fmt::Display for FinishReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            FinishReason::Stop => "stop",
            FinishReason::StopSequence => "stop_sequence",
            FinishReason::Length => "length",
            FinishReason::ToolCalls => "tool_calls",
            FinishReason::ContentFilter => "content_filter",
            FinishReason::Refusal => "refusal",
            FinishReason::PauseTurn => "pause_turn",
            FinishReason::Cancelled => "cancelled",
            FinishReason::Interrupted => "interrupted",
            FinishReason::LoopDetected => "loop_detected",
            FinishReason::MaxTurns => "max_turns",
            FinishReason::Other(other) => other.as_str(),
        };
        f.write_str(name)
    }
}

/// token 用量。
///
/// `input_tokens` 已做跨协议归一化，恒为完整输入量（含缓存命中与缓存写入部分）；
/// 其余字段保持上游原始语义：
///
/// | 字段 | Chat 来源 | Anthropic 来源 | Responses 来源 | Gemini 来源 |
/// |---|---|---|---|---|
/// | `input_tokens` | `prompt_tokens` | `input_tokens` + 缓存字段折入 | `input_tokens` | `promptTokenCount` + `toolUsePromptTokenCount` |
/// | `output_tokens` | `completion_tokens` | `output_tokens` | `output_tokens` | `candidatesTokenCount` + `thoughtsTokenCount` |
/// | `total_tokens` | `total_tokens` | 无对应字段 | `total_tokens` | `totalTokenCount` |
/// | `cached_input_tokens` | `prompt_tokens_details.cached_tokens` | `cache_read_input_tokens` | `input_tokens_details.cached_tokens` | `cachedContentTokenCount` |
/// | `cache_creation_input_tokens` | 无 | `cache_creation_input_tokens` | 无 | 无 |
/// | `reasoning_tokens` | `completion_tokens_details.reasoning_tokens` | `output_tokens_details.thinking_tokens` | `output_tokens_details.reasoning_tokens` | `thoughtsTokenCount` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Usage {
    /// 完整输入 token 数，含缓存命中与缓存写入部分。
    pub input_tokens: u64,
    /// 输出 token 数。
    pub output_tokens: u64,
    /// 上游给出的总量；缺失时为 `None`。
    pub total_tokens: Option<u64>,
    /// 命中提示缓存的输入 token 数。
    pub cached_input_tokens: Option<u64>,
    /// 写入提示缓存的输入 token 数（Anthropic 专有）。
    pub cache_creation_input_tokens: Option<u64>,
    /// 思维链 token 数。
    pub reasoning_tokens: Option<u64>,
}

impl Usage {
    /// 总量；上游未给出时回退为 `input_tokens + output_tokens`。
    pub fn total_tokens(&self) -> u64 {
        self.total_tokens
            .unwrap_or(self.input_tokens + self.output_tokens)
    }

    /// 合并两个用量快照：后到的非零字段覆盖先到的。
    ///
    /// 流式响应里用量可能分多次给出——Anthropic 的 `message_start` 只带输入用量、
    /// `message_delta` 只带输出用量——因此累加器按字段合并，而不是整体替换。
    pub fn merge(&mut self, other: Usage) {
        if other.input_tokens > 0 {
            self.input_tokens = other.input_tokens;
        }
        if other.output_tokens > 0 {
            self.output_tokens = other.output_tokens;
        }
        if other.total_tokens.is_some() {
            self.total_tokens = other.total_tokens;
        }
        if other.cached_input_tokens.is_some() {
            self.cached_input_tokens = other.cached_input_tokens;
        }
        if other.cache_creation_input_tokens.is_some() {
            self.cache_creation_input_tokens = other.cache_creation_input_tokens;
        }
        if other.reasoning_tokens.is_some() {
            self.reasoning_tokens = other.reasoning_tokens;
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

impl Default for FinishReason {
    /// 派生不可用（带载荷的变体无法标注 `#[default]`）。取值与协议解码器在
    /// 缺失结束原因时的默认值一致：`Other("unknown")`。
    fn default() -> Self {
        FinishReason::Other("unknown".into())
    }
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

#[cfg(test)]
mod tests;
