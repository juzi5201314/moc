//! 供应商配置体。
//!
//! [`LlmConfig`] 是 core 与本 crate 的唯一契约面：core 决定协议、地址、模型名、
//! 鉴权与线格式开关，本 crate 只负责按配置体把请求类型翻译成线上格式。本 crate 不含
//! 任何以厂商/模型身份为键的内置知识。

use std::collections::BTreeMap;
use std::fmt;

use anyhow::Context;
use moc_i18n::t;
use serde::{Deserialize, Serialize};

use crate::retry::RetryPolicy;
use crate::types::{Effort, ReasoningConfig};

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
    /// 版本前缀之后的路径片段（Gemini 路径包含模型名与动作，由 [`LlmConfig::endpoint_url_for`] 构造）。
    pub fn path(self) -> &'static str {
        match self {
            Protocol::OpenAiChat => "chat/completions",
            Protocol::OpenAiResponses => "responses",
            Protocol::AnthropicMessages => "messages",
            Protocol::GeminiGenerateContent => "models",
        }
    }
}

/// 端点风格。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EndpointStyle {
    /// `{base_url}/{path}`，`path` 由协议决定。
    #[default]
    Default,
    /// Azure OpenAI：`{base_url}/openai/deployments/{model}/{path}?api-version={api_version}`。
    Azure {
        /// Azure 要求的 `api-version` 查询参数。
        api_version: String,
    },
    /// Google Cloud Vertex AI：
    /// `{base_url}/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:{action}`。
    VertexAi {
        /// GCP 项目 ID。
        project: String,
        /// 区域（如 `global`、`us-central1`）。
        location: String,
    },
}

/// 鉴权方式。
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Auth {
    /// 不发送鉴权头。
    #[default]
    None,
    /// `Authorization: Bearer <token>`。
    Bearer(String),
    /// 自定义请求头（Azure 的 `api-key` 等）。
    Header {
        /// 请求头名。
        name: String,
        /// 请求头值。
        value: String,
    },
}

impl Auth {
    /// 从环境变量读取密钥，构造 [`Auth::Bearer`]。
    ///
    /// # Errors
    ///
    /// 环境变量缺失或为空白时返回带上下文的错误。
    pub fn from_env(var: &str) -> anyhow::Result<Auth> {
        let value =
            std::env::var(var).with_context(|| t!("llm.err.env_read", var = var).into_owned())?;
        if value.trim().is_empty() {
            anyhow::bail!("{}", t!("llm.err.env_empty", var = var));
        }
        Ok(Auth::Bearer(value))
    }
}

impl fmt::Debug for Auth {
    /// 手写实现：密钥值一律输出 `***`，避免凭据进入日志。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::None => f.write_str("None"),
            Auth::Bearer(_) => f.write_str("Bearer(\"***\")"),
            Auth::Header { name, .. } => f
                .debug_struct("Header")
                .field("name", name)
                .field("value", &"***")
                .finish(),
        }
    }
}

/// 输出长度上限的线上字段名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensField {
    /// `max_tokens`。
    #[default]
    MaxTokens,
    /// `max_completion_tokens`。
    MaxCompletionTokens,
}

/// 工具选择方言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoiceDialect {
    /// `auto` / `none` / `required` / 具名工具。
    #[default]
    Standard,
    /// 把 `required` 写成 `any`（部分兼容网关）。
    AnyForRequired,
    /// 不发送 `tool_choice`。
    Unsupported,
}

/// 响应格式方言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormatDialect {
    /// 原样发送 `response_format`。
    #[default]
    Standard,
    /// 不发送 `response_format`。
    Unsupported,
}

/// 工具参数 JSON Schema 的线格式方言。
///
/// 主流原生端点支持 JSON Schema 组合子，但部分 OpenAI→Gemini 代理网关、
/// 旧版 OpenAPI 3.0 适配层或开源推理框架会静默抹除或拒收 `anyOf`/`oneOf`/`allOf`、
/// 本地 `$ref` 与数组型 `type`。开启 [`ToolSchemaDialect::FlattenUnions`] 后，
/// 传输层在编码阶段统一拍平并把分支约束写入 `description`，同时保护内置工具与外部 MCP/插件工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSchemaDialect {
    /// 保留工具原始 JSON Schema（仅做目标协议自身的必要清理）。
    #[default]
    Standard,
    /// 递归拍平联合/组合关键字与数组型 `type`，仅发送跨网关最小公倍数 JSON Schema。
    ///
    /// 该模式对 nullable 与异构联合属于有损兼容降级（收窄为单一代表类型并写入 `description`），
    /// 仅在目标网关不兼容标准 JSON Schema 时按需启用。
    FlattenUnions,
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
    pub(crate) fn effort_value(&self, effort: &Effort) -> String {
        self.effort_map
            .get(effort)
            .cloned()
            .unwrap_or_else(|| effort.as_str().to_owned())
    }
}

/// 仅在显式选择 persistent 时生效。Codex 由客户端计时，Native 由 Responses 托管。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistentProtocol {
    #[default]
    Codex,
    Native,
}

/// 线格式开关。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WireConfig {
    /// 输出长度上限使用的字段名。
    pub max_output_tokens_field: MaxTokensField,
    /// 是否支持 `stop` / `stop_sequences`。
    pub supports_stop: bool,
    /// 思维链回传时使用的字段名。
    pub reasoning_field: String,
    /// 响应侧识别思维链的字段名候选，按顺序匹配。
    pub reasoning_field_aliases: Vec<String>,
    /// Chat 协议下思考字段的线形状。
    pub thinking: ThinkingWire,
    /// 持续推理的协议方言。
    pub persistent_protocol: PersistentProtocol,
    /// 工具选择方言。
    pub tool_choice_dialect: ToolChoiceDialect,
    /// 工具参数 JSON Schema 方言。
    pub tool_schema_dialect: ToolSchemaDialect,
    /// 是否支持 `parallel_tool_calls`。
    pub parallel_tool_calls: bool,
    /// 是否支持 `developer` 角色；`false` 时降级为 `system`。
    pub developer_role: bool,
    /// 响应格式方言。
    pub response_format_dialect: ResponseFormatDialect,
}

impl Default for WireConfig {
    fn default() -> Self {
        Self {
            max_output_tokens_field: MaxTokensField::MaxTokens,
            supports_stop: true,
            reasoning_field: "reasoning_content".into(),
            reasoning_field_aliases: vec!["reasoning_content".into(), "reasoning".into()],
            thinking: ThinkingWire::default(),
            persistent_protocol: PersistentProtocol::default(),
            tool_choice_dialect: ToolChoiceDialect::Standard,
            tool_schema_dialect: ToolSchemaDialect::Standard,
            parallel_tool_calls: true,
            developer_role: false,
            response_format_dialect: ResponseFormatDialect::Standard,
        }
    }
}

/// 提示缓存存活时长。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheTtl {
    /// 5 分钟（Anthropic 默认）。
    FiveMinutes,
    /// 30 分钟（Chat / Responses 的显式缓存模式）。
    ThirtyMinutes,
    /// 1 小时。
    OneHour,
}

impl CacheTtl {
    /// 线上字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            CacheTtl::FiveMinutes => "5m",
            CacheTtl::ThirtyMinutes => "30m",
            CacheTtl::OneHour => "1h",
        }
    }
}

/// 指令消息内的缓存断点坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionBlock {
    /// 请求消息下标（0 基）。
    pub message: usize,
    /// 该消息内的内容块下标（0 基）。
    pub block: usize,
}

/// 提示缓存配置。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    /// 缓存路由键（Chat / Responses 的 `prompt_cache_key`；Anthropic 无对应字段）。
    pub key: Option<String>,
    /// 消息下标（0 基），在该消息末尾写缓存断点。
    pub breakpoints: Vec<usize>,
    /// 指令消息内的内容块断点（0 基），断点落在这些块上。
    ///
    /// 空表示不按块落位。用于把与工作目录无关的静态前缀单独缓存：断点落在静态
    /// 前缀的最后一块上，同一静态前缀在不同工作目录、不同会话之间共享缓存。
    /// 指令消息被上提到顶层 `system` 时坐标换算到该系统数组内。
    pub instruction_blocks: Vec<InstructionBlock>,
    /// 缓存存活时长。
    pub ttl: Option<CacheTtl>,
}

/// 供应商配置体。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// 仅供错误诊断使用的本地供应商名称，不参与上游请求或配置序列化。
    #[serde(skip)]
    pub provider_id: String,
    /// 线上协议。
    pub protocol: Protocol,
    /// 接口根地址，含版本前缀，如 `https://api.openai.com/v1`。
    pub base_url: String,
    /// 模型名；Azure 下即 deployment 名。
    pub model: String,
    /// 鉴权方式。
    pub auth: Auth,
    /// 端点风格。
    pub endpoint: EndpointStyle,
    /// 线格式开关。
    pub wire: WireConfig,
    /// 附加请求头。
    pub headers: BTreeMap<String, String>,
    /// 并入请求体顶层的厂商扩展字段；与标准字段同名时标准字段胜出。
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// 超时（秒）：非流式请求是整请求总时长，流式请求是等待响应头的上限。
    pub timeout_secs: Option<f64>,
    /// 连接建立（DNS/TCP/TLS）的时限，单位为秒；不包含等待模型响应头的时间。
    ///
    /// 同一时限共享连接池；未设置时沿用 [`crate::ClientBuilder::connect_timeout`]。
    /// 非流式响应生成与流式首包等待受 `timeout_secs` 约束；模型生成阶段没有本地硬时限。
    pub connect_timeout_secs: Option<f64>,
    /// 重试策略。
    pub retry: RetryPolicy,
}

impl LlmConfig {
    /// 复制配置体并替换模型名（切换模型时的常规操作）。
    pub fn with_model(&self, model: impl Into<String>) -> LlmConfig {
        let mut next = self.clone();
        next.model = model.into();
        next
    }

    /// 本次请求实际写入请求体的推理强度原文（与三协议编码器同源）。
    ///
    /// Chat 标准格式关闭思考时发送 none；显式厂商 toggle 自行表达关闭，不另发强度。
    /// Anthropic 关闭思考时不发送强度；Responses 关闭时发送 none。
    /// core 用本方法与上游回显比对，因此必须与编码器的结果一致。
    pub fn wire_effort(&self, reasoning: Option<&ReasoningConfig>) -> Option<String> {
        let reasoning = reasoning?;
        if reasoning.persistent() {
            return (self.protocol == Protocol::OpenAiResponses
                && self.wire.persistent_protocol == PersistentProtocol::Codex)
                .then(|| "disabled".to_owned());
        }
        match self.protocol {
            Protocol::OpenAiChat => {
                if !reasoning.enabled {
                    self.wire.thinking.effort_field.as_ref()?;
                    return self
                        .wire
                        .thinking
                        .toggle_field
                        .is_none()
                        .then(|| self.wire.thinking.effort_value(&Effort::None));
                }
                self.wire.thinking.effort_field.as_ref()?;
                reasoning
                    .effort
                    .as_ref()
                    .map(|effort| self.wire.thinking.effort_value(effort))
            }
            Protocol::OpenAiResponses => {
                if reasoning.enabled {
                    reasoning
                        .effort
                        .as_ref()
                        .map(|effort| effort.as_str().to_owned())
                } else {
                    Some(Effort::None.as_str().to_owned())
                }
            }
            Protocol::AnthropicMessages => {
                if !reasoning.enabled {
                    return None;
                }
                if self
                    .extra_body
                    .get("thinking")
                    .and_then(|value| value.get("type"))
                    .and_then(serde_json::Value::as_str)
                    == Some("enabled")
                {
                    // budget_tokens 模式不自动附加仅部分旧模型支持的 effort。
                    return self
                        .extra_body
                        .get("output_config")
                        .and_then(|value| value.get("effort"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                }
                if reasoning.enabled {
                    reasoning
                        .effort
                        .as_ref()
                        .map(|effort| effort.as_str().to_owned())
                } else {
                    None
                }
            }
            Protocol::GeminiGenerateContent => {
                if !reasoning.enabled {
                    return None;
                }
                // 显式配置 thinkingBudget（Gemini 2.5 预算模式）时不自动注入互斥的 thinkingLevel。
                if self
                    .extra_body
                    .get("generationConfig")
                    .and_then(|v| v.get("thinkingConfig"))
                    .and_then(|v| v.get("thinkingBudget"))
                    .is_some_and(|v| !v.is_null())
                {
                    return None;
                }
                reasoning
                    .effort
                    .as_ref()
                    .map(|effort| effort.as_str().to_owned())
            }
        }
    }

    /// 模型目录沿用推理端点的版本路径规则，不包含会话模型或 deployment。
    pub fn models_endpoint_url(&self) -> String {
        match &self.endpoint {
            EndpointStyle::Default => match self.protocol {
                Protocol::GeminiGenerateContent => {
                    format!("{}/models", normalize_gemini_base_url(&self.base_url))
                }
                _ => format!("{}/models", normalize_base_url(&self.base_url)),
            },
            EndpointStyle::Azure { api_version } => format!(
                "{}/openai/models?api-version={api_version}",
                self.base_url.trim_end_matches('/')
            ),
            EndpointStyle::VertexAi { project, location } => format!(
                "{}/projects/{project}/locations/{location}/publishers/google/models",
                normalize_vertex_base_url(&self.base_url)
            ),
        }
    }

    /// 图像生成端点（OpenAI 为 `POST .../images/generations`，Gemini 为 `:generateContent`）。
    pub fn images_generations_url(&self) -> String {
        self.images_endpoint_url("images/generations")
    }

    /// 图像编辑端点（OpenAI 为 `POST .../images/edits`，Gemini 为 `:generateContent`）。
    pub fn images_edits_url(&self) -> String {
        self.images_endpoint_url("images/edits")
    }

    fn images_endpoint_url(&self, path: &str) -> String {
        if self.protocol == Protocol::GeminiGenerateContent {
            return self.endpoint_url_for(false);
        }
        match &self.endpoint {
            EndpointStyle::Default => format!("{}/{path}", normalize_base_url(&self.base_url)),
            EndpointStyle::Azure { api_version } => format!(
                "{}/openai/deployments/{}/{path}?api-version={api_version}",
                self.base_url.trim_end_matches('/'),
                self.model
            ),
            EndpointStyle::VertexAi { .. } => self.endpoint_url_for(false),
        }
    }

    /// 本次请求的完整 URL（非流式；流式请调用 [`LlmConfig::endpoint_url_for`]）。
    pub(crate) fn endpoint_url(&self) -> String {
        self.endpoint_url_for(false)
    }

    /// 按是否流式生成完整请求 URL（Gemini 的流式与非流式使用不同动作后缀与查询串）。
    pub(crate) fn endpoint_url_for(&self, stream: bool) -> String {
        match (&self.protocol, &self.endpoint) {
            (Protocol::GeminiGenerateContent, EndpointStyle::Default) => {
                let base = normalize_gemini_base_url(&self.base_url);
                let model = strip_models_prefix(&self.model);
                if stream {
                    format!("{base}/models/{model}:streamGenerateContent?alt=sse")
                } else {
                    format!("{base}/models/{model}:generateContent")
                }
            }
            (_, EndpointStyle::VertexAi { project, location }) => {
                let base = normalize_vertex_base_url(&self.base_url);
                let model = strip_models_prefix(&self.model);
                if stream {
                    format!(
                        "{base}/projects/{project}/locations/{location}/publishers/google/models/{model}:streamGenerateContent?alt=sse"
                    )
                } else {
                    format!(
                        "{base}/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent"
                    )
                }
            }
            (_, EndpointStyle::Default) => {
                format!(
                    "{}/{}",
                    normalize_base_url(&self.base_url),
                    self.protocol.path()
                )
            }
            (_, EndpointStyle::Azure { api_version }) => format!(
                "{}/openai/deployments/{}/{}?api-version={api_version}",
                self.base_url.trim_end_matches('/'),
                self.model,
                self.protocol.path()
            ),
        }
    }
}

fn strip_models_prefix(model: &str) -> &str {
    model.strip_prefix("models/").unwrap_or(model)
}

pub(crate) fn normalize_base_url(raw: &str) -> String {
    let skip_version = raw.ends_with('#');
    let base = raw.trim_end_matches('#').trim_end_matches('/');
    if skip_version || base.ends_with("/v1") {
        base.to_owned()
    } else {
        format!("{base}/v1")
    }
}

pub(crate) fn normalize_gemini_base_url(raw: &str) -> String {
    let skip_version = raw.ends_with('#');
    let base = raw.trim_end_matches('#').trim_end_matches('/');
    if skip_version
        || base.ends_with("/v1beta")
        || base.ends_with("/v1")
        || base.ends_with("/v1alpha")
        || base.ends_with("/v1beta1")
    {
        base.to_owned()
    } else {
        format!("{base}/v1beta")
    }
}

fn normalize_vertex_base_url(raw: &str) -> String {
    let skip_version = raw.ends_with('#');
    let base = raw.trim_end_matches('#').trim_end_matches('/');
    if skip_version || base.ends_with("/v1") || base.ends_with("/v1beta1") {
        base.to_owned()
    } else {
        format!("{base}/v1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn endpoint_urls_normalize_v1_and_honor_escape_marker() {
        for (protocol, base_url, expected) in [
            (
                Protocol::OpenAiChat,
                "https://api.deepseek.com/v1",
                "https://api.deepseek.com/v1/chat/completions",
            ),
            (
                Protocol::OpenAiResponses,
                "https://example.com/",
                "https://example.com/v1/responses",
            ),
            (
                Protocol::OpenAiResponses,
                "https://example.com/v1",
                "https://example.com/v1/responses",
            ),
            (
                Protocol::OpenAiResponses,
                "https://example.com/v1/",
                "https://example.com/v1/responses",
            ),
            (
                Protocol::OpenAiResponses,
                "https://example.com/v1/v1#",
                "https://example.com/v1/v1/responses",
            ),
        ] {
            let config = LlmConfig {
                protocol,
                base_url: base_url.into(),
                ..Default::default()
            };
            assert_eq!(config.endpoint_url(), expected, "{protocol:?} {base_url}");
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let err = serde_json::from_value::<LlmConfig>(json!({"base_uri": "x"})).unwrap_err();
        assert!(err.to_string().contains("base_uri"), "{err}");

        let err = serde_json::from_value::<WireConfig>(json!({"max_tokens_field": "max_tokens"}))
            .unwrap_err();
        assert!(err.to_string().contains("max_tokens_field"), "{err}");

        let err = serde_json::from_value::<CacheConfig>(json!({"breakpoint": [1]})).unwrap_err();
        assert!(err.to_string().contains("breakpoint"), "{err}");
    }

    #[test]
    fn auth_debug_never_leaks_secrets() {
        let bearer = Auth::Bearer("sk-secret".into());
        let debug = format!("{bearer:?}");
        assert_eq!(debug, "Bearer(\"***\")");
        assert!(!debug.contains("sk-secret"));

        let header = Auth::Header {
            name: "api-key".into(),
            value: "azure-secret".into(),
        };
        let debug = format!("{header:?}");
        assert!(debug.contains("api-key"), "{debug}");
        assert!(!debug.contains("azure-secret"), "{debug}");

        assert_eq!(format!("{:?}", Auth::None), "None");
    }

    #[test]
    fn auth_from_env_reports_missing_variable_with_context() {
        moc_i18n::set_locale("zh");
        let err = Auth::from_env("MOC_LLM_TEST_MISSING_KEY_7f3a").unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("MOC_LLM_TEST_MISSING_KEY_7f3a"), "{text}");
        assert!(text.contains("读取环境变量"), "{text}");
    }

    #[test]
    fn azure_endpoint_uses_deployment_and_api_version() {
        let config = LlmConfig {
            protocol: Protocol::OpenAiChat,
            base_url: "https://contoso.openai.azure.com".into(),
            model: "gpt-4o-deploy".into(),
            endpoint: EndpointStyle::Azure {
                api_version: "2025-04-01-preview".into(),
            },
            ..Default::default()
        };
        assert_eq!(
            config.endpoint_url(),
            "https://contoso.openai.azure.com/openai/deployments/gpt-4o-deploy/chat/completions?api-version=2025-04-01-preview"
        );
    }
}
