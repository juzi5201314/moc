//! Provider/model 配置解析与 moc-llm 配置映射。

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use moc_i18n::t;
use moc_llm::{
    Auth, EndpointStyle, LlmConfig, MaxTokensField, Protocol, ReasoningEcho,
    ResponseFormatDialect, RetryPolicy, ThinkingWire, ToolChoiceDialect, ToolSchemaDialect,
    WireConfig,
};
use serde::Deserialize;

use crate::error::CoreError;

/// 缓存保留策略；自动遵循协议默认，不进行额外预热请求。
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CachePolicy {
    #[default]
    Auto,
    Short,
    Long,
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ProviderApi {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
    GeminiGenerateContent,
}

impl ProviderApi {
    fn protocol(&self) -> Protocol {
        match self {
            Self::OpenaiChat => Protocol::OpenAiChat,
            Self::OpenaiResponses => Protocol::OpenAiResponses,
            Self::AnthropicMessages => Protocol::AnthropicMessages,
            Self::GeminiGenerateContent => Protocol::GeminiGenerateContent,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ModelCatalog {
    /// 模型选择器里置顶的最近使用条数；0 表示不记录也不显示。
    pub recent: usize,
    pub roles: ModelRoles,
    pub fusion: FusionDefaults,
    pub pricing: crate::pricing::PricingConfig,
}

impl Default for ModelCatalog {
    fn default() -> Self {
        Self {
            recent: 5,
            roles: ModelRoles::default(),
            fusion: FusionDefaults::default(),
            pricing: crate::pricing::PricingConfig::default(),
        }
    }
}

/// 模型角色选择器：继承当前/父会话模型。
pub const ROLE_INHERIT: &str = "inherit";
/// 模型角色选择器：禁用该角色能力。
pub const ROLE_NONE: &str = "none";
/// 会话标题角色选择器：不调用模型，使用本地规则生成。
pub const ROLE_LOCAL: &str = "local";

/// Fusion 选择器别名：展开为 `[models.fusion]` 里配置的 lead/sidekick 组合。
pub const FUSION_ALIAS: &str = "fusion";
/// 显式 Fusion 选择器前缀：`fusion:<lead>+<sidekick>`。
///
/// `+` 两侧各是一个普通的 供应商/模型[:等级] selector，用 `split_once('+')` 切开；
/// 因此 Lead 的模型 ID 不能含 `+`，Sidekick 的 ID 则完整保留。
pub use moc_shared::model::FUSION_PREFIX;

/// selector 是否是 Fusion 选择器（别名或显式组合）。
///
/// 持久化的 `session.model` 恒为规范形 `fusion:lead+sidekick`，前缀判定即可。
pub fn is_fusion_selector(selector: &str) -> bool {
    selector == FUSION_ALIAS || selector.starts_with(FUSION_PREFIX)
}

/// 已持久化的 selector 字符串 → 真实发请求的 selector：规范 Fusion 形式
/// 返回 lead 段，普通 selector 原样返回。
///
/// 与 [`crate::ResolvedModel::actual_selector`] 对应：后者作用于已解析的
/// `ResolvedModel`，本函数作用于未解析的字符串（如 transcript 里记录的
/// `model` 字段）。
pub fn request_selector(selector: &str) -> &str {
    match selector.strip_prefix(FUSION_PREFIX) {
        Some(rest) => rest.split_once('+').map_or(rest, |(lead, _)| lead),
        None => selector,
    }
}

/// `[models.fusion]`：别名 `fusion` 展开用的默认组合；两侧都为空表示未配置。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FusionDefaults {
    pub lead: String,
    pub sidekick: String,
}

/// 一次 Fusion 会话的模型组合（规范 selector）。
///
/// lead 是本会话实际发请求的模型；sidekick 供 `sidekick` 工具创建持久子会话。
#[derive(Debug, Clone)]
pub struct FusionModels {
    pub lead: String,
    pub sidekick: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelRoles {
    pub plan_reviewer: String,
    pub explore: String,
    pub title: String,
    pub title_fallback_to_main: bool,
    pub browser: String,
    pub image_gen: String,
}

impl Default for ModelRoles {
    fn default() -> Self {
        Self {
            explore: ROLE_INHERIT.into(),
            plan_reviewer: ROLE_INHERIT.into(),
            title: ROLE_INHERIT.into(),
            title_fallback_to_main: false,
            browser: ROLE_INHERIT.into(),
            image_gen: ROLE_NONE.into(),
        }
    }
}

impl ModelRoles {
    /// 设置校验与看板共用同一份可选角色，只允许单个对话模型或继承协调者。
    pub(crate) fn swarm_roles(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("role:explore", self.explore.as_str()),
            ("role:browser", self.browser.as_str()),
            ("role:title", self.title.as_str()),
        ]
        .into_iter()
        .filter(|(_, model)| {
            !matches!(*model, ROLE_NONE | ROLE_LOCAL) && !is_fusion_selector(model)
        })
    }

    /// 返回引用目标，普通选择器不展开。含斜杠的供应商/模型仍按原规则解析。
    pub(crate) fn swarm_role(&self, preference: &str) -> Result<Option<&str>, CoreError> {
        if !preference.starts_with("role:") || preference.contains('/') {
            return Ok(None);
        }
        let model = self
            .swarm_roles()
            .find_map(|(role, model)| (role == preference).then_some(model))
            .ok_or_else(|| {
                CoreError::Config(t!("core.swarm.invalid_role", role = preference).into_owned())
            })?;
        Ok(Some(model))
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RateLimitScope {
    #[default]
    Provider,
    Model,
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ProviderDocument {
    /// 是否启用该供应商；关闭后其下模型不在选择器显示且不可调用，但保留配置。
    pub enabled: bool,
    pub api: Option<ProviderApi>,
    pub base_url: String,
    pub api_key: String,
    pub headers: BTreeMap<String, String>,
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    pub timeout_secs: Option<f64>,
    pub connect_timeout_secs: Option<f64>,
    pub max_concurrency: usize,
    rate_limit_scope: RateLimitScope,
    pub cache: CachePolicy,
    #[serde(deserialize_with = "deserialize_provider_retry")]
    pub retry: RetryPolicy,
    pub endpoint: EndpointStyle,
    pub models: BTreeMap<String, ModelDocument>,
}

impl Default for ProviderDocument {
    fn default() -> Self {
        Self {
            enabled: true,
            api: None,
            base_url: String::new(),
            api_key: String::new(),
            headers: BTreeMap::new(),
            extra_body: serde_json::Map::new(),
            timeout_secs: None,
            connect_timeout_secs: Some(20.0),
            max_concurrency: 0,
            rate_limit_scope: RateLimitScope::Provider,
            cache: CachePolicy::Auto,
            retry: provider_retry_defaults(),
            endpoint: EndpointStyle::default(),
            models: BTreeMap::new(),
        }
    }
}

fn provider_retry_defaults() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 10,
        initial_backoff_secs: 0.5,
        max_backoff_secs: 300.0,
        jitter: true,
    }
}

fn deserialize_provider_retry<'de, D>(deserializer: D) -> Result<RetryPolicy, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // 部分表覆写仍继承 core 默认，而不是 LLM 独立客户端的三次重试策略。
    let mut defaults =
        serde_json::to_value(provider_retry_defaults()).map_err(serde::de::Error::custom)?;
    defaults
        .as_object_mut()
        .expect("RetryPolicy 是对象")
        .extend(serde_json::Map::<String, serde_json::Value>::deserialize(
            deserializer,
        )?);
    serde_json::from_value(defaults).map_err(serde::de::Error::custom)
}

/// 配置文件中的逐字段定价覆写；未填项继承在线自动匹配价，`input`/`output` 无匹配时按 `0` 处理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelPricingOverride {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl ModelPricingOverride {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
    }
}

/// 保留未填写项，通配规则和模型显式值合并后再逐项继承供应商策略。
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ModelRetry {
    max_attempts: Option<u32>,
    initial_backoff_secs: Option<f64>,
    max_backoff_secs: Option<f64>,
    jitter: Option<bool>,
}

impl ModelRetry {
    fn resolve(&self, base: &RetryPolicy) -> RetryPolicy {
        RetryPolicy {
            max_attempts: self.max_attempts.unwrap_or(base.max_attempts),
            initial_backoff_secs: self
                .initial_backoff_secs
                .unwrap_or(base.initial_backoff_secs),
            max_backoff_secs: self.max_backoff_secs.unwrap_or(base.max_backoff_secs),
            jitter: self.jitter.unwrap_or(base.jitter),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ModelDocument {
    /// 是否启用该模型；关闭后从模型选择器隐藏，但保留模型参数配置。
    pub enabled: bool,
    pub context_window: u64,
    pub max_output_tokens: u32,
    /// 请求体字节上限；留空使用协议无关的 50 MiB 默认值。
    pub max_request_bytes: Option<u64>,
    max_concurrency: usize,
    timeout_secs: Option<f64>,
    retry: ModelRetry,
    cache: Option<CachePolicy>,
    pub reasoning: bool,
    /// `None` 表示使用统一的默认推理等级集合。
    pub thinking_levels: Option<Vec<ThinkingLevel>>,
    pub input: Vec<ModelInput>,
    pub compat: ModelCompat,
    /// 每百万 token 定价覆写（美元）；未填项继承在线自动匹配价，无匹配时 input/output 按 0 处理。
    pub pricing: Option<ModelPricingOverride>,
    /// 是否支持 Fast Mode；开启后前端显示开关，会话打开开关时请求带 `service_tier = "fast"`。
    pub fast_mode: bool,
    /// 对话模型的 Responses WebSocket v2 开关，默认关闭。
    pub websocket: bool,
    /// 高度实验性：是否启用疑似上游路由异常或模型降智检测（默认关闭，修改后即时生效）。
    pub detect_degradation: bool,
    /// 图片生成模型：仅在 Image Playground 可见，Agent 主界面隐藏。
    pub image_gen: bool,
}
impl Default for ModelDocument {
    fn default() -> Self {
        Self {
            enabled: true,
            context_window: 200_000,
            max_output_tokens: 32_000,
            max_request_bytes: None,
            max_concurrency: 0,
            timeout_secs: None,
            retry: ModelRetry::default(),
            cache: None,
            reasoning: true,
            thinking_levels: None,
            input: vec![ModelInput::Text],
            compat: ModelCompat::default(),
            pricing: None,
            fast_mode: false,
            websocket: false,
            detect_degradation: false,
            image_gen: false,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ModelCompat {
    pub max_output_tokens_field: MaxTokensField,
    pub supports_stop: bool,
    pub supports_prompt_cache_key: bool,
    pub reasoning_field: String,
    pub reasoning_field_aliases: Vec<String>,
    pub tool_choice_dialect: ToolChoiceDialect,
    pub tool_schema_dialect: ToolSchemaDialect,
    pub parallel_tool_calls: bool,
    pub developer_role: bool,
    pub response_format_dialect: ResponseFormatDialect,
    pub echo_reasoning: ReasoningEcho,
    pub persistent_protocol: moc_llm::PersistentProtocol,
    pub requires_reasoning_content_for_tool_calls: bool,
    pub requires_reasoning_content_for_all_assistant_turns: bool,
    pub requires_assistant_content_for_tool_calls: bool,
    pub thinking: ThinkingWire,
    pub headers: BTreeMap<String, String>,
    pub extra_body: serde_json::Map<String, serde_json::Value>,
}

impl Default for ModelCompat {
    fn default() -> Self {
        Self {
            max_output_tokens_field: MaxTokensField::default(),
            supports_stop: true,
            supports_prompt_cache_key: true,
            reasoning_field: "reasoning_content".into(),
            reasoning_field_aliases: vec!["reasoning_content".into(), "reasoning".into()],
            tool_choice_dialect: ToolChoiceDialect::default(),
            tool_schema_dialect: ToolSchemaDialect::default(),
            parallel_tool_calls: true,
            developer_role: false,
            response_format_dialect: ResponseFormatDialect::default(),
            echo_reasoning: ReasoningEcho::default(),
            persistent_protocol: moc_llm::PersistentProtocol::default(),
            requires_reasoning_content_for_tool_calls: false,
            requires_reasoning_content_for_all_assistant_turns: false,
            requires_assistant_content_for_tool_calls: false,
            thinking: ThinkingWire::default(),
            headers: BTreeMap::new(),
            extra_body: serde_json::Map::new(),
        }
    }
}

pub use moc_shared::model::ThinkingLevel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelInput {
    Text,
    Image,
    Audio,
    Video,
}

/// 模型可用于请求前置校验的能力位。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub text: bool,
    pub image: bool,
    pub audio: bool,
    pub video: bool,
    pub reasoning: bool,
}

/// 从 provider/model selector 解析得到的可调用模型。
#[derive(Clone)]
pub struct ResolvedModel {
    /// 规范 selector，包含最终 thinking level。
    pub selector: String,
    /// 协议层展示用模型 ID（不包含 thinking level）。
    pub id: String,
    /// 协议层展示名。
    pub display_name: String,
    /// 上游 provider 标识。
    pub provider_id: String,
    /// 上游 model/deployment 标识。
    pub model_id: String,
    /// 模型请求能力。
    pub capabilities: ModelCapabilities,
    /// 模型上下文窗口上限。
    pub context_window: u64,
    /// 请求体字节上限；`None` 时由图片预算模块采用默认值。
    pub max_request_bytes: Option<u64>,
    pub max_output_tokens: u32,
    /// 解析后的模型 thinking level。
    pub thinking_level: ThinkingLevel,
    /// 模型允许选择的 thinking level；`off` 始终可用于显式关闭推理。
    pub thinking_levels: Vec<ThinkingLevel>,
    /// 每百万 token 定价覆写（美元）；`None` 表示未手动覆盖。
    pub pricing: Option<ModelPricingOverride>,
    /// 模型配置了 `fast_mode = true`，即上游接受 `service_tier = "fast"`。
    pub fast_mode: bool,
    /// 高度实验性：启用该模型的疑似降智 / 上游路由异常启发式检测。
    pub detect_degradation: bool,
    /// 是否为图片生成模型（仅 Image Playground 可见）。
    pub image_gen: bool,
    /// 供应商协议配置。
    pub llm: LlmConfig,
    /// 供应商总上限与模型独立上限同时生效，各自为 0 时不限制该层。
    pub max_concurrency: usize,
    pub model_max_concurrency: usize,
    pub(crate) rate_scope: crate::concurrency::RateScope,
    pub cache: CachePolicy,
    /// 默认思维链回传策略。
    pub echo_reasoning: ReasoningEcho,
    /// Chat/Responses 上游是否接受提示_cache_key。
    pub supports_prompt_cache_key: bool,
    /// 工具调用回传 reasoning_content 的上游约束。
    pub requires_reasoning_content_for_tool_calls: bool,
    /// 所有 assistant 历史都必须携带 reasoning_content。
    pub requires_reasoning_content_for_all_assistant_turns: bool,
    /// 工具调用回传 assistant content 的上游约束。
    pub requires_assistant_content_for_tool_calls: bool,
    /// Fusion 组合；普通模型为 `None`。此时 `selector` 是规范 Fusion selector，
    /// 其余字段（llm、provider、能力等）都是 lead 模型的。
    pub fusion: Option<FusionModels>,
}

impl ResolvedModel {
    /// 实际发请求的模型 selector：Fusion 取 lead，普通模型取自身。
    ///
    /// 子代理继承、用量记账与定价查询都用它；会话头与系统提示仍用规范
    /// `selector`（Fusion 时是组合形式）。
    pub fn actual_selector(&self) -> &str {
        match &self.fusion {
            Some(fusion) => &fusion.lead,
            None => &self.selector,
        }
    }

    /// 按会话开关启用 Fast Mode：模型支持且会话打开时写入高速档位（Gemini 用顶层
    /// `serviceTier = "priority"`，其余协议用 `service_tier = "fast"`）。
    pub fn with_fast_mode(mut self, enabled: bool) -> Self {
        if enabled && self.fast_mode {
            if self.llm.protocol == Protocol::GeminiGenerateContent {
                self.llm
                    .extra_body
                    .insert("serviceTier".to_owned(), serde_json::json!("priority"));
            } else {
                self.llm
                    .extra_body
                    .insert("service_tier".to_owned(), serde_json::json!("fast"));
            }
        }
        self
    }
}

#[derive(Clone)]
pub(super) struct ResolvedProvider {
    enabled: bool,
    api: ProviderApi,
    base_url: String,
    auth: Auth,
    headers: BTreeMap<String, String>,
    extra_body: serde_json::Map<String, serde_json::Value>,
    timeout_secs: Option<f64>,
    connect_timeout_secs: Option<f64>,
    max_concurrency: usize,
    rate_limit_scope: RateLimitScope,
    cache: CachePolicy,
    retry: RetryPolicy,
    endpoint: EndpointStyle,
    models: BTreeMap<String, ModelDocument>,
}

impl ResolvedProvider {
    pub(super) fn contains_model(&self, model_id: &str) -> bool {
        self.models.contains_key(model_id)
    }

    pub(super) fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(super) fn catalog_config(&self, provider_id: &str) -> LlmConfig {
        LlmConfig {
            provider_id: provider_id.to_owned(),
            protocol: self.api.protocol(),
            base_url: self.base_url.clone(),
            auth: self.auth.clone(),
            headers: self.headers.clone(),
            endpoint: self.endpoint.clone(),
            connect_timeout_secs: self.connect_timeout_secs,
            ..Default::default()
        }
    }
    pub(super) fn from_document(
        id: &str,
        document: ProviderDocument,
        route: &moc_network::Route,
    ) -> Result<Self, CoreError> {
        let api = document.api.ok_or_else(|| {
            CoreError::Config(t!("core.err.provider_no_api", id = id).into_owned())
        })?;
        if !(document.base_url.starts_with("https://") || document.base_url.starts_with("http://"))
        {
            return Err(CoreError::Config(
                t!("core.err.provider_base_url", id = id).into_owned(),
            ));
        }
        if let EndpointStyle::VertexAi { project, location } = &document.endpoint {
            if api.protocol() != Protocol::GeminiGenerateContent {
                return Err(CoreError::Config(
                    t!("core.err.vertex_endpoint_api", id = id).into_owned(),
                ));
            }
            if project.is_empty()
                || project.chars().any(char::is_whitespace)
                || project.contains('/')
            {
                return Err(CoreError::Config(
                    t!("core.err.vertex_project_invalid", id = id).into_owned(),
                ));
            }
            if location.is_empty()
                || location.chars().any(char::is_whitespace)
                || location.contains('/')
            {
                return Err(CoreError::Config(
                    t!("core.err.vertex_location_invalid", id = id).into_owned(),
                ));
            }
        }
        super::parameters::validate(
            api.protocol(),
            &document.extra_body,
            &format!("providers.{id}.extra_body"),
        )?;
        // 上下文窗口为 0 会使压缩阈值饱和为 0，导致每一轮都触发压缩。
        for (model_id, model) in &document.models {
            let valid_duration = |secs| std::time::Duration::try_from_secs_f64(secs).is_ok();
            if model.timeout_secs.is_some_and(|secs| !valid_duration(secs))
                || model.retry.max_attempts == Some(0)
                || model
                    .retry
                    .initial_backoff_secs
                    .is_some_and(|secs| !valid_duration(secs))
                || model
                    .retry
                    .max_backoff_secs
                    .is_some_and(|secs| !valid_duration(secs))
            {
                return Err(CoreError::Config(
                    t!(
                        "core.err.model_runtime_invalid",
                        provider = id,
                        model = model_id
                    )
                    .into_owned(),
                ));
            }
            if model.image_gen {
                // 图片生成模型不走聊天协议，跳过聊天专属校验，允许 compat.extra_body 携带任意生图参数。
                continue;
            }
            if model.context_window == 0 {
                return Err(CoreError::Config(
                    t!(
                        "core.err.model_ctx_positive",
                        provider = id,
                        model = model_id
                    )
                    .into_owned(),
                ));
            }
            if model.max_request_bytes == Some(0) {
                return Err(CoreError::Config(
                    t!(
                        "core.err.model_req_bytes_positive",
                        provider = id,
                        model = model_id
                    )
                    .into_owned(),
                ));
            }
            if let Some(levels) = &model.thinking_levels
                && (levels.is_empty() || levels.contains(&ThinkingLevel::Off))
            {
                return Err(CoreError::Config(
                    t!(
                        "core.err.model_thinking_non_off",
                        provider = id,
                        model = model_id
                    )
                    .into_owned(),
                ));
            }
            if api.protocol() != Protocol::OpenAiResponses
                && model
                    .thinking_levels
                    .as_ref()
                    .is_some_and(|levels| levels.contains(&ThinkingLevel::Persistent))
            {
                return Err(CoreError::Config(
                    t!("llm.err.persistent_protocol").into_owned(),
                ));
            }
            let body =
                super::parameters::merge_body(&document.extra_body, &model.compat.extra_body);
            super::parameters::validate(
                api.protocol(),
                &body,
                &format!("providers.{id}.models.{model_id}.compat.extra_body"),
            )?;
            if model.reasoning
                && let Some(level) =
                    super::parameters::default_effort(api.protocol(), &body, &model.compat.thinking)
                && level != ThinkingLevel::Off
                && !effective_thinking_levels(model).contains(&level)
            {
                return Err(CoreError::Config(
                    t!(
                        "core.err.model_default_effort_missing",
                        provider = id,
                        model = model_id,
                        level = level.as_str()
                    )
                    .into_owned(),
                ));
            }
        }

        // 已停用的供应商跳过密钥环境变量/命令求值，避免停用项阻塞其他配置保存。
        let auth = if document.enabled {
            let key = resolve_secret(&format!("providers.{id}.api_key"), &document.api_key, route)?;
            match (api.protocol(), &document.endpoint, key) {
                (_, _, None) => Auth::None,
                (Protocol::AnthropicMessages, _, Some(value)) => Auth::Header {
                    name: "x-api-key".into(),
                    value,
                },
                (Protocol::GeminiGenerateContent, EndpointStyle::VertexAi { .. }, Some(value)) => {
                    Auth::Bearer(value)
                }
                (Protocol::GeminiGenerateContent, _, Some(value)) => Auth::Header {
                    name: "x-goog-api-key".into(),
                    value,
                },
                (_, _, Some(value)) => Auth::Bearer(value),
            }
        } else {
            Auth::None
        };
        Ok(Self {
            enabled: document.enabled,
            api,
            base_url: document.base_url,
            auth,
            headers: document.headers,
            extra_body: document.extra_body,
            timeout_secs: document.timeout_secs,
            connect_timeout_secs: document.connect_timeout_secs,
            max_concurrency: document.max_concurrency,
            rate_limit_scope: document.rate_limit_scope,
            cache: document.cache,
            retry: document.retry,
            endpoint: document.endpoint,
            models: document.models,
        })
    }

    fn resolve_model(
        &self,
        provider_id: &str,
        model_id: &str,
        model: &ModelDocument,
        level: Option<ThinkingLevel>,
    ) -> ResolvedModel {
        let mut extra_body =
            super::parameters::merge_body(&self.extra_body, &model.compat.extra_body);
        let cache = model.cache.unwrap_or(self.cache);
        if !model.image_gen
            && cache == CachePolicy::Long
            && matches!(
                self.api.protocol(),
                Protocol::OpenAiChat | Protocol::OpenAiResponses
            )
            && model.compat.supports_prompt_cache_key
        {
            // 24h 是 OpenAI 自动缓存协议的长保留值；只在用户明确选择长缓存时发送。
            extra_body
                .entry("prompt_cache_retention".to_owned())
                .or_insert_with(|| serde_json::json!("24h"));
        }
        let thinking_levels = effective_thinking_levels(model);
        if cache == CachePolicy::Off || !model.compat.supports_prompt_cache_key {
            for name in [
                "prompt_cache_key",
                "prompt_cache_options",
                "prompt_cache_retention",
            ] {
                extra_body.remove(name);
            }
        }
        if cache == CachePolicy::Off {
            extra_body.remove("cache_control");
        }
        let level = level.unwrap_or_else(|| {
            super::parameters::default_effort(
                self.api.protocol(),
                &extra_body,
                &model.compat.thinking,
            )
            .unwrap_or_else(|| {
                thinking_levels
                    .first()
                    .cloned()
                    .unwrap_or(ThinkingLevel::Off)
            })
        });
        if self.api.protocol() == Protocol::AnthropicMessages
            && level != ThinkingLevel::Off
            && let Some(thinking) = extra_body
                .get_mut("thinking")
                .and_then(serde_json::Value::as_object_mut)
            && thinking.get("type").and_then(serde_json::Value::as_str) == Some("disabled")
        {
            thinking.insert("type".into(), serde_json::json!("adaptive"));
        }
        if self.api.protocol() == Protocol::GeminiGenerateContent
            && level != ThinkingLevel::Off
            && let Some(thinking) = extra_body
                .get_mut("generationConfig")
                .and_then(serde_json::Value::as_object_mut)
                .and_then(|gen_cfg| gen_cfg.get_mut("thinkingConfig"))
                .and_then(serde_json::Value::as_object_mut)
            && thinking
                .get("thinkingBudget")
                .and_then(serde_json::Value::as_i64)
                == Some(0)
        {
            // 保留预算模式并切回动态思考预算（-1），避免删除后回退发送互斥的 thinkingLevel 导致 Gemini 2.5 报 400。
            thinking.insert("thinkingBudget".into(), serde_json::json!(-1));
        }
        // HTTP 请求头不区分大小写；先供应商后模型，避免大小写变体打乱覆盖顺序。
        let headers = self
            .headers
            .iter()
            .chain(&model.compat.headers)
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect();
        let llm = LlmConfig {
            provider_id: provider_id.to_owned(),
            protocol: self.api.protocol(),
            websocket: model.websocket
                && !model.image_gen
                && self.api.protocol() == Protocol::OpenAiResponses,
            base_url: self.base_url.clone(),
            model: model_id.to_owned(),
            auth: self.auth.clone(),
            endpoint: self.endpoint.clone(),
            wire: WireConfig {
                max_output_tokens_field: model.compat.max_output_tokens_field,
                supports_stop: model.compat.supports_stop,
                reasoning_field: model.compat.reasoning_field.clone(),
                reasoning_field_aliases: model.compat.reasoning_field_aliases.clone(),
                thinking: model.compat.thinking.clone(),
                persistent_protocol: model.compat.persistent_protocol,
                tool_choice_dialect: model.compat.tool_choice_dialect,
                tool_schema_dialect: model.compat.tool_schema_dialect,
                parallel_tool_calls: model.compat.parallel_tool_calls,
                developer_role: model.compat.developer_role,
                response_format_dialect: model.compat.response_format_dialect,
            },
            headers,
            extra_body,
            timeout_secs: match model.timeout_secs {
                Some(0.0) => None,
                value => value.or(self.timeout_secs),
            },
            connect_timeout_secs: self.connect_timeout_secs,
            retry: model.retry.resolve(&self.retry),
        };
        let id = format!("{provider_id}/{model_id}");
        let rate_scope = match self.rate_limit_scope {
            RateLimitScope::Provider => crate::concurrency::RateScope::Provider,
            RateLimitScope::Model => crate::concurrency::RateScope::Model(Arc::from(model_id)),
        };
        ResolvedModel {
            selector: format!("{id}:{}", level.as_str()),
            display_name: format!("{id} @{}", level.as_str()),
            id,
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            capabilities: ModelCapabilities {
                text: model.input.contains(&ModelInput::Text),
                image: model.input.contains(&ModelInput::Image),
                audio: model.input.contains(&ModelInput::Audio)
                    && llm.protocol != Protocol::AnthropicMessages,
                video: model.input.contains(&ModelInput::Video)
                    && matches!(
                        llm.protocol,
                        Protocol::OpenAiResponses | Protocol::GeminiGenerateContent
                    ),
                reasoning: model.reasoning,
            },
            context_window: model.context_window,
            max_request_bytes: model.max_request_bytes,
            max_output_tokens: model.max_output_tokens,
            thinking_level: level,
            thinking_levels,
            pricing: model.pricing,
            fast_mode: model.fast_mode,
            detect_degradation: model.detect_degradation,
            image_gen: model.image_gen,
            llm,
            max_concurrency: self.max_concurrency,
            model_max_concurrency: model.max_concurrency,
            rate_scope,
            cache,
            echo_reasoning: model.compat.echo_reasoning,
            supports_prompt_cache_key: model.compat.supports_prompt_cache_key,
            requires_reasoning_content_for_tool_calls: model
                .compat
                .requires_reasoning_content_for_tool_calls,
            requires_reasoning_content_for_all_assistant_turns: model
                .compat
                .requires_reasoning_content_for_all_assistant_turns,
            requires_assistant_content_for_tool_calls: model
                .compat
                .requires_assistant_content_for_tool_calls,
            fusion: None,
        }
    }
}
fn default_thinking_levels() -> Vec<ThinkingLevel> {
    vec![
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Xhigh,
        ThinkingLevel::Max,
    ]
}

fn effective_thinking_levels(model: &ModelDocument) -> Vec<ThinkingLevel> {
    if !model.reasoning {
        return Vec::new();
    }
    model
        .thinking_levels
        .clone()
        .unwrap_or_else(default_thinking_levels)
}

#[derive(Debug, Clone)]
pub(super) struct ModelSelector<'a> {
    pub provider_id: &'a str,
    pub model_id: &'a str,
    pub level: Option<ThinkingLevel>,
}

impl<'a> ModelSelector<'a> {
    pub fn parse(value: &'a str) -> Result<Self, CoreError> {
        let (path, level) = if let Some((path, raw_level)) = value.rsplit_once(':') {
            (path, Some(raw_level.parse::<ThinkingLevel>()?))
        } else {
            (value, None)
        };
        let (provider_id, model_id) = path.split_once('/').ok_or_else(|| {
            CoreError::Config(t!("core.err.model_fmt_bad", value = value).into_owned())
        })?;
        if provider_id.is_empty() || model_id.is_empty() {
            return Err(CoreError::Config(
                t!("core.err.model_fmt_incomplete", value = value).into_owned(),
            ));
        }
        Ok(Self {
            provider_id,
            model_id,
            level,
        })
    }
}

pub(super) fn resolve_catalog(
    providers: &BTreeMap<String, ProviderDocument>,
    route: &moc_network::Route,
) -> Result<BTreeMap<String, ResolvedProvider>, CoreError> {
    providers
        .iter()
        .map(|(id, document)| {
            Ok((
                id.clone(),
                ResolvedProvider::from_document(id, document.clone(), route)?,
            ))
        })
        .collect()
}

pub(super) fn resolve_one(
    providers: &BTreeMap<String, ResolvedProvider>,
    selector: &str,
    fallback_level: Option<ThinkingLevel>,
) -> Result<ResolvedModel, CoreError> {
    // 优先匹配已配置的裸模型 ID，避免含冒号的模型名（如 `ollama/qwen3:8b`）在省略 `:off` 时被误拆成非法思考等级。
    let (provider_id, model_id, explicit_level) = if let Some((provider_id, model_id)) =
        selector.split_once('/')
        && !provider_id.is_empty()
        && !model_id.is_empty()
        && providers
            .get(provider_id)
            .is_some_and(|provider| provider.models.contains_key(model_id))
    {
        (provider_id, model_id, None)
    } else {
        let parsed = ModelSelector::parse(selector)?;
        (parsed.provider_id, parsed.model_id, parsed.level)
    };
    let provider = providers.get(provider_id).ok_or_else(|| {
        CoreError::Config(
            t!(
                "core.err.model_unknown_provider",
                selector = selector,
                provider = provider_id
            )
            .into_owned(),
        )
    })?;
    if !provider.enabled {
        return Err(CoreError::Config(
            t!(
                "core.err.provider_disabled",
                selector = selector,
                provider = provider_id
            )
            .into_owned(),
        ));
    }
    let model = provider.models.get(model_id).ok_or_else(|| {
        CoreError::Config(
            t!(
                "core.err.model_unknown_model",
                selector = selector,
                model = model_id
            )
            .into_owned(),
        )
    })?;
    if !model.enabled {
        return Err(CoreError::Config(
            t!(
                "core.err.model_disabled",
                selector = selector,
                model = model_id
            )
            .into_owned(),
        ));
    }
    if model.image_gen {
        return Err(CoreError::Config(
            t!("core.err.model_is_image_gen", selector = selector).into_owned(),
        ));
    }
    let resolved = provider.resolve_model(
        provider_id,
        model_id,
        model,
        explicit_level.or(fallback_level),
    );
    if (model.reasoning || resolved.thinking_level == ThinkingLevel::Persistent)
        && resolved.thinking_level != ThinkingLevel::Off
        && !resolved.thinking_levels.contains(&resolved.thinking_level)
    {
        return Err(CoreError::Config(
            t!(
                "core.err.model_unsupported_level",
                selector = selector,
                level = resolved.thinking_level.as_str()
            )
            .into_owned(),
        ));
    }
    Ok(resolved)
}

/// 解析仅用于 Image Playground 的图片生成模型（格式 `provider/model`）。
pub(super) fn resolve_image_one(
    providers: &BTreeMap<String, ResolvedProvider>,
    selector: &str,
) -> Result<ResolvedModel, CoreError> {
    let (provider_id, model_id) = selector.split_once('/').ok_or_else(|| {
        CoreError::Config(t!("core.err.model_fmt_bad", value = selector).into_owned())
    })?;
    if provider_id.is_empty() || model_id.is_empty() {
        return Err(CoreError::Config(
            t!("core.err.model_fmt_incomplete", value = selector).into_owned(),
        ));
    }
    let provider = providers.get(provider_id).ok_or_else(|| {
        CoreError::Config(
            t!(
                "core.err.image_model_unknown_provider",
                selector = selector,
                provider = provider_id
            )
            .into_owned(),
        )
    })?;
    if !provider.enabled {
        return Err(CoreError::Config(
            t!(
                "core.err.provider_disabled",
                selector = selector,
                provider = provider_id
            )
            .into_owned(),
        ));
    }
    let model = provider.models.get(model_id).ok_or_else(|| {
        CoreError::Config(
            t!(
                "core.err.image_model_unknown_model",
                selector = selector,
                model = model_id
            )
            .into_owned(),
        )
    })?;
    if !model.enabled {
        return Err(CoreError::Config(
            t!(
                "core.err.model_disabled",
                selector = selector,
                model = model_id
            )
            .into_owned(),
        ));
    }
    if !model.image_gen {
        return Err(CoreError::Config(
            t!("core.err.image_model_not_flagged", selector = selector).into_owned(),
        ));
    }
    Ok(provider.resolve_model(provider_id, model_id, model, None))
}

/// 解析一个可能带 Fusion 语法的 selector：普通写法直接走 [`resolve_one`]；
/// `fusion` 别名展开 `[models.fusion]`，`fusion:<lead>+<sidekick>` 显式组合两侧
/// 各自按普通 selector 解析（嵌套 Fusion 会被明确拒绝）。
pub(super) fn resolve_selector(
    providers: &BTreeMap<String, ResolvedProvider>,
    fusion: &FusionDefaults,
    selector: &str,
) -> Result<ResolvedModel, CoreError> {
    if selector == FUSION_ALIAS {
        if fusion.lead.is_empty() || fusion.sidekick.is_empty() {
            return Err(CoreError::Config(
                t!("core.err.fusion_not_configured").into_owned(),
            ));
        }
        return resolve_fusion(providers, &fusion.lead, &fusion.sidekick);
    }
    if let Some(rest) = selector.strip_prefix(FUSION_PREFIX) {
        let Some((lead, sidekick)) = rest.split_once('+') else {
            return Err(CoreError::Config(
                t!("core.err.fusion_fmt_bad", selector = selector).into_owned(),
            ));
        };
        return resolve_fusion(providers, lead, sidekick);
    }
    resolve_one(providers, selector, None)
}

/// 组装 Fusion 组合：返回 lead 的 `ResolvedModel`，`selector` 改写为规范
/// `fusion:lead+sidekick` 形式，`fusion` 字段携带两侧规范 selector。
fn resolve_fusion(
    providers: &BTreeMap<String, ResolvedProvider>,
    lead_selector: &str,
    sidekick_selector: &str,
) -> Result<ResolvedModel, CoreError> {
    for side in [lead_selector, sidekick_selector] {
        if is_fusion_selector(side) {
            return Err(CoreError::Config(
                t!("core.err.fusion_no_nesting", side = side).into_owned(),
            ));
        }
    }
    let mut lead = resolve_one(providers, lead_selector, None)?;
    let sidekick = resolve_one(providers, sidekick_selector, None)?;
    let fusion = FusionModels {
        lead: lead.selector.clone(),
        sidekick: sidekick.selector.clone(),
    };
    lead.selector = format!("{FUSION_PREFIX}{}+{}", fusion.lead, fusion.sidekick);
    lead.display_name = "Fusion".into();
    lead.fusion = Some(fusion);
    Ok(lead)
}

pub(super) fn all_models(providers: &BTreeMap<String, ResolvedProvider>) -> Vec<ResolvedModel> {
    let mut result = Vec::new();
    for (provider_id, provider) in providers {
        if !provider.enabled {
            continue;
        }
        for (model_id, model) in &provider.models {
            if model.enabled && !model.image_gen {
                result.push(provider.resolve_model(provider_id, model_id, model, None));
            }
        }
    }
    result
}

pub(super) fn all_image_models(
    providers: &BTreeMap<String, ResolvedProvider>,
) -> Vec<ResolvedModel> {
    let mut result = Vec::new();
    for (provider_id, provider) in providers {
        if !provider.enabled {
            continue;
        }
        for (model_id, model) in &provider.models {
            if model.enabled && model.image_gen {
                result.push(provider.resolve_model(provider_id, model_id, model, None));
            }
        }
    }
    result
}

fn shell_command(command: &str, route: &moc_network::Route) -> Result<Command, CoreError> {
    let shell = crate::shell::detect()
        .ok_or_else(|| CoreError::Config(t!("core.err.no_shell_keys").into_owned()))?;
    let mut process = Command::new(&shell.program);
    route.apply(&mut process);
    crate::shell::apply_arguments(&mut process, shell, command);
    Ok(process)
}

/// 解析密钥描述：空 → None；`env:NAME` → 环境变量；`!command` → 命令输出；否则字面量。
///
/// `label` 用于错误信息（如 `providers.p.api_key`），从不携带密钥值。
fn resolve_secret(
    label: &str,
    spec: &str,
    route: &moc_network::Route,
) -> Result<Option<String>, CoreError> {
    if spec.is_empty() {
        return Ok(None);
    }
    let value = if let Some(name) = spec.strip_prefix("env:") {
        std::env::var(name).map_err(|_| {
            CoreError::Config(t!("core.err.env_missing", label = label, name = name).into_owned())
        })?
    } else if let Some(command) = spec.strip_prefix('!') {
        let output = shell_command(command, route)?.output().map_err(|error| {
            CoreError::Config(t!("core.err.cmd_start", label = label, error = error).into_owned())
        })?;
        if !output.status.success() {
            return Err(CoreError::Config(
                t!("core.err.cmd_status", label = label, status = output.status).into_owned(),
            ));
        }
        String::from_utf8(output.stdout).map_err(|error| {
            CoreError::Config(
                t!("core.err.cmd_not_utf8", label = label, error = error).into_owned(),
            )
        })?
    } else {
        spec.to_owned()
    };
    let value = value.trim().to_owned();
    if value.is_empty() {
        return Err(CoreError::Config(
            t!("core.err.parse_empty", label = label).into_owned(),
        ));
    }
    Ok(Some(value))
}

pub(super) fn validate_models(
    catalog: &ModelCatalog,
    providers: &BTreeMap<String, ResolvedProvider>,
) -> Result<(), CoreError> {
    // `[models.fusion]` 逐字段编辑：/config 先配一侧再配另一侧，所以只配一侧
    // 算「未配置」而不是错误；每个非空侧本身必须可解析。
    if catalog.fusion.lead.contains('+') {
        return Err(CoreError::Config(
            t!("core.err.fusion_lead_plus").into_owned(),
        ));
    }
    for (label, selector) in [
        ("models.fusion.lead", catalog.fusion.lead.as_str()),
        ("models.fusion.sidekick", catalog.fusion.sidekick.as_str()),
    ] {
        if !selector.is_empty() {
            resolve_one(providers, selector, None).map_err(|error| {
                CoreError::Config(
                    t!(
                        "core.err.label_unparsable",
                        label = label,
                        detail = error.detail()
                    )
                    .into_owned(),
                )
            })?;
        }
    }
    if !matches!(catalog.roles.explore.as_str(), ROLE_INHERIT | "none") {
        resolve_selector(providers, &catalog.fusion, &catalog.roles.explore).map_err(|error| {
            CoreError::Config(
                t!("core.err.explore_agent_unparsable", detail = error.detail()).into_owned(),
            )
        })?;
    }
    if !matches!(catalog.roles.title.as_str(), ROLE_INHERIT | ROLE_LOCAL) {
        resolve_selector(providers, &catalog.fusion, &catalog.roles.title).map_err(|error| {
            CoreError::Config(
                t!("core.err.title_model_unparsable", detail = error.detail()).into_owned(),
            )
        })?;
    }
    if !matches!(catalog.roles.browser.as_str(), ROLE_INHERIT | ROLE_NONE) {
        resolve_selector(providers, &catalog.fusion, &catalog.roles.browser).map_err(|error| {
            CoreError::Config(
                t!("core.err.browser_agent_unparsable", detail = error.detail()).into_owned(),
            )
        })?;
    }
    if catalog.roles.plan_reviewer != ROLE_INHERIT {
        resolve_one(providers, &catalog.roles.plan_reviewer, None).map_err(|error| {
            CoreError::Config(format!("models.roles.plan_reviewer: {}", error.detail()))
        })?;
    }
    if catalog.roles.image_gen != ROLE_NONE {
        resolve_image_one(providers, &catalog.roles.image_gen).map_err(|error| {
            CoreError::Config(
                t!("core.err.image_gen_model_unparsable", detail = error.detail()).into_owned(),
            )
        })?;
    }
    Ok(())
}

/// 解析会话标题生成模型：`local` 返回 `None`；`inherit` 继承主会话模型（Fusion 取 lead）
/// 并强制关闭思考；显式模型未带 `:level` 时同样关闭思考，显式带 `:level` 时尊重该等级。
pub(super) fn resolve_title_model(
    providers: &BTreeMap<String, ResolvedProvider>,
    fusion: &FusionDefaults,
    role: &str,
    session_selector: &str,
) -> Result<Option<ResolvedModel>, CoreError> {
    if role == ROLE_LOCAL {
        return Ok(None);
    }
    if role == ROLE_INHERIT {
        let base = resolve_selector(providers, fusion, session_selector)?;
        return resolve_one(providers, &base.id, Some(ThinkingLevel::Off)).map(Some);
    }
    if is_fusion_selector(role) {
        let base = resolve_selector(providers, fusion, role)?;
        return resolve_one(providers, &base.id, Some(ThinkingLevel::Off)).map(Some);
    }
    resolve_one(providers, role, Some(ThinkingLevel::Off)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_retry_overrides_keep_core_defaults_and_reject_unknown_keys() {
        for source in ["", "retry = { jitter = false }"] {
            let provider: ProviderDocument = toml::from_str(source).unwrap();
            assert_eq!(provider.retry.max_attempts, 10);
            assert_eq!(provider.retry.initial_backoff_secs, 0.5);
            assert_eq!(provider.retry.max_backoff_secs, 300.0);
        }
        let provider: ProviderDocument = toml::from_str("retry = { max_attempts = 2 }").unwrap();
        assert!(provider.retry.delay(1, None).is_some());
        assert!(provider.retry.delay(2, None).is_none());
        assert!(toml::from_str::<ProviderDocument>("retry = { max_attempt = 2 }").is_err());
    }

    #[test]
    fn selector_preserves_slashes_inside_model_ids_and_parses_level() {
        let selector = ModelSelector::parse("cpa-cx/ag/gpt-5.6-sol:xhigh").expect("selector 合法");
        assert_eq!(selector.provider_id, "cpa-cx");
        assert_eq!(selector.model_id, "ag/gpt-5.6-sol");
        assert_eq!(selector.level, Some(ThinkingLevel::Xhigh));
        let custom = ModelSelector::parse("provider/model:ultra-2").expect("自定义等级合法");
        assert_eq!(custom.level, Some(ThinkingLevel::Custom("ultra-2".into())));
        assert_eq!(
            custom.level.and_then(|level| level.effort()),
            Some(moc_llm::Effort::Custom("ultra-2".into()))
        );
        assert!(ModelSelector::parse("provider/model:Ultra").is_err());
        assert!(ModelSelector::parse("provider/model:").is_err());
    }

    #[test]
    fn persistent_requires_responses_and_respects_explicit_levels() {
        let provider = |api| ProviderDocument {
            api: Some(api),
            base_url: "https://example.invalid/v1".into(),
            models: BTreeMap::from([
                ("m".into(), ModelDocument::default()),
                ("gpt-6.3-astra".into(), ModelDocument::default()),
                (
                    "limited".into(),
                    ModelDocument {
                        thinking_levels: Some(vec![ThinkingLevel::High]),
                        ..Default::default()
                    },
                ),
                (
                    "disabled".into(),
                    ModelDocument {
                        reasoning: false,
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        };
        let mut providers = BTreeMap::from([
            ("r".into(), provider(ProviderApi::OpenaiResponses)),
            ("c".into(), provider(ProviderApi::OpenaiChat)),
        ]);
        providers.get_mut("r").unwrap().models.insert(
            "alias".into(),
            ModelDocument {
                thinking_levels: Some(vec![ThinkingLevel::Low, ThinkingLevel::Persistent]),
                ..Default::default()
            },
        );
        let catalog = resolve_catalog(&providers, &Default::default()).unwrap();
        let plain = resolve_one(&catalog, "r/alias", None).unwrap();
        assert_eq!(plain.thinking_level, ThinkingLevel::Low);
        assert_eq!(
            plain.llm.wire.persistent_protocol,
            moc_llm::PersistentProtocol::Codex
        );
        let selected = resolve_one(&catalog, "r/alias:persistent", None).unwrap();
        assert_eq!(
            selected.thinking_level.effort(),
            Some(moc_llm::Effort::Persistent)
        );
        for id in [
            "c/m",
            "c/gpt-6.3-astra",
            "r/m",
            "r/gpt-6.3-astra",
            "r/limited",
            "r/disabled",
        ] {
            assert!(
                !resolve_one(&catalog, id, None)
                    .unwrap()
                    .thinking_levels
                    .contains(&ThinkingLevel::Persistent)
            );
            assert!(resolve_one(&catalog, &format!("{id}:persistent"), None).is_err());
        }
        providers
            .get_mut("c")
            .unwrap()
            .models
            .get_mut("m")
            .unwrap()
            .thinking_levels = Some(vec![ThinkingLevel::Persistent]);
        assert!(resolve_catalog(&providers, &Default::default()).is_err());
    }

    #[test]
    fn request_selector_maps_canonical_fusion_to_the_lead() {
        // 规范形 → lead 段（含等级后缀），普通 selector 与别名原样。
        assert_eq!(request_selector("fusion:p/a+p/b"), "p/a");
        assert_eq!(request_selector("fusion:p/a:high+p/b"), "p/a:high");
        assert_eq!(request_selector("fusion:p/a"), "p/a");
        assert_eq!(request_selector("p/a"), "p/a");
        assert_eq!(request_selector("fusion"), "fusion");
    }

    #[test]
    fn image_gen_models_are_isolated_from_agent_models() {
        let mut models = BTreeMap::new();
        models.insert("chat-1".to_owned(), ModelDocument::default());
        models.insert(
            "img-1".to_owned(),
            ModelDocument {
                image_gen: true,
                ..Default::default()
            },
        );
        let provider = ProviderDocument {
            api: Some(ProviderApi::OpenaiChat),
            base_url: "https://example.com/v1".into(),
            models,
            ..Default::default()
        };
        let mut map = BTreeMap::new();
        map.insert("p".to_owned(), provider);
        let catalog = resolve_catalog(&map, &Default::default()).expect("解析目录");

        let agent_ids: Vec<_> = all_models(&catalog).into_iter().map(|m| m.id).collect();
        let image_ids: Vec<_> = all_image_models(&catalog)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(agent_ids, vec!["p/chat-1"]);
        assert_eq!(image_ids, vec!["p/img-1"]);
        assert!(resolve_one(&catalog, "p/img-1", None).is_err());
        assert!(resolve_image_one(&catalog, "p/chat-1").is_err());
        assert!(resolve_image_one(&catalog, "p/img-1").is_ok());
    }

    #[test]
    fn disabled_provider_and_model_are_excluded_and_skip_secret_resolution() {
        let mut active_models = BTreeMap::new();
        active_models.insert("enabled-m".to_owned(), ModelDocument::default());
        active_models.insert(
            "disabled-m".to_owned(),
            ModelDocument {
                enabled: false,
                ..Default::default()
            },
        );
        let active_provider = ProviderDocument {
            api: Some(ProviderApi::OpenaiChat),
            base_url: "https://example.com/v1".into(),
            models: active_models,
            ..Default::default()
        };

        let mut disabled_models = BTreeMap::new();
        disabled_models.insert("ghost".to_owned(), ModelDocument::default());
        let disabled_provider = ProviderDocument {
            enabled: false,
            api: Some(ProviderApi::OpenaiChat),
            base_url: "https://disabled.example/v1".into(),
            api_key: "env:MOC_DEFINITELY_UNSET_TEST_KEY_999".into(),
            models: disabled_models,
            ..Default::default()
        };

        let mut map = BTreeMap::new();
        map.insert("active".to_owned(), active_provider);
        map.insert("paused".to_owned(), disabled_provider);

        let catalog = resolve_catalog(&map, &Default::default())
            .expect("停用的供应商不应因缺失环境变量而阻止加载");
        let agent_ids: Vec<_> = all_models(&catalog).into_iter().map(|m| m.id).collect();
        assert_eq!(agent_ids, vec!["active/enabled-m"]);
        assert!(resolve_one(&catalog, "active/enabled-m", None).is_ok());
        assert!(resolve_one(&catalog, "active/disabled-m", None).is_err());
        assert!(resolve_one(&catalog, "paused/ghost", None).is_err());
    }
}
