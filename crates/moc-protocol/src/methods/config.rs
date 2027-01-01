//! `config/get`：前端开屏所需的只读配置。
//!
//! 配置本身只读：前端把可选集合拉下来，切换会话模型走
//! [`super::session::SessionSetModel`]。`config/get` 是唯一在 `initialize` 之后、
//! 任何会话之前就允许调用的方法。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::features::FeatureStates;
use crate::method::{ClientRequest, Method};

/// `config/get`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigGet;

impl Method for ConfigGet {
    const NAME: &'static str = "config/get";
    type Params = ConfigGetParams;
    type Result = ConfigGetResult;
    crate::method::json_codec!();
}

impl ClientRequest for ConfigGet {}

/// `config/get` 的参数：空对象。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ConfigGetParams {}

/// 仅检查主机已配置的 Shell，不接受客户端传入的可执行文件或命令。
#[derive(Debug, Clone, Copy)]
pub struct ShellCheck;

impl Method for ShellCheck {
    const NAME: &'static str = "config/check_shell";
    type Params = ShellCheckParams;
    type Result = ShellCheckResult;
    crate::method::json_codec!();
}

impl ClientRequest for ShellCheck {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ShellCheckParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::SessionPermission>,
    /// 只有准备展示提示的交互前端才领取一次提醒。
    #[serde(default)]
    pub notify: bool,
    /// 用户主动复检时跳过内存与磁盘缓存。
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShellCheckStatus {
    Ready,
    IncompatibleMsys,
    Incompatible,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShellReport {
    pub shell: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    pub status: ShellCheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub show_prompt: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShellCheckResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ShellReport>,
}

/// `config/get` 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ConfigGetResult {
    /// 可用模型。
    pub models: Vec<ModelInfo>,
    /// 最近主动选择且在当前配置可用的完整模型 selector；供新会话使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// 最近主动选择且在当前配置可用的完整 selector，新到旧，至多 `[models] recent` 条；
    /// 同一模型只保留最近一次的思考等级，Fusion 组合整体算一条。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_models: Vec<String>,
    /// 固定的可用裸模型 ID，按固定时间倒序，不占最近使用名额。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_models: Vec<String>,
    /// 排除固定项后补足名额的最近使用列表；支持固定分组的前端使用此字段。
    /// `None` 表示旧服务端尚未提供，空数组表示没有未固定的最近模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpinned_recent_models: Option<Vec<String>>,
    /// 按模型 ID 记忆的最近一次主动选择的思考等级；仅包含当前配置可用且受该模型支持的等级，
    /// 不受 `[models] recent` 条数截断影响。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_levels: BTreeMap<String, String>,
    /// 可用 agent。
    pub agents: Vec<AgentProfile>,
    /// 默认 agent ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    /// core 的当前工作目录（`session/new` 不带 `cwd` 时用它）。
    pub cwd: String,
    /// 内置默认工作区路径（用户主目录下的 `MocProject`）；缺少主目录时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workspace: Option<String>,
    /// `[models.fusion]` 配置的组合；两侧都配置时才有值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fusion: Option<FusionPair>,
    /// 特性开关快照（`[features]` 覆盖合成后的有效状态）；旧报文没有时按注册表默认。
    #[serde(default)]
    pub features: FeatureStates,
    /// 顶层 `language` 配置原始值（`""`/`auto`/`zh`/`en`）；`auto` 的解析由前端自己定
    /// （Web 按 navigator.language，TUI 按进程环境）。旧报文没有时按 `auto` 处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Fusion 组合的两侧模型，均为规范 `供应商/模型:等级` selector。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FusionPair {
    /// 主导模型：规划、调查、评审与对话。
    pub lead: String,
    /// 执行模型：实现、构建与测试。
    pub sidekick: String,
}

/// 模型接受的输入模态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelInput {
    /// 文本消息。
    Text,
    /// 图片输入。
    Image,
    /// 原生音频输入。
    Audio,
    /// 原生视频输入。
    Video,
}

/// 一个可用模型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModelInfo {
    /// 模型 ID，`session/new` 的 `model` 用它。
    pub id: String,
    /// 展示名。
    pub display_name: String,
    /// 模型允许选择的思考等级；`None` 表示前端使用默认集合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_levels: Option<Vec<String>>,
    /// 上下文窗口 token 数；`None` 表示未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// 单次输出上限；`None` 表示未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// 每百万 token 定价（美元）；`None` 表示未配置且未能自动匹配，前端应隐藏费用段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// 模型定价来源（手动配置或在线自动匹配）；未定价时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_origin: Option<PricingOrigin>,
    /// 在线价格源匹配到的基准单价（仅在存在手动覆写且同时命中在线目录时下发，供设置页回显与单项覆写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pricing: Option<ModelPricing>,
    /// `auto_pricing` 对应的在线来源信息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pricing_origin: Option<PricingOrigin>,
    /// 模型接受的输入模态；空表示未声明（按纯文本处理）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<ModelInput>,
    /// 是否支持 Fast Mode（模型配置 `fast_mode = true`）；前端只在支持时展示开关。
    #[serde(default)]
    pub fast_mode: bool,
}

/// 模型定价来源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PricingOrigin {
    /// 用户在配置文件中手动指定的单价。
    Manual,
    /// 从在线价格源自动匹配得到的单价。
    Auto {
        /// 命中的价格源标识（如 `models.dev`、`litellm`、`openrouter` 或自定义 URL）。
        source: String,
        /// 在该源中匹配到的模型标识。
        matched_id: String,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    PricingOrigin,
    tag = "kind",
    deny_unknown = true,
    variants = [
        "manual" => Manual,
        "auto" => Auto { source: req, matched_id: req },
    ]
);

/// 每百万 token 定价（美元）。
///
/// `input` / `output` 必填；缓存两项选填，未配置时前端可按全价估算或跳过。
/// 注意 moc-llm 的 `Usage::input_tokens` 已折入缓存命中部分，费用应按
/// `input - cached` 计非命中输入、`cached` 按 `cache_read` 单价计。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModelPricing {
    /// 非缓存输入，每百万 token。
    pub input: f64,
    /// 输出，每百万 token。
    pub output: f64,
    /// 缓存命中输入，每百万 token；`None` 表示未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// 缓存写入输入，每百万 token；`None` 表示未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

/// 一个可用 agent。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    /// agent ID。
    pub id: String,
    /// 展示名。
    pub display_name: String,
    /// 描述；`None` 表示未配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shapes() {
        assert_eq!(<ConfigGet as Method>::NAME, "config/get");
        let result = ConfigGetResult {
            models: vec![ModelInfo {
                id: "deepseek-flash".into(),
                display_name: "DeepSeek Flash".into(),
                thinking_levels: None,
                context_window: Some(128_000),
                max_output_tokens: None,
                pricing: Some(ModelPricing {
                    input: 0.27,
                    output: 1.1,
                    cache_read: Some(0.07),
                    cache_write: None,
                }),
                pricing_origin: Some(PricingOrigin::Manual),
                auto_pricing: None,
                auto_pricing_origin: None,
                inputs: vec![ModelInput::Text, ModelInput::Image],
                fast_mode: true,
            }],
            default_model: Some("deepseek-flash".into()),
            recent_models: vec!["deepseek-flash:max".into()],
            pinned_models: vec!["deepseek-flash".into()],
            unpinned_recent_models: Some(Vec::new()),
            model_levels: BTreeMap::from([("deepseek-flash".into(), "max".into())]),
            agents: vec![AgentProfile {
                id: "build".into(),
                display_name: "Build".into(),
                description: None,
            }],
            default_agent: Some("build".into()),
            cwd: "/home/soeur/project/moc".into(),
            default_workspace: Some("/home/soeur/MocProject".into()),
            fusion: Some(FusionPair {
                lead: "deepseek-flash:max".into(),
                sidekick: "deepseek-flash:off".into(),
            }),
            features: FeatureStates::defaults(),
            language: Some("zh".into()),
        };
        assert_eq!(
            serde_json::to_value(&result).expect("可序列化"),
            json!({
                "models": [{ "id": "deepseek-flash", "display_name": "DeepSeek Flash", "context_window": 128000, "pricing": { "input": 0.27, "output": 1.1, "cache_read": 0.07 }, "pricing_origin": { "kind": "manual" }, "inputs": ["text", "image"], "fast_mode": true }],
                "default_model": "deepseek-flash",
                "recent_models": ["deepseek-flash:max"],
                "pinned_models": ["deepseek-flash"],
                "unpinned_recent_models": [],
                "model_levels": {"deepseek-flash": "max"},
                "agents": [{ "id": "build", "display_name": "Build" }],
                "default_agent": "build",
                "cwd": "/home/soeur/project/moc",
                "default_workspace": "/home/soeur/MocProject",
                "fusion": {"lead": "deepseek-flash:max", "sidekick": "deepseek-flash:off"},
                "features": {"clm": true, "ptc": true, "plugins": true, "mcp": true, "skills": true, "web_fetch": true, "browser": true, "report": false},
                "language": "zh"
            })
        );
        let round_trip: ConfigGetResult =
            serde_json::from_value(serde_json::to_value(&result).expect("可序列化"))
                .expect("可反序列化");
        assert_eq!(round_trip, result);
        assert_eq!(
            serde_json::to_value(ConfigGetParams {}).expect("可序列化"),
            json!({})
        );
    }
}
