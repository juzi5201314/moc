//! 配置编辑、供应商模型发现与存储维护。

use super::InputPart;
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConfigScope {
    #[default]
    Global,
    Project,
}

/// 只在编辑可执行文件时查询宿主机，配置文档不包含探测结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecutableKind {
    Shell,
    Browser,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfigAction {
    Read {
        scope: ConfigScope,
        cwd: String,
    },
    Save {
        scope: ConfigScope,
        cwd: String,
        document: Value,
        revision: String,
    },
    Models {
        id: String,
        provider: Value,
    },
    /// 测试供应商连通性与鉴权（不要求先保存配置）。
    TestProvider {
        id: String,
        provider: Value,
    },
    /// 获取可执行文件下拉选项；主动刷新时重新扫描。
    ExecutableChoices {
        kind: ExecutableKind,
        refresh: bool,
    },
    /// 检测指定的 bash shell 路径在当前宿主环境是否可用。
    TestShell {
        shell: String,
    },
    /// 用户在尚未创建会话的模型选择器中主动选择模型。
    SelectModel {
        cwd: String,
        selector: String,
    },
    /// 固定或取消固定可用的裸模型 ID，不切换模型或更新最近使用。
    PinModel {
        model_id: String,
        pinned: bool,
    },
    Maintenance {
        apply: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SettingsDocument {
    pub path: String,
    pub revision: String,
    /// 目标文件的显式覆盖项，保存时只提交此对象，不回填所有默认值。
    pub document: Value,
    pub effective: Value,
    pub inherited: Value,
    pub defaults: Value,
    pub fields: Vec<ConfigField>,
    pub provider_template: Value,
    pub model_template: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigField {
    /// 路径按段保存，供应商与模型名称中的点号不会被误拆。
    pub path: Vec<String>,
    pub tab: String,
    pub label: String,
    pub description: String,
    pub kind: FieldKind,
    pub advanced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", content = "options", rename_all = "snake_case")]
pub enum FieldKind {
    Bool,
    Integer,
    Number,
    Text,
    Secret,
    Multiline,
    Strings,
    Object,
    /// 未设置、开启、关闭三态；未设置时不覆盖上层配置。
    OptionalBool,
    /// 有符号整数（如 seed）。
    SignedInteger,
    /// 有符号数值（如 frequency_penalty）。
    SignedNumber,
    /// 任意 JSON 值；用于字符串／对象联合类型和精确保留的数组。
    Json,
    Choice(Vec<ChoiceOption>),
}

/// 枚举候选：`value` 是写入配置的原文，`label` 是界面展示的说明。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
}

impl ChoiceOption {
    pub fn new(value: &str, label: &str) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
    /// 展示文本：标签与取值相同时只显示一次。
    pub fn display(&self) -> String {
        if self.label == self.value {
            self.value.clone()
        } else {
            format!("{}（{}）", self.label, self.value)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    /// 上游返回或按模型系列推断的上下文窗口 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// 上游返回或推断的单次最大输出 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// 上游返回或推断的推理能力。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// 上游返回或推断的输入模态（如 `["text", "image"]`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
    /// 上游返回的每百万 token 定价（美元）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<super::config::ModelPricing>,
    /// 是否支持 Fast Mode。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    /// 是否为图片生成模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_gen: Option<bool>,
}

/// 供应商连通性测试结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProviderTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_count: Option<usize>,
    pub message: String,
}

/// Shell 可用性检测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShellTestResult {
    pub ok: bool,
    /// 检测识别到的 shell 类型标签（如 `bash` / `zsh` / `fish` / `pwsh`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 实际解析到的可执行文件绝对路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MaintenanceReport {
    pub removed: Vec<String>,
    pub protected: usize,
    pub bytes: u64,
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ConfigReply {
    // 装箱收窄枚举：SettingsDocument 比其余变体大 200+ 字节。
    Settings(Box<SettingsDocument>),
    Models(Vec<CatalogModel>),
    ProviderTest(ProviderTestResult),
    ExecutableChoices(Vec<ChoiceOption>),
    ShellTest(ShellTestResult),
    Maintenance(MaintenanceReport),
    Updated(String),
}

#[derive(Debug, Clone, Copy)]
pub struct ConfigManage;
impl Method for ConfigManage {
    const NAME: &'static str = "config/manage";
    type Params = ConfigAction;
    type Result = ConfigReply;
    crate::method::json_codec!();
}
impl ClientRequest for ConfigManage {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SteerResult {
    pub accepted: bool,
    /// 接受后由 core 分配的稳定 ID；前端据此撤回仍在 steering 队列里的消息。
    ///
    /// 旧核心不返回该字段，新前端仍可正常处理；新核心的 accepted 结果总是带 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

/// Steering 在下一安全工具边界加入当前提示；队列由前端等待前一次提示完成后提交。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SteerParams {
    pub session_id: String,
    pub input: Vec<InputPart>,
}

#[derive(Debug, Clone, Copy)]
pub struct SessionSteer;
impl Method for SessionSteer {
    const NAME: &'static str = "session/steer";
    type Params = SteerParams;
    type Result = SteerResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionSteer {}

/// 撤回一条尚未被 core 写入会话的 steering 消息。
///
/// 消息只有在下一轮请求前 drain 时才算真正写入；写入之后撤回返回
/// `removed: false`，前端应保留该消息在转写中的位置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UnsteerParams {
    pub session_id: String,
    pub id: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UnsteerResult {
    pub removed: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SessionUnsteer;
impl Method for SessionUnsteer {
    const NAME: &'static str = "session/unsteer";
    type Params = UnsteerParams;
    type Result = UnsteerResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionUnsteer {}
