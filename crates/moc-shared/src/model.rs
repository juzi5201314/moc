//! 模型选择器与思考等级的轻量公共定义。

use moc_i18n::t;
use moc_llm::Effort;
use serde::Deserialize;

/// Fusion 组合选择器的规范前缀。
pub const FUSION_PREFIX: &str = "fusion:";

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
    type Err = crate::error::CoreError;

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
            _ => Err(crate::error::CoreError::Config(
                t!("core.err.thinking_level_invalid", value = value).into_owned(),
            )),
        }
    }
}

impl TryFrom<String> for ThinkingLevel {
    type Error = crate::error::CoreError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}
