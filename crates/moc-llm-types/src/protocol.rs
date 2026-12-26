//! 协议标识、思考强度与线格式配置等纯数据结构。
//!
//! 这些类型仅依赖标准库与 `serde` / `serde_json`，不含任何 HTTP 客户端或运行时依赖，
//! 供 `moc-shared` 与 `moc-llm` 共用。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 线上协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Protocol {
    /// OpenAI Chat Completions（`/chat/completions`）。
    #[default]
    #[serde(rename = "openai_chat")]
    OpenAiChat,
    /// OpenAI Responses（`/responses`）。
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    /// Anthropic Messages（`/messages`）。
    #[serde(rename = "anthropic_messages")]
    AnthropicMessages,
    /// Google Gemini GenerateContent（`/models/{model}:generateContent` / `:streamGenerateContent`）。
    #[serde(rename = "gemini_generate_content")]
    GeminiGenerateContent,
}

impl Protocol {
    /// 版本前缀之后的路径片段（Gemini 路径包含模型名与动作，由 `LlmConfig::endpoint_url_for` 构造）。
    pub fn path(self) -> &'static str {
        match self {
            Protocol::OpenAiChat => "chat/completions",
            Protocol::OpenAiResponses => "responses",
            Protocol::AnthropicMessages => "messages",
            Protocol::GeminiGenerateContent => "models",
        }
    }
}

/// 推理强度。
///
/// 内置强度在线上默认取小写名（`xhigh` / `max`），厂商差异由
/// [`ThinkingWire::effort_map`] 改写；`Custom` 承载配置里的自定义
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

/// 思维链回传策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEcho {
    /// 按协议默认规则回传：Chat 仅在携带工具时回传，
    /// Anthropic、Responses 与 Gemini 总是回传。
    #[default]
    Protocol,
    /// 无论协议规则如何都回传。
    Always,
    /// 一律不回传。
    Never,
}

/// Chat 协议下思考字段的线上形状。
///
/// `thinking` 对象与 `reasoning_effort` 顶层字段可以单独开关：部分厂商只认后者
/// （Qwen），部分厂商在对象里附带自己的扩展键（Kimi 的 `keep`、GLM 的
/// `clear_thinking`），都通过本结构表达。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThinkingWire {
    /// `thinking` 对象的开关字段名；`None` 表示不发送该对象。
    pub toggle_field: Option<String>,
    /// 开启时的类型值。
    pub enabled_value: String,
    /// 关闭时的类型值。
    pub disabled_value: String,
    /// 推理强度字段名；`None` 表示不发送。
    pub effort_field: Option<String>,
    /// 强度值改写表；为空时取 [`Effort`] 的小写原名。
    pub effort_map: BTreeMap<Effort, String>,
    /// 追加进 `thinking` 对象的厂商扩展键。
    pub toggle_extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for ThinkingWire {
    fn default() -> Self {
        Self {
            toggle_field: None,
            enabled_value: "enabled".into(),
            disabled_value: "disabled".into(),
            effort_field: Some("reasoning_effort".into()),
            effort_map: BTreeMap::new(),
            toggle_extra: serde_json::Map::new(),
        }
    }
}

impl ThinkingWire {
    /// 按 [`Effort`] 取值，未配置改写时用强度原名。
    pub fn effort_value(&self, effort: &Effort) -> String {
        self.effort_map
            .get(effort)
            .cloned()
            .unwrap_or_else(|| effort.as_str().to_owned())
    }
}
