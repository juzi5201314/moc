//! 配置编辑、供应商模型发现与存储维护。

use std::collections::BTreeMap;

use super::{Empty, InputPart};
use crate::method::{ClientRequest, Method, ServerNotification};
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

#[derive(Debug, Clone, Serialize)]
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
    /// 对已保存的决策模型发送内置样例，客户端不能指定请求内容或端点。
    TestDecision {
        cwd: String,
        provider_id: String,
        model_id: String,
        sample: DecisionSample,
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
    /// 查询在线模型价格目录的同步状态与覆盖情况。
    PricingStatus,
    /// 手动刷新在线模型价格目录（`source` 为空时刷新全部已配置源）。
    RefreshPricing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// 为未匹配模型推荐或检索可绑定的在线价格目录候选。
    PricingSuggest {
        model_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    /// 绑定或移除模型价格别名（`target` 为空表示移除绑定）。
    SetPricingAlias {
        model_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    Maintenance {
        apply: bool,
    },
    /// 按主会话统计本地文件，并列出当前可回收的分组。
    SessionStorage,
    /// 仅处理检查时选中的分组，文件集合或版本有变则跳过该组。
    CleanStorage {
        tokens: Vec<String>,
    },
    ProtectStorage {
        session_id: String,
        protected: bool,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    ConfigAction,
    tag = "action",
    deny_unknown = true,
    variants = [
        "read" => Read { scope: req, cwd: req },
        "save" => Save { scope: req, cwd: req, document: req, revision: req },
        "models" => Models { id: req, provider: req },
        "test_provider" => TestProvider { id: req, provider: req },
        "test_decision" => TestDecision { cwd: req, provider_id: req, model_id: req, sample: req },
        "executable_choices" => ExecutableChoices { kind: req, refresh: req },
        "test_shell" => TestShell { shell: req },
        "select_model" => SelectModel { cwd: req, selector: req },
        "pin_model" => PinModel { model_id: req, pinned: req },
        "pricing_status" => PricingStatus,
        "refresh_pricing" => RefreshPricing { source: opt },
        "pricing_suggest" => PricingSuggest { model_id: req, query: opt },
        "set_pricing_alias" => SetPricingAlias { model_id: req, target: opt },
        "maintenance" => Maintenance { apply: req },
        "session_storage" => SessionStorage,
        "clean_storage" => CleanStorage { tokens: req },
        "protect_storage" => ProtectStorage { session_id: req, protected: req },
    ]
);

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

#[derive(Debug, Clone, Serialize)]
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

crate::methods::tagged_de::impl_adjacent_tagged_deserialize!(
    FieldKind,
    tag = "type",
    content = "options",
    variants = [
        "bool" => Bool,
        "integer" => Integer,
        "number" => Number,
        "text" => Text,
        "secret" => Secret,
        "multiline" => Multiline,
        "strings" => Strings,
        "object" => Object,
        "optional_bool" => OptionalBool,
        "signed_integer" => SignedInteger,
        "signed_number" => SignedNumber,
        "json" => Json,
        "choice" => Choice(tuple),
    ]
);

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
    /// 仅在目录明确声明决策能力或查询的是专用决策目录时提供。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_dialect: Option<moc_llm_types::DecisionDialect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DecisionSample {
    Text,
    Image,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DecisionTestResult {
    pub latency_ms: u64,
    pub response: moc_llm_types::DecisionResponse,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageReport>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StorageReport {
    pub enabled: bool,
    pub artifacts_days: u64,
    pub logs_days: u64,
    pub sessions: Vec<SessionStorage>,
    pub samples: Vec<StorageSample>,
}

/// 仅发给发起统计的连接。占用已统计完毕，可清理分组随原请求的最终响应返回。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageUsage;
impl Method for StorageUsage {
    const NAME: &'static str = "storage/usage";
    type Params = StorageReport;
    type Result = Empty;
    crate::method::json_codec!();
}
impl ServerNotification for StorageUsage {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StorageSample {
    pub at_ms: u64,
    pub bytes: u64,
}

/// 主会话及其子代理的文件长度（按磁盘上的压缩格式计）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionStorage {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub updated_at_ms: u64,
    pub busy: bool,
    pub protected: bool,
    pub history: u64,
    pub attachments: u64,
    pub outputs: u64,
    pub logs: u64,
    pub cleanup: Vec<StorageGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Outputs,
    Logs,
    Downloads,
    Staging,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StorageGroup {
    pub kind: StorageKind,
    pub token: String,
    pub bytes: u64,
    pub count: usize,
}

/// 单个在线价格源的同步状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricingSourceStatus {
    /// 源标识（`models.dev`、`litellm`、`openrouter` 或自定义 URL）。
    pub id: String,
    /// 实际拉取 URL。
    pub url: String,
    /// 本地缓存中该源收录的模型价格条数。
    pub model_count: usize,
    /// 最近一次拉取到新数据的 Unix 毫秒时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    /// 最近一次成功校验（含 HTTP 304）的 Unix 毫秒时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
    /// 同步状态：`ok` / `not_modified` / `error` / `pending`。
    pub status: String,
    /// 最近一次同步错误信息；成功时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 可用于绑定模型价格别名的在线目录候选条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricingCandidate {
    /// 写入 `models.pricing.aliases` 的目标模型标识（如 `deepseek/deepseek-v4.1-flash`）。
    pub target: String,
    /// 命中的在线价格源标识（如 `models.dev`、`litellm`、`openrouter` 或自定义 URL）。
    pub source: String,
    /// 在该源中的完整展示键。
    pub matched_id: String,
    /// 对应的每百万 token 单价（美元）。
    pub pricing: super::config::ModelPricing,
}

/// 当前未获得定价的已配置模型及其自动推荐候选。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnpricedModelInfo {
    /// 模型 ID（`provider/model`）。
    pub model_id: String,
    /// 基于在线价格缓存自动推荐的最佳候选列表（按相关度降序）。
    #[serde(default)]
    pub suggestions: Vec<PricingCandidate>,
}

/// 在线模型价格目录整体状态与覆盖统计。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricingCatalogStatus {
    /// 是否启用在线价格自动匹配。
    pub auto: bool,
    /// 自动定时更新间隔（小时）；0 表示关闭定时更新。
    pub refresh_interval_hours: u64,
    /// 当前是否正在执行刷新。
    pub refreshing: bool,
    /// 所有启用源当前缓存的模型价格总条数。
    pub total_models: usize,
    /// 当前已配置对话模型中拥有有效价格（手动或自动匹配）的数量。
    pub matched_models: usize,
    /// 当前已配置对话模型总数。
    pub configured_models: usize,
    /// 最近一次成功同步或校验的 Unix 毫秒时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at_ms: Option<u64>,
    /// 下一次计划自动更新的 Unix 毫秒时间戳；关闭定时更新时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_refresh_at_ms: Option<u64>,
    /// 按匹配优先级排列的各在线源状态。
    #[serde(default)]
    pub sources: Vec<PricingSourceStatus>,
    /// 当前生效的模型价格别名映射（源模型 ID → 绑定目标模型 ID）。
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// 当前未定价的已配置对话模型及其自动推荐候选。
    #[serde(default)]
    pub unpriced_models: Vec<UnpricedModelInfo>,
}

/// 服务端通知：在线价格目录更新完成后扇出，前端可无感刷新模型单价与用量费用。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PricingUpdated;
impl Method for PricingUpdated {
    const NAME: &'static str = "pricing/updated";
    type Params = PricingCatalogStatus;
    type Result = Empty;
    crate::method::json_codec!();
}
impl ServerNotification for PricingUpdated {}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ConfigReply {
    // 装箱收窄枚举：SettingsDocument 比其余变体大 200+ 字节。
    Settings(Box<SettingsDocument>),
    Models(Vec<CatalogModel>),
    ProviderTest(ProviderTestResult),
    DecisionTest(DecisionTestResult),
    ExecutableChoices(Vec<ChoiceOption>),
    ShellTest(ShellTestResult),
    Maintenance(MaintenanceReport),
    PricingStatus(PricingCatalogStatus),
    PricingSuggestions(Vec<PricingCandidate>),
    Updated(String),
}

crate::methods::tagged_de::impl_adjacent_tagged_deserialize!(
    ConfigReply,
    tag = "kind",
    content = "data",
    variants = [
        "settings" => Settings(tuple),
        "models" => Models(tuple),
        "provider_test" => ProviderTest(tuple),
        "decision_test" => DecisionTest(tuple),
        "executable_choices" => ExecutableChoices(tuple),
        "shell_test" => ShellTest(tuple),
        "maintenance" => Maintenance(tuple),
        "pricing_status" => PricingStatus(tuple),
        "pricing_suggestions" => PricingSuggestions(tuple),
        "updated" => Updated(tuple),
    ]
);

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
    pub target_operation_id: String,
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
    pub target_operation_id: String,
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
