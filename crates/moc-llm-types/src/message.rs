use moc_i18n::t;
use serde::{Deserialize, Serialize};

use crate::{Media, MessageContent};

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
    /// 与 `ChatResponse` 的初始状态。未提供 `Role::default()`，避免角色本身出现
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
    Media(Box<Media>),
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

    /// 解析工具参数，错误保留工具名与 JSON 出错位置。
    pub fn arguments_json(&self) -> Result<serde_json::Value, ToolArgumentsError> {
        serde_json::from_str(&self.arguments).map_err(|source| ToolArgumentsError {
            name: self.name.clone(),
            source,
        })
    }
}

#[derive(Debug)]
pub struct ToolArgumentsError {
    pub name: String,
    pub source: serde_json::Error,
}

impl std::fmt::Display for ToolArgumentsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t!(
            "llm.err.tool_args_json",
            name = self.name.as_str(),
            err = self.source
        ))
    }
}

impl std::error::Error for ToolArgumentsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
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
