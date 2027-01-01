//! 模型选择器与思考等级的轻量公共定义。

use moc_i18n::t;
use moc_llm_types::Effort;
use moc_protocol::methods::{
    ModelInfo, ModelPricing, ModelUsageSummary, SessionUsageResult, UsageSource,
};
use serde::Deserialize;

/// Fusion 组合选择器的规范前缀。
pub const FUSION_PREFIX: &str = "fusion:";

/// 可互相引用的对话角色。生图、Fusion 配对和布尔开关不属于这个集合。
pub const CHAT_ROLES: [(&str, &str); 7] = [
    ("explore", "role:explore"),
    ("browser", "role:browser"),
    ("title", "role:title"),
    ("plan_reviewer", "role:plan_reviewer"),
    ("boost_worker", "role:boost_worker"),
    ("boost_improver", "role:boost_improver"),
    ("approval", "role:approval"),
];

/// 只沿候选引用往下走，不读取来源角色的旧值。配置校验和选择器使用同一条规则。
pub fn resolve_role_reference<'a>(
    source: &str,
    reference: &'a str,
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Result<&'a str, String> {
    // 每个角色至多进入一次，另留一个位置给蜂群等集合外的来源。
    let mut path = [source; CHAT_ROLES.len() + 1];
    let mut len = 1;
    let mut selector = reference;
    let invalid = || {
        t!(
            "core.config.invalid_role_reference",
            source = source,
            role = reference
        )
        .into_owned()
    };
    while selector.starts_with("role:") && !selector.contains('/') {
        let (key, _) = CHAT_ROLES
            .iter()
            .find(|(_, value)| *value == selector)
            .ok_or_else(invalid)?;
        if path[..len].contains(key) {
            let chain = format!("{} -> {key}", path[..len].join(" -> "));
            return Err(t!("core.config.role_cycle", chain = chain).into_owned());
        }
        debug_assert!(len < path.len());
        path[len] = key;
        len += 1;
        selector = lookup(key).ok_or_else(invalid)?;
    }
    if matches!(selector, "none" | "local" | "fusion")
        || selector.starts_with(FUSION_PREFIX)
        || (source == "approval" && selector == "inherit")
    {
        return Err(invalid());
    }
    Ok(selector)
}

/// 日常对话只显示组合名；配置和用量明细继续使用完整选择器。
pub fn conversation_label(selector: &str) -> &str {
    if selector.starts_with(FUSION_PREFIX) {
        "Fusion"
    } else {
        selector
    }
}

/// 对话视图中的投影项用独立命名空间；它们不属于当前生成，不能作为主日志回退点。
/// Web 的 transcript-model 同样用此前缀识别并行工具。
const PROJECTED: &str = "work/";

pub fn projected_id(scope: &str, id: &str) -> String {
    format!("{PROJECTED}{scope}/{id}")
}

pub fn is_projected_id(id: &str) -> bool {
    id.starts_with(PROJECTED)
}

/// 先匹配完整 ID，再去掉思考等级；模型名本身可以包含冒号。
pub fn selected_model<'a>(models: &'a [ModelInfo], selector: &str) -> Option<&'a ModelInfo> {
    let base = selector.rsplit_once(':').map(|(id, _)| id);
    models
        .iter()
        .filter(|model| model.id == selector || Some(model.id.as_str()) == base)
        .max_by_key(|model| model.id.len())
}

/// 输入统计已包含缓存读取和写入；两者从普通输入中扣除后分别按每百万 token 计费。
pub fn model_cost(
    pricing: &ModelPricing,
    input: u64,
    cached: u64,
    written: u64,
    output: u64,
) -> f64 {
    let regular = input.saturating_sub(cached).saturating_sub(written);
    (regular as f64 * pricing.input
        + cached as f64 * pricing.cache_read.unwrap_or(pricing.input)
        + written as f64 * pricing.cache_write.unwrap_or(pricing.input)
        + output as f64 * pricing.output)
        / 1e6
}

// 聊天选择器的供应商不能为空，故前导斜杠与所有合法选择器不相交。
const DECISION_USAGE: &str = "/decision/";

pub fn decision_usage_key(id: &str) -> String {
    format!("{DECISION_USAGE}{id}")
}

pub fn decision_usage_model(key: &str) -> Option<&str> {
    key.strip_prefix(DECISION_USAGE)
}

pub fn decision_usage_label(key: &str) -> Option<String> {
    decision_usage_model(key).map(|id| format!("Decision · {id}"))
}

pub fn usage_cost(models: &[ModelInfo], row: &ModelUsageSummary) -> Option<f64> {
    if row.calls == 0 || decision_usage_model(&row.model).is_some() {
        return None;
    }
    let pricing = row
        .pricing
        .as_ref()
        .or_else(|| selected_model(models, &row.model)?.pricing.as_ref())?;
    Some(model_cost(
        pricing,
        row.input_tokens,
        row.cached_input_tokens.unwrap_or(0),
        row.cache_creation_input_tokens.unwrap_or(0),
        row.output_tokens,
    ))
}

/// 格式化美元估算金额；未知返回 `—`，小于一美分非零值显示 `<$0.01`。
pub fn format_cost(value: Option<f64>) -> String {
    match value {
        None => "—".to_owned(),
        Some(v) if v > 0.0 && v < 0.01 => "<$0.01".to_owned(),
        Some(v) => format!("${v:.2}"),
    }
}

/// 计算整场会话（或按来源筛选）的估算总费用；无实际调用或有调用的模型缺少单价时返回 `None`。
pub fn session_cost(
    models: &[ModelInfo],
    usage: &SessionUsageResult,
    source: Option<UsageSource>,
) -> Option<f64> {
    let mut has_row = false;
    let mut total = 0.0;
    for row in &usage.models {
        if source.is_some_and(|want| row.source != want) || row.calls == 0 {
            continue;
        }
        has_row = true;
        total += usage_cost(models, row)?;
    }
    has_row.then_some(total)
}

/// 仅对有搭档调用的会话展示两侧估算。按来源合计，换模型不丢历史、同模型不合并；
/// 普通子代理不归给任一侧。任一侧的价格不完整就不显示该侧的部分金额。
pub fn fusion_cost_line(models: &[ModelInfo], usage: &SessionUsageResult) -> Option<String> {
    if !usage
        .models
        .iter()
        .any(|row| row.source == UsageSource::Sidekick && row.calls > 0)
    {
        return None;
    }
    Some(format!(
        "Lead ≈ {} · Sidekick ≈ {}",
        format_cost(session_cost(models, usage, Some(UsageSource::Session))),
        format_cost(session_cost(models, usage, Some(UsageSource::Sidekick))),
    ))
}

/// `[plugins]` 下由宿主占用的键；插件名不得与这些键冲突。
pub const HOST_PLUGIN_KEYS: &[&str] = &[
    "enabled",
    "user",
    "project",
    "dirs",
    "disable",
    "max_plugins",
    "memory_limit_bytes",
    "load_timeout_ms",
    "call_timeout_ms",
    "max_prompt_chars",
];

/// 判断一个动态键是否可作为插件名。
pub fn is_plugin_key(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.bytes().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == b'-'
        })
        && !HOST_PLUGIN_KEYS.contains(&name)
}

/// 思考等级。内置等级之外允许自定义名（如 `ultra`），原样作为推理强度发送；
/// 自定义名是否可用由模型的 `thinking_levels` 声明决定。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum ThinkingLevel {
    Off,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Persistent,
    /// 自定义等级名；经 [`str::parse`] 构造时已校验字符集且不与内置名重复。
    Custom(String),
}

impl ThinkingLevel {
    /// 未配置思考等级时的候选，首项为默认等级。
    pub const DEFAULTS: &[Self] = &[
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
        Self::Off,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Persistent => "persistent",
            Self::Custom(name) => name,
        }
    }

    pub fn effort(&self) -> Option<Effort> {
        Some(match self {
            Self::Off => Effort::None,
            Self::Low => Effort::Low,
            Self::Medium => Effort::Medium,
            Self::High => Effort::High,
            Self::Xhigh => Effort::XHigh,
            Self::Max => Effort::Max,
            Self::Persistent => Effort::Persistent,
            Self::Custom(name) => Effort::from(name.clone()),
        })
    }
}

impl std::str::FromStr for ThinkingLevel {
    type Err = crate::error::SharedError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "off" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            "persistent" => Ok(Self::Persistent),
            // 自定义名会出现在 `供应商/模型:等级` 写法与请求体里：只收小写 ASCII 标识符，
            // 避免与分隔符冲突，也避免大小写变体被当成不同等级。
            _ if !value.is_empty()
                && value.len() <= 32
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
                }) =>
            {
                Ok(Self::Custom(value.to_owned()))
            }
            _ => Err(crate::error::SharedError::Config(
                t!("core.err.thinking_level_invalid", value = value).into_owned(),
            )),
        }
    }
}

impl TryFrom<String> for ThinkingLevel {
    type Error = crate::error::SharedError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}
