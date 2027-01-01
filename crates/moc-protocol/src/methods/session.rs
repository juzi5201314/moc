//! 会话生命周期方法：`session/new` / `list` / `load` / `unload` / `rename` / `delete` / `unlock` / `set_engine` / `set_autonomy` / `compact`。
//!
//! Core 在打开会话前取得存储独占权。同一 Core 的多个连接可以控制或观察；
//! 其他 Core 只能列出摘要，打开会话返回 SessionLocked。解锁等价于安全卸载，不能强夺。

use super::{
    plan::{GrillDecision, GrillIntensity, PlanInfo},
    todo::TodoPhase,
};
use serde::{Deserialize, Serialize};

use crate::method::{ClientRequest, Method};

/// `session/new`：新建会话。
///
/// 模型省略时使用最近主动选择的模型；计划模式不影响模型选择。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionNew;

/// `session/list`：列出全部会话。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionList;

/// `session/load`：读取会话 transcript。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionLoad;

/// `session/load_page`：按 transcript 游标读取一段可展示历史。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionLoadPage;

/// `session/rewind`：把会话历史回退到指定消息。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRewind;

/// `session/fork`：从已有顶层会话派生独立分支会话（整会话或截断至指定消息）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionFork;

/// `session/fork` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionForkParams {
    /// 源会话 ID（必须是顶层会话，不能是子代理）。
    pub session_id: String,
    /// 可选分叉消息 ID；省略时分叉整段历史。
    /// 指向普通用户消息时不包含该消息本身（通过 `restored_user` 返回给前端编辑重发）；
    /// 指向助手消息时包含该消息及紧随其后的匹配工具结果。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// 可选自定义标题；省略或空白时在源会话标题后附加 `(fork)` 后缀。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `session/fork` 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionForkResult {
    /// 新创建的分叉会话元信息（`forked_from` 指向源会话）。
    pub session: SessionInfo,
    /// 当 `entry_id` 指向普通用户消息时返回该条完整消息（已重写上传附件路径），
    /// 供前端直接回填到新会话输入框（Fork & edit）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_user: Option<TranscriptEntry>,
}

/// `session/rewind` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionRewindParams {
    /// 目标会话。
    pub session_id: String,
    /// 目标 transcript 消息 ID；用户消息本身不保留，会恢复到输入框。
    pub entry_id: String,
    /// 返回的历史条数；`Some(0)` 用于随后按页重载的界面，省略保持完整返回。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
    /// 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_auxiliary: bool,
}

/// `session/redo`：把最近一次回退截掉的历史原样接回。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRedo;

/// `session/redo` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionRedoParams {
    /// 目标会话。
    pub session_id: String,
    /// 前滚目标条目 ID（含该条目）；只接受最近一次回退截掉的尾部里的条目。
    pub entry_id: String,
    /// 返回的历史条数；`Some(0)` 只取元信息，省略保持完整返回。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
    /// 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_auxiliary: bool,
}

/// `session/reask`：把某个已收场的 `ask` 调用截回未回答状态并原样重放，
/// 让用户重新作答；答案落库为该调用的新结果。前端随后用 `session/retry`
/// 让模型带着新答案继续。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionReask;

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// `session/reask` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionReaskParams {
    /// 目标会话。
    pub session_id: String,
    /// 要重新作答的 `ask` 工具调用 ID。
    pub tool_call_id: String,
    /// 返回的历史条数；`Some(0)` 只取元信息，省略保持完整返回。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
    /// 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_auxiliary: bool,
    /// 重答落库后由 Core 直接原子接力 `retry`；默认 `true`。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_retry: bool,
}

/// `session/unload`：释放会话的常驻资源（不删除会话、不影响列表）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUnload;

/// `session/rename`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRename;

/// `session/regenerate_title`：用已提交的手动输入重生成标题。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRegenerateTitle;

/// `session/delete`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionDelete;

/// `session/unlock`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUnlock;

/// 查询绑定，或以当前连接的可信启动环境替换指定代次。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionEnvironment;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionEnvironmentParams {
    pub session_id: String,
    #[serde(default)]
    pub bind_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionEnvironmentResult {
    pub generation: u64,
    pub source: Option<String>,
    pub bound_at_ms: Option<u64>,
}

/// 会话引擎：模型与工具的交互形态。
///
/// 引擎是会话级属性：`session/new` 或空白期（没有任何用户提示）的
/// `session/set_engine` 决定一次会话的引擎；会话跑过第一条用户提示后
/// [`SessionInfo::engine_locked`] 为真，引擎不能再改。
///
/// plan 与 ask 不是引擎：plan 是叠加在任意引擎上的持久模式
/// （[`SessionInfo::plan_active`]，`session/plan_mode` 进出），ask 是
/// [`super::prompt::PromptParams::mode`] 声明的单次提示只读模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionEngine {
    /// 旧 transcript 写作 `normal`；读取时按别名映射，写入一律用 `standard`。
    #[default]
    #[serde(alias = "normal")]
    Standard,
    /// 模型只调用 `execute`，全部工具经代码沙盒触达。
    Ptc,
    /// 模型自主维护实时上下文的实验引擎。
    ClmExperimental,
}

/// 会话自主程度：哪些确认由系统代答而不打扰用户。
///
/// 档位从低到高单向收紧人工介入；`session/set_autonomy` 随时可改，随会话持久化。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionAutonomy {
    /// 默认：所有确认都等用户本人。
    #[default]
    Default,
    /// `ask` 工具的问题由 core 代答：有推荐项选推荐项，没有推荐项交回模型自行决定。
    DontAsk,
    /// 在 [`Self::DontAsk`] 之上，计划提交（`exit_plan`）由前端自动批准「压缩并执行」。
    Unattended,
}

/// 会话命令执行权限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionPermission {
    #[default]
    Full,
    /// 与 `full` 使用同一宿主环境，但跳过 Bash 安全护栏。只可由用户选择，不能按命令申请。
    Yolo,
    // 旧配置与会话中的独立写保护迁移到工作区，绝不解析成 Full。
    #[serde(alias = "landlock")]
    Workspace,
    /// 工作区可写；工作区外的宿主路径不可读也不可写（运行时只读路径与会话 scratch 除外）。
    WorkspaceOnly,
}

impl SessionPermission {
    /// 返回供命令行与状态栏展示的稳定名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Yolo => "yolo",
            Self::Workspace => "workspace",
            Self::WorkspaceOnly => "workspace-only",
        }
    }

    /// 平台只探测隔离能力；YOLO 是 Full 的会话开关，不是新的沙盒环境。
    pub const fn sandbox_mode(self) -> Self {
        match self {
            Self::Yolo => Self::Full,
            mode => mode,
        }
    }

    pub const fn is_unsandboxed(self) -> bool {
        matches!(self.sandbox_mode(), Self::Full)
    }

    /// 按执行边界比较，普通工作区覆盖严格工作区。
    pub fn covers(self, other: Self) -> bool {
        self.is_unsandboxed()
            || self == other
            || matches!((self, other), (Self::Workspace, Self::WorkspaceOnly))
    }

    /// 按命令申请不能开启 YOLO。相同模式视为无需升级。
    pub fn can_widen_to(self, target: Self) -> bool {
        (target != Self::Yolo || self == target) && target.covers(self)
    }
}

/// `session/set_engine`：切换会话引擎。
///
/// 引擎只能在空白会话（还没跑过任何用户提示）期间修改；会话已有提示历史后
/// 请求会被拒绝——此时要换引擎只能新建会话。plan 模式的进出走
/// [`super::plan::SessionPlanMode`]，与本方法无关。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetEngine;

/// `session/set_autonomy`：切换会话自主程度。
///
/// 与引擎不同，自主程度随时可改、立即生效：它只决定之后的确认由谁应答，
/// 不改工具表、不影响前缀缓存。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetAutonomy;

/// `session/set_permission`：切换会话命令执行权限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetPermission;

/// `session/set_model`：按选择器切换会话模型。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetModel;

/// `session/set_fast_mode`：开关会话的 Fast Mode。
///
/// 会话级偏好，随时可改、随会话持久化；只有模型配置了 `fast_mode = true` 时请求
/// 才带 `service_tier = "fast"`，换到不支持的模型时开关保留但不生效。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetFastMode;

/// `session/dismiss_degradation`：忽略当前这一波疑似降智提醒并持久化静音状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionDismissDegradation;

/// `session/compact`：手动压缩会话上下文。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCompact;

/// 仅在本地从模型上下文移除当前已有媒体。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionShakeMedia;

/// `session/context`：估算当前会话上下文，并按组成部分返回 token 明细。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionContext;
/// `session/context_content`：读取当前上下文里的真实正文，按分块返回。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionContextContent;
/// `session/usage`：读取当前会话累计的模型调用用量
/// （会话自身 + 未被回退孤立的全部后代会话）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUsage;

mod inspection;
pub use inspection::{
    SessionDebugInfo, SessionDebugInfoParams, SessionDebugInfoResult, SessionExport,
    SessionExportParams, SessionExportResult, SessionInspect, SessionInspectGroup,
    SessionInspectParams, SessionInspectResult, SessionLogState, SessionSpaceStats,
    ToolUsageCounts, ToolUsageRow,
};

mod context;
pub use context::ContextCompaction;
pub use context::ContextContentResult;
pub use context::ContextContentSection;
pub use context::ContextReadResult;
pub use context::ContextUsageResult;
pub use context::ContextUsageSection;
pub use context::SessionContextCloseParams;
pub use context::SessionContextContentParams;
pub use context::SessionContextParams;
pub use context::SessionContextReadParams;
mod usage;
pub use usage::ModelUsageSummary;
pub use usage::SessionUsageParams;
pub use usage::SessionUsageResult;
pub use usage::UsageSource;
mod transcript;
pub use transcript::ApprovalSummary;
pub use transcript::CompactStage;
pub use transcript::CompactionInfo;
pub use transcript::DegradationNoticeInfo;
pub use transcript::FailureCategory;
pub use transcript::FailurePhase;
pub use transcript::PromptFailure;
pub use transcript::ReminderItem;
pub use transcript::ReminderStamp;
pub use transcript::ResponseMeta;
pub use transcript::TextSpan;
pub use transcript::ToolExecution;
pub use transcript::ToolStatus;
pub use transcript::TranscriptChildCall;
pub use transcript::TranscriptEntry;
mod goal;
pub use goal::GoalAction;
pub use goal::GoalBlockReason;
pub use goal::GoalPhase;
pub use goal::GoalRoundMeta;
pub use goal::GoalView;
pub use goal::SessionGoalParams;
pub use goal::SessionGoalResult;

/// `session/tools`：返回当前会话下一轮请求的工具定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionToolsParams {
    pub session_id: String,
}

pub struct SessionTools;
impl Method for SessionTools {
    const NAME: &'static str = "session/tools";
    type Params = SessionToolsParams;
    type Result = Vec<crate::ToolDef>;
    crate::method::json_codec!();
}
impl ClientRequest for SessionTools {}

pub struct SessionContextRead;
impl Method for SessionContextRead {
    const NAME: &'static str = "session/context_read";
    type Params = SessionContextReadParams;
    type Result = ContextReadResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionContextRead {}

pub struct SessionContextClose;
impl Method for SessionContextClose {
    const NAME: &'static str = "session/context_close";
    type Params = SessionContextCloseParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for SessionContextClose {}

/// `session/new` 的参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionNewParams {
    /// 初始命令执行权限；未指定时按项目默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<SessionPermission>,
    /// 来自同一目录的权限查询；Web 创建和切换时必填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    /// 工作目录；`None` 由 core 取自己的当前目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 模型 ID；`None` 用 core 的默认模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 标题；`None` 由 core 生成（如取首条用户输入）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 新会话初始引擎；创建后即为会话引擎，跑过首条提示后锁定。
    #[serde(default)]
    pub engine: SessionEngine,
    /// 新会话直接进入 plan 模式。
    #[serde(default)]
    pub plan_active: bool,
    /// 新会话在 `plan_active = true` 时的初始 Grill 访谈强度。
    #[serde(default, skip_serializing_if = "GrillIntensity::is_off")]
    pub grill: GrillIntensity,
    /// 新会话初始 Fast Mode 开关（通常继承上一会话）。
    #[serde(default)]
    pub fast_mode: bool,
    /// 在新的受管 Git Worktree 中创建会话；`None` 表示直接使用 `cwd`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<super::worktree::SessionNewWorktreeSpec>,
}

/// 一条会话的元信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInfo {
    /// 会话 ID，由 core 生成（如 `ses_7f3a`）。
    pub id: String,
    /// 标题。
    pub title: String,
    /// 当前模型 ID。
    pub model: String,
    /// 当前命令执行权限。
    #[serde(default)]
    pub permission: SessionPermission,
    /// 当前会话引擎。
    #[serde(default)]
    pub engine: SessionEngine,
    /// 当前自主程度。
    #[serde(default)]
    pub autonomy: SessionAutonomy,
    /// plan 模式是否激活；激活时本次各次提示按计划模式运行。
    #[serde(default)]
    pub plan_active: bool,
    /// Plan 模式下的 Grill 访谈强度；非 plan 模式下恒为 `Off`。
    #[serde(default, skip_serializing_if = "GrillIntensity::is_off")]
    pub grill: GrillIntensity,
    /// 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
    #[serde(default)]
    pub pending_plans: u32,
    /// Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
    #[serde(default)]
    pub fast_mode: bool,
    /// 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
    #[serde(default)]
    pub engine_locked: bool,
    /// 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
    /// 完全一致，模型永远不会看到它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_preset: Option<String>,
    /// 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
    /// 子代理按 1 处理。
    #[serde(default)]
    pub delegation_depth: u32,
    /// 工作目录。
    pub cwd: String,
    /// 受管工作树元信息；普通目录会话为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<super::worktree::SessionWorktreeMeta>,
    /// 创建时间的 UNIX 毫秒时间戳。
    pub created_at_ms: u64,
    /// 最近一次更新的 UNIX 毫秒时间戳。
    pub updated_at_ms: u64,
    /// 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<SessionLockInfo>,
}

impl SessionInfo {
    /// 是否为子代理会话：唯一判据是父会话存在。回退分叉不是子代理。
    ///
    /// 提示词身份、工具可见性与代理名册都必须走这一个判据，避免出现
    /// 「系统提示说我是子代理、工具表却不给 yield」这类自相矛盾。
    pub fn is_subagent(&self) -> bool {
        self.parent_session_id.is_some()
    }
}

/// 会话锁的投影。
///
/// 只用于**展示**：锁的判定与持有在 core，协议层不参与互斥。前端看到
/// `Some(_)` 时应当把该会话渲染为只读，并提示持有者（进程名与 pid）。
///
/// 内核文件锁没有安全的跨进程抢占方式，core 不会因为 `unlock` 而清除别人的锁：
/// 要接管会话，请让持有者 `session/unload` 或退出进程。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionLockInfo {
    /// 持锁进程 PID。
    pub pid: u32,
    /// 持锁前端形态（`tui` / `webui` / `desktop`）。
    pub frontend: String,
    /// 进程名；`None` 表示 core 未取到。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_name: Option<String>,
    /// 上锁时间的 UNIX 毫秒时间戳。
    pub acquired_at_ms: u64,
}

/// `session/list` 的参数：空对象。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionListParams {}

/// `session/list` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionListResult {
    /// 会话列表；core 按 `updated_at_ms` 降序排列。
    pub sessions: Vec<SessionInfo>,
    /// 带版本号的运行状态摘要，与 `session/status_updated` 按版本合并。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<super::lifecycle::SessionStatusSummary>,
}

/// `session/search`：跨会话正文子串搜索（消息 `Text` 块，大小写不敏感）。
///
/// 标题与工作目录的匹配由前端在 `session/list` 结果上本地完成，这里只补
/// 本地做不了的正文搜索。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSearch;

/// `session/search` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSearchParams {
    /// 搜索词；对消息 `Text` 块做大小写不敏感的子串匹配。
    pub query: String,
    /// 最多返回多少个会话；默认 20，上限 100。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// 只搜某个工作目录下的会话；省略时搜全部。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// 会话内的一条命中。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSearchMatch {
    /// 命中条目的 transcript ID，可用于历史定位。
    pub entry_id: String,
    /// 命中消息的角色（`user`/`assistant` 等线上角色名）。
    pub role: String,
    /// 命中点前后的摘录（空白已折叠）。
    pub snippet: String,
    /// 条目时间戳（毫秒）。
    pub at_ms: u64,
}

/// 一个会话的命中：取它最近的几条匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSearchHit {
    /// 命中的会话（与 `session/list` 相同的投影）。
    pub session: SessionInfo,
    /// 会话内命中，按条目时间从新到旧，最多 3 条。
    pub matches: Vec<SessionSearchMatch>,
}

/// `session/search` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSearchResult {
    /// 命中的会话，按 `session/list` 的 `updated_at_ms` 降序。
    pub matches: Vec<SessionSearchHit>,
    /// 命中数到达上限或扫描预算耗尽、更早的会话未扫描时为真。
    #[serde(default)]
    pub truncated: bool,
}

/// `session/load` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionLoadParams {
    /// 目标会话。
    pub session_id: String,
    /// 最多返回多少条 transcript 条目（从最新往前数）；`None` 表示全部。
    /// `Some(0)` 只取会话元信息、todo 和计划，不带消息及子工具结果。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
    /// 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_auxiliary: bool,
    /// 只读打开：不取跨进程写租约，写操作会被 core 拒绝。
    ///
    /// 另一个 core 进程持有写租约时，只有只读打开能成功。
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 前滚候选列表的独立分页；正文保持完整，超预算的单条候选独占一页。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RedoPageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_entry_id: Option<String>,
    pub max_entries: u32,
}

/// 计划版本按创建顺序分页；游标是当前计划列表的排他上界，追加版本不移动旧下标。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanPageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u32>,
    /// 0 表示本次不读取计划；非零值受 core 的条数和序列化字节预算限制。
    pub max_entries: u32,
}

/// `session/load_page` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionLoadPageParams {
    pub session_id: String,
    /// 只返回该条目之前的历史；省略时返回最新一页。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_entry_id: Option<String>,
    /// 返回条目数；core 会限制到安全范围。
    pub max_entries: u32,
    /// 单条消息展示投影的字节预算；不影响 transcript 原文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_message_bytes: Option<u32>,
    /// 保留完整正文、图片和关联子工具结果，忽略单条投影预算；页预算按父调用组计量。
    /// 单个超大条目独占一页；需要跨帧读取时使用 `session/history`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_messages: bool,
    /// Web 对话页只预取正文和工具预览，完整工具载荷另行读取。
    #[serde(default, skip_serializing_if = "is_false")]
    pub chat_preview: bool,
    /// 显式指定时前滚候选受分页预算限制；省略保持旧返回形状。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_page: Option<RedoPageParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_page: Option<PlanPageParams>,
}

/// `session/load_page` 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionLoadPageResult {
    pub session: SessionInfo,
    /// 整个会话已提交的用户图片数，不随历史分页或图片预览省略而变化。
    #[serde(default)]
    pub user_image_count: usize,
    pub entries: Vec<TranscriptEntry>,
    /// 对话首屏从半轮开始时单独投影的用户消息；续读仍以 entries 的首条记录为游标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_user: Option<Box<TranscriptEntry>>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<TodoPhase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<PlanInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_calls: Vec<TranscriptChildCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<super::ChatHistoryPreview>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub content_truncated: bool,
    /// 最近一次回退截掉、仍可前滚接回的 transcript 条目；栈顶以外的更早回退不提供。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redo_entries: Vec<TranscriptEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redo_has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_tip_entry_id: Option<String>,
    /// 还有更早计划时，下一次请求使用的排他上界。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plans_before: Option<u32>,
    /// 当前会话目标；无目标或旧 core 为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalView>,
    /// 当前 Plan 周期内累计的访谈决策短签。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grill_decisions: Vec<GrillDecision>,
}

/// `session/load` 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionLoadResult {
    /// 会话元信息（含锁投影）。
    pub session: SessionInfo,
    /// 整个会话已提交的用户图片数，不受 `max_entries` 影响。
    #[serde(default)]
    pub user_image_count: usize,
    /// transcript 条目；`truncated` 为真时只含最新的 `max_entries` 条。
    pub entries: Vec<TranscriptEntry>,
    /// 是否因 `max_entries` 截断。
    pub truncated: bool,
    /// 当前 todo 阶段；空值兼容旧 core。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<TodoPhase>,
    /// 当前会话计划；空值兼容旧 core。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<PlanInfo>,
    /// PTC 子工具调用；不进入模型 transcript。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_calls: Vec<TranscriptChildCall>,
    /// 当前会话目标；无目标或旧 core 为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalView>,
    /// 当前 Plan 周期内累计的访谈决策短签。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grill_decisions: Vec<GrillDecision>,
}

/// `session/unload` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionUnloadParams {
    /// 目标会话。
    pub session_id: String,
}

/// `session/rename` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionRenameParams {
    /// 目标会话。
    pub session_id: String,
    /// 新标题。
    pub title: String,
}

/// `session/regenerate_title` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionRegenerateTitleParams {
    pub session_id: String,
}

/// `session/delete` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDeleteParams {
    /// 目标会话。
    pub session_id: String,
    /// 目标会话关联受管工作树时的处置策略；缺省为 `Default`。
    #[serde(default)]
    pub worktree_action: super::worktree::WorktreeDeleteAction,
}

/// `session/unlock` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionUnlockParams {
    /// 目标会话。
    pub session_id: String,
    /// 兼容字段：旧前端曾用它强夺他人锁。新语义下 core 只释放本进程持有的租约，
    /// 传 `true` 也不会跨进程抢占；别人持有时返回 `-32015`。
    pub force: bool,
}

/// `session/set_engine` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetEngineParams {
    pub session_id: String,
    pub engine: SessionEngine,
}

/// `session/set_autonomy` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetAutonomyParams {
    pub session_id: String,
    pub autonomy: SessionAutonomy,
}

/// `session/set_permission` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetPermissionParams {
    pub session_id: String,
    pub permission: SessionPermission,
    /// 来自同一目录的权限查询；Web 创建和切换时必填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    /// 清空本会话已积累的沙盒路径/命令授权；模式变化时 core 也会自动清空。
    #[serde(default)]
    pub clear_grants: bool,
}

/// `session/set_fast_mode` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetFastModeParams {
    pub session_id: String,
    pub enabled: bool,
}

/// `session/dismiss_degradation` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDismissDegradationParams {
    pub session_id: String,
    pub wave_id: String,
}

/// `session/dismiss_degradation` 的返回结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDismissDegradationResult {
    /// 本次是否实际写入了新的静音记录（已静音时幂等返回 `false`）。
    pub dismissed: bool,
}

/// `session/set_model` 的参数：按选择器切换会话模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetModelParams {
    /// 目标会话。
    pub session_id: String,
    /// 模型选择器（`config/get` 返回的 `ModelInfo::id`，或 core 接受的别名）。
    pub selector: String,
    /// 目标模型容不下当前上下文时执行的动作；缺省 [`SessionModelOverflowAction::Switch`]。
    #[serde(default)]
    pub overflow: SessionModelOverflowAction,
}

/// 目标模型容不下当前上下文时 [`SessionSetModel`] 执行的动作。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionModelOverflowAction {
    /// 直接切换，交给后续请求的既有压缩逻辑。
    #[default]
    Switch,
    /// 切换后用目标模型压缩上下文。
    Compact,
    /// 不切换，回报缺口由前端询问用户。
    Ask,
}

/// 一次模型切换检查出的容量缺口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModelSwitchOverflow {
    /// 当前上下文按目标模型口径的估算 token 数。
    pub tokens: u64,
    /// 目标模型的上下文窗口。
    pub context_window: u64,
    /// 目标模型的压缩触发线。
    pub threshold: u64,
    /// 压缩后的目标占用。
    pub target_tokens: u64,
}

/// `session/set_model` 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetModelResult {
    /// 当前会话信息；`overflow` 非空且动作为 `ask` 时仍是切换前的模型。
    pub session: SessionInfo,
    /// 本次检查出的容量缺口；`None` 表示目标模型装得下。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow: Option<ModelSwitchOverflow>,
    /// 已切换但压缩失败的原因；`None` 表示没压缩或压缩成功。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_error: Option<String>,
}

/// 媒体裁剪只作用于指定会话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionShakeMediaParams {
    pub session_id: String,
}

/// 本次移除的媒体数。没有新增媒体时返回零，不写入记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionShakeMediaResult {
    pub removed: usize,
}

impl SessionShakeMediaResult {
    pub fn notice(&self) -> String {
        if self.removed == 0 {
            moc_i18n::t!("core.history.shake_empty").into_owned()
        } else {
            moc_i18n::t!("core.history.shake_removed", count = self.removed).into_owned()
        }
    }
}
/// `session/compact` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionCompactParams {
    pub session_id: String,
    /// 可选：仅用于本次压缩的模型选择器（`<provider>/<model>[:<level>]`，支持省略或携带 `model://` 前缀）；
    /// 缺省使用会话当前模型。压缩完成后会话继续使用原模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 一次上下文压缩的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CompactResult {
    /// 最终 checkpoint 的稳定条目 ID；无操作或旧服务端没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub method: String,
    /// 本次生成摘要实际使用的模型选择器；无操作、纯裁剪（未复用摘要）或旧服务端没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史（`shake`）。
    pub full: bool,
    pub summary_chars: u32,
    /// 逐阶段 token 变化；无操作与旧服务端没有此字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<CompactStage>,
}

impl Method for SessionNew {
    const NAME: &'static str = "session/new";
    type Params = SessionNewParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionNew {}

impl Method for SessionList {
    const NAME: &'static str = "session/list";
    type Params = SessionListParams;
    type Result = SessionListResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionList {}

impl Method for SessionSearch {
    const NAME: &'static str = "session/search";
    type Params = SessionSearchParams;
    type Result = SessionSearchResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSearch {}

impl Method for SessionLoad {
    const NAME: &'static str = "session/load";
    type Params = SessionLoadParams;
    type Result = SessionLoadResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionLoad {}
impl Method for SessionLoadPage {
    const NAME: &'static str = "session/load_page";
    type Params = SessionLoadPageParams;
    type Result = SessionLoadPageResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionLoadPage {}
impl Method for SessionRewind {
    const NAME: &'static str = "session/rewind";
    type Params = SessionRewindParams;
    type Result = SessionLoadResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionRewind {}

impl Method for SessionFork {
    const NAME: &'static str = "session/fork";
    type Params = SessionForkParams;
    type Result = SessionForkResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionFork {}

impl Method for SessionRedo {
    const NAME: &'static str = "session/redo";
    type Params = SessionRedoParams;
    type Result = SessionLoadResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionRedo {}

impl Method for SessionReask {
    const NAME: &'static str = "session/reask";
    type Params = SessionReaskParams;
    type Result = SessionLoadResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionReask {}

impl Method for SessionUnload {
    const NAME: &'static str = "session/unload";
    type Params = SessionUnloadParams;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

impl ClientRequest for SessionUnload {}

impl Method for SessionRename {
    const NAME: &'static str = "session/rename";
    type Params = SessionRenameParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionRename {}

impl Method for SessionRegenerateTitle {
    const NAME: &'static str = "session/regenerate_title";
    type Params = SessionRegenerateTitleParams;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

impl ClientRequest for SessionRegenerateTitle {}

impl Method for SessionDelete {
    const NAME: &'static str = "session/delete";
    type Params = SessionDeleteParams;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

impl ClientRequest for SessionDelete {}

impl Method for SessionUnlock {
    const NAME: &'static str = "session/unlock";
    type Params = SessionUnlockParams;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

impl ClientRequest for SessionUnlock {}
impl Method for SessionEnvironment {
    const NAME: &'static str = "session/environment";
    type Params = SessionEnvironmentParams;
    type Result = SessionEnvironmentResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionEnvironment {}
impl Method for SessionUsage {
    const NAME: &'static str = "session/usage";
    type Params = SessionUsageParams;
    type Result = SessionUsageResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionUsage {}

impl Method for SessionSetEngine {
    const NAME: &'static str = "session/set_engine";
    type Params = SessionSetEngineParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetEngine {}

impl Method for SessionSetAutonomy {
    const NAME: &'static str = "session/set_autonomy";
    type Params = SessionSetAutonomyParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetAutonomy {}

impl Method for SessionSetPermission {
    const NAME: &'static str = "session/set_permission";
    type Params = SessionSetPermissionParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetPermission {}

/// 查询草稿目录或已有会话的有效权限，不加载凭据、不创建目录。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPermissionOptions;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionOptionsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SandboxModeOption {
    pub mode: SessionPermission,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub protections: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionOptionsResult {
    pub version: String,
    pub current: SessionPermission,
    pub default_mode: SessionPermission,
    /// 打开交互会话时的初始选择，不用于更新已打开会话的权限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_mode: Option<SessionPermission>,
    pub modes: Vec<SandboxModeOption>,
}

impl SessionPermissionOptionsResult {
    pub fn opening_mode(&self) -> SessionPermission {
        self.initial_mode.unwrap_or(self.default_mode)
    }
    pub fn available(&self, mode: SessionPermission) -> bool {
        self.modes
            .iter()
            .any(|item| item.mode == mode && item.available)
    }
}

impl Method for SessionPermissionOptions {
    const NAME: &'static str = "session/permission_options";
    type Params = SessionPermissionOptionsParams;
    type Result = SessionPermissionOptionsResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPermissionOptions {}

impl Method for SessionSetFastMode {
    const NAME: &'static str = "session/set_fast_mode";
    type Params = SessionSetFastModeParams;
    type Result = SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetFastMode {}

impl Method for SessionDismissDegradation {
    const NAME: &'static str = "session/dismiss_degradation";
    type Params = SessionDismissDegradationParams;
    type Result = SessionDismissDegradationResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionDismissDegradation {}

impl Method for SessionSetModel {
    const NAME: &'static str = "session/set_model";
    type Params = SessionSetModelParams;
    type Result = SessionSetModelResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetModel {}

impl Method for SessionCompact {
    const NAME: &'static str = "session/compact";
    type Params = SessionCompactParams;
    type Result = CompactResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionCompact {}

impl Method for SessionShakeMedia {
    const NAME: &'static str = "session/shake_media";
    type Params = SessionShakeMediaParams;
    type Result = SessionShakeMediaResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionShakeMedia {}

impl Method for SessionContext {
    const NAME: &'static str = "session/context";
    type Params = SessionContextParams;
    type Result = ContextUsageResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionContext {}

impl Method for SessionContextContent {
    const NAME: &'static str = "session/context_content";
    type Params = SessionContextContentParams;
    type Result = ContextContentResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionContextContent {}

/// `session/goal`：查看或变更会话目标（持久目标 + 自动续轮）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionGoal;

impl Method for SessionGoal {
    const NAME: &'static str = "session/goal";
    type Params = SessionGoalParams;
    type Result = SessionGoalResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionGoal {}

#[cfg(test)]
mod tests;
