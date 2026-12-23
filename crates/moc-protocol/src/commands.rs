//! 斜杠命令注册表（Gemini `BuiltinCommandLoader` 式数据化）：内置命令是数据
//! 记录而不是散落的字符串字面量，插件命令作为第二来源动态并入同一张表。
//!
//! 注册表只管元数据与查找：分派仍由前端按 `CommandSpec::id` 落到自己的处理器；
//! 门控（会话/运行中/聚焦/flag）由前端拿 spec 字段统一判定。这样补全、帮助、
//! 用法提示、别名与未知命令检测共用一份事实，不会再出现「命令能跑但补全表
//! 里没有」的漂移。
//!
//! 与 Gemini 字段的对应：`门控 → needs_session/available_during_task/
//! available_in_side/flag`，`别名 → aliases`，`分组 → group`，
//! `参数级 completion() → args`，`isSafeConcurrent/autoExecute →
//! available_during_task`（moc 命令一律即时执行、无确认态，故无 autoExecute）。

use crate::features::FeatureFlag;
use crate::methods::{PluginCommandInfo, PluginInfo};
use std::borrow::Cow;

/// 命令来源（Gemini 七类来源的子集；新增注册方时扩展成员）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSource {
    /// 前端内置（`&'static CommandSpec`）。
    Builtin,
    /// 插件注册；`origin` 是插件发现来源（project/user/config 目录）。
    Plugin { plugin: String, origin: String },
}

/// 命令分组：补全排序与帮助分节共用同一组序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommandGroup {
    /// 会话生命周期（new/resume/close/quit）。
    Session,
    /// 模式与引擎（engine/plan/autonomy/permission/model…）。
    Mode,
    /// 上下文（compact/context/usage/retry）。
    Context,
    /// 子代理与任务（agents/jobs）。
    Agents,
    /// 插件（/plugins 与插件注册的命令）。
    Plugins,
    /// 界面与诊断（config/help/doctor/features）。
    Ui,
}

impl CommandGroup {
    /// 帮助/清单里的组标题。
    pub fn label(self) -> std::borrow::Cow<'static, str> {
        use moc_i18n::t;
        match self {
            Self::Session => t!("commands.group.session"),
            Self::Mode => t!("commands.group.mode"),
            Self::Context => t!("commands.group.context"),
            Self::Agents => t!("commands.group.agents"),
            Self::Plugins => t!("commands.group.plugins"),
            Self::Ui => t!("commands.group.ui"),
        }
    }

    /// 跨线传输的机器键（`/commands.json`、日志），与成员名一致的小写形式。
    pub fn key(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Mode => "mode",
            Self::Context => "context",
            Self::Agents => "agents",
            Self::Plugins => "plugins",
            Self::Ui => "ui",
        }
    }
}

/// 参数补全策略（命令名之后的 args 段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgCompletion {
    /// 无参数或自由文本（不补全）。
    None,
    /// 固定候选词。
    Choices(&'static [&'static str]),
    /// 动态候选；前端按种类供给（模型列表、沙盒模式等）。
    Dynamic(DynamicArg),
}

/// 动态参数候选的种类；每个前端自行供给。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicArg {
    /// 沙盒权限模式（按平台能力过滤）。
    SandboxMode,
    /// 可用模型选择器（含思考等级与模型选择器入口）。
    Model,
}

/// 参数填写形态：驱动前端的二级菜单、参数补全、命令胶囊收拢与输入引导。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    /// 自由文本（自然语言：问题、提示、目标原文、执行指令等，留在胶囊外）。
    Text,
    /// 文件或目录路径（非自然语言，纳入命令胶囊）。
    Path,
    /// 固定子命令或枚举候选（见 `choices`，非自然语言，纳入命令胶囊）。
    Choice,
    /// 运行时动态候选（见 `dynamic`），可同时附加静态 `choices`（如 `permission` 的 `clear`，纳入命令胶囊）。
    Dynamic,
    /// 数值参数（如次数、秒数、上限，非自然语言，纳入命令胶囊）。
    Number,
    /// 单个结构化 token 参数（非自然语言，如标识、标签、间隔字面量，纳入命令胶囊）。
    Token,
}

/// 运行时动态参数来源：前端从已有状态实时供给候选与状态标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DynamicSource {
    /// 会话执行权限（`full` / `yolo` / `workspace` / `workspace_only`）。
    SandboxMode,
    /// 当前工作区的 MCP 服务列表。
    McpServer,
    /// 已配置的模型与思考等级选择器（只读，不修改会话模型与模型记忆）。
    Model,
}

/// 命令（或子命令）的执行语义分类：前后端补全、禁态提示与服务端并发/互斥治理共用同一词表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CommandExecutionKind {
    /// 只读观测或纯界面切换（无会话写副作用，不抢主操作槽）。
    ReadOnly,
    /// 会话/进程生命周期控制或运行期干预阀门（如 `/pause`、`/cancel`、`/quit`、`/swarm off`、`/goal pause`）。
    RuntimeControl,
    /// 会话模式或策略配置变更（如 `/plan`、`/model`、`/engine`、`/autonomy`、`/permission`）。
    ConfigMutation,
    /// 独占会话主时间线的写/生成操作（如 `/compact`、`/retry`、`/ask`、`/swarm <task>`、插件命令）。
    MainOperation,
    /// 旁路并发操作（如 `/btw`，不抢主操作槽、不改写主历史）。
    SideChannel,
}

/// 会话级编排/模式冲突标签：声明命令或子动作在何种活跃会话状态下不可触发。
///
/// 前端据此在菜单中置灰原因并在执行前预检，Core 的 `control` 裁决器执行权威强校验，
/// 避免新增模式或命令时出现前后端门控漂移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionConflictTag {
    /// 存在活跃蜂群（`phase != off`）时禁止。
    SwarmActive,
    /// 当前为蜂群成员子会话时禁止。
    SwarmMember,
    /// 蜂群处于规划、待审或暂停态时禁止发起新蜂群任务。
    SwarmStale,
    /// 当前处于持久 Plan 模式（`plan_active == true`）时禁止。
    PlanActive,
    /// 当前存在活跃 Goal（`goal.phase == active`）时禁止。
    GoalActive,
    /// 当前已存在未完成 Goal（`goal.phase != complete`）时禁止创建新目标。
    GoalUnfinished,
    /// 当前存在未收回的 Fusion 搭档（`pending_sidekick`）时禁止。
    FusionPending,
    /// 首条用户消息发出后会话引擎已锁定，禁止切换引擎。
    EngineLocked,
}

/// 会话级正向状态前提标签：声明命令或子动作必须在何种会话条件成立时才可触发。
///
/// 与 [`SessionConflictTag`] 成对表达完整的状态门控矩阵：
/// 冲突表达「什么状态挡住了它」，前提表达「缺少什么状态使它没有操作对象」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionRequirementTag {
    /// 需要已打开的真实会话（非草稿态）。
    Session,
    /// 需要当前会话存在活跃蜂群（`phase != off`）。
    SwarmActive,
    /// 需要当前会话存在蜂群记录（活跃或历史）。
    SwarmPresent,
    /// 需要当前会话存在目标（任意阶段）。
    GoalExists,
    /// 需要当前会话存在未完成目标（可编辑原文）。
    GoalEditable,
    /// 需要当前会话存在活跃目标（可暂停）。
    GoalActive,
    /// 需要当前会话存在已暂停或阻塞的目标（可恢复）。
    GoalResumable,
    /// 需要当前会话处于持久 Plan 模式。
    PlanActive,
    /// 需要当前会话存在可审阅计划。
    PlanPresent,
    /// 需要当前会话已开启 Grill 访谈（`plan_active && grill != off`）。
    GrillActive,
    /// 需要当前会话存在运行中提示或活跃子代理（可暂停）。
    ActiveWork,
}

/// 统一状态门控失败原因（冲突优先于前提缺失）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionGateFailure {
    Conflict(SessionConflictTag),
    MissingRequirement(SessionRequirementTag),
}

/// 前端或内核用来判定冲突与前提标签的会话状态快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionConflictState {
    pub has_session: bool,
    pub swarm_active: bool,
    pub swarm_present: bool,
    pub swarm_member: bool,
    pub swarm_stale: bool,
    pub plan_active: bool,
    pub plan_present: bool,
    pub grill_active: bool,
    pub goal_exists: bool,
    pub goal_active: bool,
    pub goal_unfinished: bool,
    pub goal_resumable: bool,
    pub fusion_pending: bool,
    pub engine_locked: bool,
    pub active_work: bool,
}

impl SessionConflictState {
    /// 判断单个冲突标签在当前快照下是否命中。
    pub fn matches(self, tag: SessionConflictTag) -> bool {
        match tag {
            SessionConflictTag::SwarmActive => self.swarm_active,
            SessionConflictTag::SwarmMember => self.swarm_member,
            SessionConflictTag::SwarmStale => self.swarm_stale,
            SessionConflictTag::PlanActive => self.plan_active,
            SessionConflictTag::GoalActive => self.goal_active,
            SessionConflictTag::GoalUnfinished => self.goal_unfinished,
            SessionConflictTag::FusionPending => self.fusion_pending,
            SessionConflictTag::EngineLocked => self.engine_locked,
        }
    }

    /// 判断单个前提标签在当前快照下是否满足。
    pub fn matches_requirement(self, tag: SessionRequirementTag) -> bool {
        match tag {
            SessionRequirementTag::Session => self.has_session,
            SessionRequirementTag::SwarmActive => self.swarm_active,
            SessionRequirementTag::SwarmPresent => self.swarm_present || self.swarm_active,
            SessionRequirementTag::GoalExists => {
                self.goal_exists || self.goal_active || self.goal_unfinished || self.goal_resumable
            }
            SessionRequirementTag::GoalEditable => {
                self.goal_unfinished || self.goal_active || self.goal_resumable
            }
            SessionRequirementTag::GoalActive => self.goal_active,
            SessionRequirementTag::GoalResumable => self.goal_resumable,
            SessionRequirementTag::PlanActive => self.plan_active,
            SessionRequirementTag::PlanPresent => self.plan_present,
            SessionRequirementTag::GrillActive => self.grill_active,
            SessionRequirementTag::ActiveWork => self.active_work,
        }
    }

    /// 返回冲突声明列表中第一个命中的标签（按固定优先级）。
    pub fn first_conflict(self, tags: &[SessionConflictTag]) -> Option<SessionConflictTag> {
        const ORDER: [SessionConflictTag; 8] = [
            SessionConflictTag::SwarmMember,
            SessionConflictTag::SwarmActive,
            SessionConflictTag::SwarmStale,
            SessionConflictTag::PlanActive,
            SessionConflictTag::GoalActive,
            SessionConflictTag::GoalUnfinished,
            SessionConflictTag::FusionPending,
            SessionConflictTag::EngineLocked,
        ];
        ORDER
            .into_iter()
            .find(|tag| tags.contains(tag) && self.matches(*tag))
    }

    /// 返回前提声明列表中第一个未满足的标签（按固定优先级）。
    pub fn first_missing_requirement(
        self,
        tags: &[SessionRequirementTag],
    ) -> Option<SessionRequirementTag> {
        const ORDER: [SessionRequirementTag; 11] = [
            SessionRequirementTag::Session,
            SessionRequirementTag::SwarmActive,
            SessionRequirementTag::SwarmPresent,
            SessionRequirementTag::PlanActive,
            SessionRequirementTag::PlanPresent,
            SessionRequirementTag::GrillActive,
            SessionRequirementTag::GoalExists,
            SessionRequirementTag::GoalEditable,
            SessionRequirementTag::GoalActive,
            SessionRequirementTag::GoalResumable,
            SessionRequirementTag::ActiveWork,
        ];
        ORDER
            .into_iter()
            .find(|tag| tags.contains(tag) && !self.matches_requirement(*tag))
    }

    /// 统一评估冲突与前提门控：先判冲突，再判前提。
    pub fn check_gate(
        self,
        conflicts: &[SessionConflictTag],
        requires: &[SessionRequirementTag],
    ) -> Option<SessionGateFailure> {
        if let Some(tag) = self.first_conflict(conflicts) {
            return Some(SessionGateFailure::Conflict(tag));
        }
        if let Some(tag) = self.first_missing_requirement(requires) {
            return Some(SessionGateFailure::MissingRequirement(tag));
        }
        None
    }
}

/// 静态枚举或子命令候选声明。
pub struct ParamChoiceSpec {
    /// 填入命令行的字面值（如 `"pause"`、`"dont_ask"`、`"edit"`）。
    pub value: &'static str,
    /// 展示名（空串时直接使用 `value`；若命中 locale key 则翻译，否则原样）。
    pub label: &'static str,
    /// 一句话用途说明（locale key）。
    pub description: &'static str,
    /// 选中该子命令后的后续参数（如 `/goal edit <objective>`、`/mcp reconnect [server]`）。
    pub params: &'static [CommandParamSpec],
    /// 该子命令专属的会话模式冲突声明。
    pub conflicts: &'static [SessionConflictTag],
    /// 该子命令专属的会话正向前提声明。
    pub requires: &'static [SessionRequirementTag],
    /// 该子命令专属的运行中可用性覆写；`None` 表示继承主命令声明。
    pub available_during_task: Option<bool>,
}

/// 命令参数声明（静态定义，跨线边界按当前 locale 展开为 [`CommandParamMeta`]）。
pub struct CommandParamSpec {
    /// 参数标识（英文原文，如 `"path"`、`"question"`、`"action"`、`"mode"`、`"server"`）。
    pub name: &'static str,
    pub kind: ParamKind,
    pub required: bool,
    /// `Choice` 参数是否同时接受任意自由文本（如 `/goal` 既支持子命令也支持直接输入新目标）。
    pub accepts_text: bool,
    /// 参数用途说明（locale key）。
    pub description: &'static str,
    /// 输入框内联占位提示或格式示例（locale key；空串省略）。
    pub placeholder: &'static str,
    /// 可选参数留空时的默认行为说明（locale key；空串省略）。
    pub default_behavior: &'static str,
    /// 留空执行默认分支时的会话模式冲突声明。
    pub default_conflicts: &'static [SessionConflictTag],
    /// 留空执行默认分支时的会话正向前提声明。
    pub default_requires: &'static [SessionRequirementTag],
    /// 留空执行默认分支时的运行中可用性覆写；`None` 表示继承主命令声明。
    pub default_available_during_task: Option<bool>,
    /// 固定子命令或枚举候选。
    pub choices: &'static [ParamChoiceSpec],
    /// 动态候选来源。
    pub dynamic: Option<DynamicSource>,
    /// 当参数按自由文本路径执行（`ParamKind::Text` 或 `accepts_text = true`）时的会话模式冲突声明。
    pub text_conflicts: &'static [SessionConflictTag],
    /// 当参数按自由文本路径执行时的会话正向前提声明。
    pub text_requires: &'static [SessionRequirementTag],
    /// 当参数按自由文本路径执行时的运行中可用性覆写；`None` 表示继承主命令声明。
    pub text_available_during_task: Option<bool>,
}

/// 可序列化的静态枚举 / 子命令候选元数据（内置命令零拷贝借用，插件命令持有所有权）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParamChoiceMeta {
    pub value: Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Cow<'static, str>>,
    pub description: Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<CommandParamMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<SessionConflictTag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<SessionRequirementTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_during_task: Option<bool>,
}

/// 可序列化的结构化参数元数据（内置 `/commands.json` 与插件 `plugin/list` 共用）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandParamMeta {
    pub name: Cow<'static, str>,
    pub kind: ParamKind,
    pub required: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepts_text: bool,
    pub description: Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_behavior: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_conflicts: Vec<SessionConflictTag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_requires: Vec<SessionRequirementTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_available_during_task: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<ParamChoiceMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<DynamicSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_conflicts: Vec<SessionConflictTag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_requires: Vec<SessionRequirementTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_available_during_task: Option<bool>,
}

impl ParamChoiceSpec {
    pub fn meta(&self) -> ParamChoiceMeta {
        ParamChoiceMeta {
            value: Cow::Borrowed(self.value),
            label: optional_text(self.label),
            description: description_text(self.description),
            params: self.params.iter().map(CommandParamSpec::meta).collect(),
            conflicts: self.conflicts.to_vec(),
            requires: self.requires.to_vec(),
            available_during_task: self.available_during_task,
        }
    }
}

impl CommandParamSpec {
    pub fn meta(&self) -> CommandParamMeta {
        CommandParamMeta {
            name: Cow::Borrowed(self.name),
            kind: self.kind,
            required: self.required,
            accepts_text: self.accepts_text,
            description: description_text(self.description),
            placeholder: optional_text(self.placeholder),
            default_behavior: optional_text(self.default_behavior),
            default_conflicts: self.default_conflicts.to_vec(),
            default_requires: self.default_requires.to_vec(),
            default_available_during_task: self.default_available_during_task,
            choices: self.choices.iter().map(ParamChoiceSpec::meta).collect(),
            dynamic: self.dynamic,
            text_conflicts: self.text_conflicts.to_vec(),
            text_requires: self.text_requires.to_vec(),
            text_available_during_task: self.text_available_during_task,
        }
    }
}

/// 命令元数据的可序列化视图：发给非 Rust 前端（WebUI）时剥离 `id` 与
/// `args`（id 是各前端内部分派键，`args` 引用前端自供的动态候选），
/// `flag` 展开为 `config.get` 特性表里的键名，前端按 `features[flag]` 判开关。
/// `usage`/`description`/`params` 在边界翻译为当前 locale 文案。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandMeta {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: std::borrow::Cow<'static, str>,
    pub description: std::borrow::Cow<'static, str>,
    /// [`CommandGroup::key`] 的机器键。
    pub group: &'static str,
    pub execution: CommandExecutionKind,
    pub needs_session: bool,
    pub available_during_task: bool,
    pub available_in_side: bool,
    /// 命令级会话模式冲突标签；命中任一标签时不可执行。
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub conflicts: &'static [SessionConflictTag],
    /// 命令级会话正向前提标签；任一标签未满足时不可执行。
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub requires: &'static [SessionRequirementTag],
    /// 参数开头出现已知斜杠命令时拒绝执行（防止 `/plan /goal ...` 被静默吞成文本参数）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reject_nested_command: bool,
    /// 特性键名（`FeatureSpec::key`）；`None` 表示不受 flag 门控。
    pub flag: Option<&'static str>,
    /// 结构化参数元数据；无参数命令省略。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<CommandParamMeta>,
}

/// 一条内置斜杠命令的元数据。
///
/// `I` 是前端定义的命令 id（通常是一个枚举），分派按它而不是按字符串。
pub struct CommandSpec<I> {
    pub id: I,
    /// 主名，不含 `/`。
    pub name: &'static str,
    /// 别名；同样参与补全与分派（如 `settings → config`、`exit → quit`）。
    pub aliases: &'static [&'static str],
    /// 参数用法提示：locale key（含中文占位的）或字面值（纯英文如 `"[reload]"`），
    /// 经 [`usage_text`] 解析；`""` 表示无参数。
    pub usage: &'static str,
    /// 一句话说明，存 locale key（如 `cli.commands.help.desc`），展示边界经 `t!` 翻译。
    pub description: &'static str,
    pub group: CommandGroup,
    /// 主动作的执行语义分类。
    pub execution: CommandExecutionKind,
    /// 需要活动会话。
    pub needs_session: bool,
    /// 生成中可执行（Codex `available_during_task` / Gemini `isSafeConcurrent`）：
    /// `false` 时前端在提示运行中直接给出提示，而不是让 RPC 撞 SessionBusy。
    pub available_during_task: bool,
    /// 旁支会话（聚焦子代理）里可用（Codex `available_in_side_conversation`）：
    /// `false` 用于切换/卸载当前会话等会破坏聚焦栈的命令。
    pub available_in_side: bool,
    /// 命令级会话模式冲突声明（更细的子命令/文本参数冲突见 `ParamChoiceSpec` 与 `CommandParamSpec`）。
    pub conflicts: &'static [SessionConflictTag],
    /// 命令级会话正向前提声明（更细的子命令/默认/文本分支前提见 `ParamChoiceSpec` 与 `CommandParamSpec`）。
    pub requires: &'static [SessionRequirementTag],
    /// 拒绝在参数首 token 嵌套已知 `/command`（防误把组合命令吞成文本）。
    pub reject_nested_command: bool,
    /// 补全与帮助中隐藏，仍可输入执行。
    pub hidden: bool,
    /// 参数补全策略。
    pub args: ArgCompletion,
    /// 依赖的特性 flag；flag 关闭时命令不出现在补全，执行得到明确提示。
    pub flag: Option<FeatureFlag>,
}

/// `usage` 可能是 locale key 也可能是字面值：命中 catalog 取当前 locale 文案，否则原样。
pub fn usage_text(usage: &'static str) -> std::borrow::Cow<'static, str> {
    if usage.is_empty() {
        std::borrow::Cow::Borrowed(usage)
    } else {
        try_translate(usage).unwrap_or(std::borrow::Cow::Borrowed(usage))
    }
}

/// `description` 一律是 locale key；等价于 `t!`，但键来自运行时数据。
pub fn description_text(key: &'static str) -> std::borrow::Cow<'static, str> {
    try_translate(key).unwrap_or(std::borrow::Cow::Borrowed(key))
}

/// 缺键探测（缺失时返回 `None`，而不像 `t!` 返回原始键名）。
pub fn try_translate(key: &str) -> Option<std::borrow::Cow<'static, str>> {
    moc_i18n::try_t(key)
}

/// 可选文案：空串转为 `None`，非空时优先查 locale 否则原样保留。
fn optional_text(key: &'static str) -> Option<std::borrow::Cow<'static, str>> {
    (!key.is_empty()).then(|| try_translate(key).unwrap_or(std::borrow::Cow::Borrowed(key)))
}

impl<I> CommandSpec<I> {
    /// 跨线元数据视图（见 [`CommandMeta`]）。
    pub fn meta(&self) -> CommandMeta {
        self.meta_with_params(&[])
    }

    /// 跨线元数据视图（附加结构化参数声明）。
    pub fn meta_with_params(&self, params: &'static [CommandParamSpec]) -> CommandMeta {
        CommandMeta {
            name: self.name,
            aliases: self.aliases,
            usage: usage_text(self.usage),
            description: description_text(self.description),
            group: self.group.key(),
            execution: self.execution,
            needs_session: self.needs_session,
            available_during_task: self.available_during_task,
            available_in_side: self.available_in_side,
            conflicts: self.conflicts,
            requires: self.requires,
            reject_nested_command: self.reject_nested_command,
            flag: self.flag.map(|flag| flag.spec().key),
            params: params.iter().map(CommandParamSpec::meta).collect(),
        }
    }
}

/// 插件注册的命令项（[`PluginCommandInfo`] + 宿主插件信息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCommand {
    pub name: String,
    pub description: String,
    pub usage: String,
    pub params: Vec<CommandParamMeta>,
    pub execution: CommandExecutionKind,
    pub available_during_task: bool,
    pub conflicts: Vec<SessionConflictTag>,
    pub requires: Vec<SessionRequirementTag>,
    pub plugin: String,
    pub origin: String,
}

/// [`CommandRegistry::resolve`] 的结果。
///
/// 手动实现 `Clone`/`Copy`/`Debug` 而不 derive：derive 会给 `I` 加上不必要的
/// `Clone`/`Copy`/`Debug` 边界，而这里的字段全是引用，与 `I` 无关。
pub enum CommandRef<'a, I: 'static> {
    Builtin(&'static CommandSpec<I>),
    Plugin(&'a PluginCommand),
}

impl<I> Clone for CommandRef<'_, I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I> Copy for CommandRef<'_, I> {}

impl<I> std::fmt::Debug for CommandRef<'_, I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Builtin(spec) => f.debug_tuple("Builtin").field(&spec.name).finish(),
            Self::Plugin(command) => f.debug_tuple("Plugin").field(command).finish(),
        }
    }
}

/// 文本匹配结果：包含排序优先级（越小越优）与命中字符的码点下标（用于高亮）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMatch {
    /// 匹配层级：
    /// - 0：精确匹配
    /// - 1：前缀匹配
    /// - 2：词边界连续子串匹配
    /// - 3：普通连续子串匹配
    /// - 4：词边界锚定子序列匹配
    pub tier: u8,
    /// 同层级次级排位（越小越优；tier 0/1 恒为 0 以保留原定义顺序）。
    pub secondary: u32,
    /// 命中字符在目标字符串中的 Unicode 码点下标（升序）。
    pub indices: Vec<usize>,
}

/// 将字符串按码点做一一对应的小写折叠，避免多码点展开导致高亮下标偏移。
fn lower_chars(text: &str) -> Vec<char> {
    text.chars()
        .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
        .collect()
}

/// 判定码点位置是否位于词首边界（串首或前一个字符为非字母数字分隔符）。
#[inline]
fn is_word_boundary(chars: &[char], pos: usize) -> bool {
    pos == 0 || !chars[pos - 1].is_alphanumeric()
}

/// 判定码点区间右端是否位于词尾边界（串尾或后一个字符为非字母数字分隔符）。
#[inline]
fn is_word_end(chars: &[char], end: usize) -> bool {
    end >= chars.len() || !chars[end].is_alphanumeric()
}

/// 匹配命令名、别名或参数候选值（大小写不敏感）。
///
/// 层级顺序：精确 (0) > 前缀 (1) > 词边界子串 (2) > 普通子串 (3) > 词边界锚定子序列 (4)。
/// 空查询返回 tier 0 且无高亮下标；子序列要求首字符落在词边界，避免长词中随机字母误撞。
pub fn match_command_text(target: &str, query: &str) -> Option<TextMatch> {
    let q = lower_chars(query);
    if q.is_empty() {
        return Some(TextMatch {
            tier: 0,
            secondary: 0,
            indices: Vec::new(),
        });
    }
    let t = lower_chars(target);
    let m = q.len();
    let n = t.len();
    if m > n {
        return None;
    }

    // 0. 精确匹配 / 1. 前缀匹配（同级 secondary 恒为 0，保持原表顺序）。
    if t[..m] == q[..] {
        return Some(TextMatch {
            tier: u8::from(n != m),
            secondary: 0,
            indices: (0..m).collect(),
        });
    }

    // 2. 词边界连续子串 / 3. 普通连续子串。
    let mut first_substring: Option<usize> = None;
    for pos in 1..=n - m {
        if t[pos..pos + m] == q[..] {
            if is_word_boundary(&t, pos) {
                return Some(TextMatch {
                    tier: 2,
                    secondary: u32::try_from(pos).unwrap_or(u32::MAX),
                    indices: (pos..pos + m).collect(),
                });
            }
            if first_substring.is_none() {
                first_substring = Some(pos);
            }
        }
    }
    if let Some(pos) = first_substring {
        return Some(TextMatch {
            tier: 3,
            secondary: u32::try_from(pos).unwrap_or(u32::MAX),
            indices: (pos..pos + m).collect(),
        });
    }

    // 4. 词边界锚定子序列（仅 m >= 2；m == 1 若存在必然已在前面命中）。
    if m < 2 {
        return None;
    }
    let mut best: Option<(u32, Vec<usize>)> = None;
    for start in 0..=n - m {
        if t[start] != q[0] || !is_word_boundary(&t, start) {
            continue;
        }
        let mut indices = Vec::with_capacity(m);
        indices.push(start);
        let mut cursor = start + 1;
        for &ch in &q[1..] {
            // 优先匹配后续词边界上的相同字符（如 `cp` → `confirm-plan`），否则取首个匹配。
            let mut first_hit = None;
            let mut boundary_hit = None;
            for (offset, &candidate) in t[cursor..].iter().enumerate() {
                let idx = cursor + offset;
                if candidate == ch {
                    if is_word_boundary(&t, idx) {
                        boundary_hit = Some(idx);
                        break;
                    }
                    if first_hit.is_none() {
                        first_hit = Some(idx);
                    }
                }
            }
            let Some(picked) = boundary_hit.or(first_hit) else {
                indices.clear();
                break;
            };
            indices.push(picked);
            cursor = picked + 1;
        }
        if indices.len() != m {
            continue;
        }
        let non_boundary = indices
            .iter()
            .filter(|&&idx| !is_word_boundary(&t, idx))
            .count()
            .min(0xFF) as u32;
        let span = (indices[m - 1] - indices[0]).min(0xFF) as u32;
        let start_u = start.min(0xFF) as u32;
        let secondary = (non_boundary << 16) | (span << 8) | start_u;
        if best.as_ref().is_none_or(|(score, _)| secondary < *score) {
            best = Some((secondary, indices));
        }
    }
    best.map(|(secondary, indices)| TextMatch {
        tier: 4,
        secondary,
        indices,
    })
}

/// 匹配命令或参数描述文本（大小写不敏感，仅做连续子串匹配以防长句误撞）。
///
/// 防噪规则：
/// - 1 字符纯 ASCII 查询不匹配描述（单字母在英文描述中无区分度）；
/// - 2 字符纯 ASCII 查询仅匹配独立完整词（如 `/ui` 命中 `"UI"`，`/an` 不误撞 `"and"`）；
/// - ≥3 字符纯 ASCII 或含非 ASCII（如中文 `/计`、`/计划`）支持词边界优先的连续子串匹配。
pub fn match_description_text(description: &str, query: &str) -> Option<TextMatch> {
    let q = lower_chars(query);
    let m = q.len();
    if m == 0 {
        return None;
    }
    let all_ascii = q.iter().all(char::is_ascii);
    if all_ascii && m == 1 {
        return None;
    }
    let d = lower_chars(description);
    let n = d.len();
    if m > n {
        return None;
    }

    if all_ascii && m == 2 {
        for pos in 0..=n - m {
            if d[pos..pos + m] == q[..]
                && is_word_boundary(&d, pos)
                && is_word_end(&d, pos + m)
            {
                return Some(TextMatch {
                    tier: 2,
                    secondary: u32::try_from(pos).unwrap_or(u32::MAX),
                    indices: (pos..pos + m).collect(),
                });
            }
        }
        return None;
    }

    let mut first_substring: Option<usize> = None;
    for pos in 0..=n - m {
        if d[pos..pos + m] == q[..] {
            if is_word_boundary(&d, pos) {
                return Some(TextMatch {
                    tier: 2,
                    secondary: u32::try_from(pos).unwrap_or(u32::MAX),
                    indices: (pos..pos + m).collect(),
                });
            }
            if first_substring.is_none() {
                first_substring = Some(pos);
            }
        }
    }
    first_substring.map(|pos| TextMatch {
        tier: 3,
        secondary: u32::try_from(pos).unwrap_or(u32::MAX),
        indices: (pos..pos + m).collect(),
    })
}

/// 补全候选：命令名或参数值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandCandidate {
    /// 写入输入框的文本（命令含前导 `/`；参数候选为裸值）。
    pub value: String,
    /// 展示名（别名展示 `/alias`，描述仍指向主命令）。
    pub label: String,
    pub description: String,
    /// 选中后是否追加空格（参数候选为 `false`，后面可能还有自由文本）。
    pub append_space: bool,
    /// 候选来源。
    pub source: CommandSource,
    /// `label` 中命中查询词的字符码点下标（含前导 `/` 偏移，升序）。
    pub label_matches: Vec<usize>,
    /// `description` 中命中查询词的字符码点下标（升序）。
    pub description_matches: Vec<usize>,
}

/// 命令注册表：静态内置表 + 运行时并入的插件命令。
///
/// `I` 是前端的命令 id 类型；同一套查找/补全/门控数据被各前端复用。
pub struct CommandRegistry<I: 'static> {
    builtins: &'static [CommandSpec<I>],
    plugins: Vec<PluginCommand>,
}

// `I` 要 `'static`，因为 builtin 表是 `&'static` 切片、resolve 返回 `&'static CommandSpec`。
impl<I: 'static> CommandRegistry<I> {
    pub fn new(builtins: &'static [CommandSpec<I>]) -> Self {
        Self {
            builtins,
            plugins: Vec::new(),
        }
    }

    /// 用 `plugin/list` 的结果重建动态来源；加载失败的插件不贡献命令。
    pub fn set_plugins(&mut self, plugins: &[PluginInfo]) {
        self.plugins = plugins
            .iter()
            .filter(|plugin| plugin.error.is_none())
            .flat_map(|plugin| {
                plugin
                    .commands
                    .iter()
                    .map(move |command| PluginCommand::from((plugin, command)))
            })
            .collect();
    }

    /// 直接注入插件命令（不经过 `PluginInfo`，测试与窄调用方用）。
    pub fn set_plugin_commands(&mut self, commands: Vec<PluginCommand>) {
        self.plugins = commands;
    }

    pub fn builtins(&self) -> &'static [CommandSpec<I>] {
        self.builtins
    }

    pub fn plugins(&self) -> &[PluginCommand] {
        &self.plugins
    }

    /// 名称（或别名）解析；内置命令优先于同名插件命令。
    pub fn resolve(&self, name: &str) -> Option<CommandRef<'_, I>> {
        let name = name.trim_start_matches('/');
        if let Some(spec) = self
            .builtins
            .iter()
            .find(|spec| spec.name == name || spec.aliases.contains(&name))
        {
            return Some(CommandRef::Builtin(spec));
        }
        self.plugins
            .iter()
            .find(|command| command.name == name)
            .map(CommandRef::Plugin)
    }

    /// 只找内置命令（参数补全需要 spec 的 args 字段）。
    pub fn builtin(&self, name: &str) -> Option<&'static CommandSpec<I>> {
        let name = name.trim_start_matches('/');
        self.builtins
            .iter()
            .find(|spec| spec.name == name || spec.aliases.contains(&name))
    }

    /// 检测参数文本开头是否意外嵌套了另一条已知斜杠命令（如 `/plan /goal ...`）。
    ///
    /// 含额外 `/`（如 `/etc/hosts`）或 `:`（如 `/skill:demo`）的 token 视为路径或技能调用，不误报；
    /// 仅当首 token 为 `/<name>` 且能解析为已注册的内置/插件命令时返回命中的命令名（不含 `/`）。
    pub fn find_nested_command<'a>(&self, text: &'a str) -> Option<&'a str> {
        let token = text.trim_start().split_whitespace().next()?;
        let name = token.strip_prefix('/')?;
        if name.is_empty() || name.contains('/') || name.contains(':') {
            return None;
        }
        self.resolve(name).map(|_| name)
    }

    /// 命令名补全：`query` 是 `/` 之后的部分（不含空格）。
    ///
    /// `visible` 过滤当前上下文不可用的内置命令（`hidden`、flag 关闭、聚焦时不
    /// 可用于旁支、运行中不可用的命令一律不提示——它们执行也只会得到拒绝文案）。
    /// 插件命令没有 spec 元数据可判定，始终可见。
    ///
    /// 匹配与排序规则（大小写不敏感）：
    /// - 空查询保持注册表原序产出全部可见主名与插件命令；
    /// - 非空查询综合匹配主名、别名与命令描述，名称/别名命中严格优先于纯描述命中；
    /// - 同命令主名与别名不重复成行，取命中层级更优者展示（同级时主名优先于别名）；
    /// - 同层级内精确/前缀保持原序，子串/子序列按位置与紧密度排序。
    pub fn complete(
        &self,
        query: &str,
        mut visible: impl FnMut(&CommandSpec<I>) -> bool,
    ) -> Vec<CommandCandidate> {
        if query.is_empty() {
            let mut candidates: Vec<CommandCandidate> = self
                .builtins
                .iter()
                .filter(|spec| !spec.hidden && visible(spec))
                .map(|spec| CommandCandidate {
                    value: format!("/{}", spec.name),
                    label: format!("/{}", spec.name),
                    description: description_text(spec.description).into_owned(),
                    append_space: true,
                    source: CommandSource::Builtin,
                    label_matches: Vec::new(),
                    description_matches: Vec::new(),
                })
                .collect();
            candidates.extend(self.plugins.iter().map(|command| CommandCandidate {
                value: format!("/{}", command.name),
                label: format!("/{}", command.name),
                description: if command.description.is_empty() {
                    moc_i18n::t!("commands.plugin_fallback").into_owned()
                } else {
                    command.description.clone()
                },
                append_space: true,
                source: CommandSource::Plugin {
                    plugin: command.plugin.clone(),
                    origin: command.origin.clone(),
                },
                label_matches: Vec::new(),
                description_matches: Vec::new(),
            }));
            return candidates;
        }

        // 排序键：(来源域 0=名称/别名 1=描述, 匹配层级, 是否别名, 次级分, 原表序号)
        let mut ranked: Vec<((u8, u8, u8, u32, usize), CommandCandidate)> = Vec::new();
        let mut order = 0usize;

        for spec in self.builtins.iter().filter(|spec| !spec.hidden && visible(spec)) {
            let description = description_text(spec.description).into_owned();
            let desc_match = match_description_text(&description, query);

            let mut best_name: Option<((u8, u8, u32), &'static str, Vec<usize>)> =
                match_command_text(spec.name, query).map(|m| {
                    (
                        (m.tier, 0u8, m.secondary),
                        spec.name,
                        m.indices.into_iter().map(|i| i + 1).collect(),
                    )
                });
            for &alias in spec.aliases {
                if let Some(m) = match_command_text(alias, query) {
                    let key = (m.tier, 1u8, m.secondary);
                    if best_name.as_ref().is_none_or(|(best_key, _, _)| key < *best_key) {
                        best_name = Some((
                            key,
                            alias,
                            m.indices.into_iter().map(|i| i + 1).collect(),
                        ));
                    }
                }
            }

            if let Some(((tier, is_alias, secondary), display_name, label_matches)) = best_name {
                let description_matches = desc_match.map(|m| m.indices).unwrap_or_default();
                ranked.push((
                    (0, tier, is_alias, secondary, order),
                    CommandCandidate {
                        value: format!("/{display_name}"),
                        label: format!("/{display_name}"),
                        description,
                        append_space: true,
                        source: CommandSource::Builtin,
                        label_matches,
                        description_matches,
                    },
                ));
            } else if let Some(dm) = desc_match {
                ranked.push((
                    (1, dm.tier, 0, dm.secondary, order),
                    CommandCandidate {
                        value: format!("/{}", spec.name),
                        label: format!("/{}", spec.name),
                        description,
                        append_space: true,
                        source: CommandSource::Builtin,
                        label_matches: Vec::new(),
                        description_matches: dm.indices,
                    },
                ));
            }
            order += 1;
        }

        for command in &self.plugins {
            let description = if command.description.is_empty() {
                moc_i18n::t!("commands.plugin_fallback").into_owned()
            } else {
                command.description.clone()
            };
            let desc_match = match_description_text(&description, query);
            if let Some(m) = match_command_text(&command.name, query) {
                ranked.push((
                    (0, m.tier, 0, m.secondary, order),
                    CommandCandidate {
                        value: format!("/{}", command.name),
                        label: format!("/{}", command.name),
                        description,
                        append_space: true,
                        source: CommandSource::Plugin {
                            plugin: command.plugin.clone(),
                            origin: command.origin.clone(),
                        },
                        label_matches: m.indices.into_iter().map(|i| i + 1).collect(),
                        description_matches: desc_match.map(|dm| dm.indices).unwrap_or_default(),
                    },
                ));
            } else if let Some(dm) = desc_match {
                ranked.push((
                    (1, dm.tier, 0, dm.secondary, order),
                    CommandCandidate {
                        value: format!("/{}", command.name),
                        label: format!("/{}", command.name),
                        description,
                        append_space: true,
                        source: CommandSource::Plugin {
                            plugin: command.plugin.clone(),
                            origin: command.origin.clone(),
                        },
                        label_matches: Vec::new(),
                        description_matches: dm.indices,
                    },
                ));
            }
            order += 1;
        }

        ranked.sort_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, candidate)| candidate).collect()
    }
}

/// 把插件命令转成注册表条目（`plugin/list` 之外的来源复用同一条路径）。
impl From<(&PluginInfo, &PluginCommandInfo)> for PluginCommand {
    fn from((plugin, command): (&PluginInfo, &PluginCommandInfo)) -> Self {
        let conflicts = if command.conflicts.is_empty() {
            vec![SessionConflictTag::SwarmMember]
        } else {
            command.conflicts.clone()
        };
        Self {
            name: command.name.clone(),
            description: command.description.clone(),
            usage: command.usage.clone(),
            params: command.params.clone(),
            execution: command
                .execution
                .unwrap_or(CommandExecutionKind::MainOperation),
            available_during_task: command.available_during_task.unwrap_or(false),
            conflicts,
            requires: command.requires.clone(),
            plugin: plugin.name.clone(),
            origin: plugin.source.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Id {
        Config,
        Quit,
        Ask,
    }

    const SPECS: &[CommandSpec<Id>] = &[
        CommandSpec {
            id: Id::Config,
            name: "config",
            aliases: &["settings"],
            usage: "",
            description: "打开设置",
            group: CommandGroup::Ui,
            execution: CommandExecutionKind::ReadOnly,
            needs_session: false,
            available_during_task: true,
            available_in_side: true,
            conflicts: &[],
            requires: &[],
            reject_nested_command: false,
            hidden: false,
            args: ArgCompletion::None,
            flag: None,
        },
        CommandSpec {
            id: Id::Quit,
            name: "quit",
            aliases: &["exit"],
            usage: "",
            description: "退出",
            group: CommandGroup::Session,
            execution: CommandExecutionKind::RuntimeControl,
            needs_session: false,
            available_during_task: true,
            available_in_side: true,
            conflicts: &[],
            requires: &[],
            reject_nested_command: false,
            hidden: false,
            args: ArgCompletion::None,
            flag: None,
        },
        CommandSpec {
            id: Id::Ask,
            name: "ask",
            aliases: &[],
            usage: "<问题>",
            description: "只读问答",
            group: CommandGroup::Mode,
            execution: CommandExecutionKind::MainOperation,
            needs_session: true,
            available_during_task: true,
            available_in_side: true,
            conflicts: &[SessionConflictTag::SwarmMember],
            requires: &[],
            reject_nested_command: true,
            hidden: true,
            args: ArgCompletion::None,
            flag: None,
        },
    ];

    fn plugin(name: &str, commands: &[&str]) -> PluginInfo {
        PluginInfo {
            name: name.into(),
            version: None,
            description: None,
            source: "project".into(),
            dir: "/tmp".into(),
            tools: Vec::new(),
            commands: commands
                .iter()
                .map(|name| PluginCommandInfo {
                    name: (*name).into(),
                    description: String::new(),
                    usage: String::new(),
                    params: Vec::new(),
                    execution: None,
                    available_during_task: None,
                    conflicts: Vec::new(),
                    requires: Vec::new(),
                })
                .collect(),
            error: None,
        }
    }

    #[test]
    fn resolve_matches_canonical_alias_and_plugin() {
        let mut registry = CommandRegistry::new(SPECS);
        registry.set_plugins(&[plugin("demo", &["deploy", "config"])]);
        // 别名解析到主命令；与插件同名的命令内置优先。
        match registry.resolve("settings") {
            Some(CommandRef::Builtin(spec)) => assert_eq!(spec.id, Id::Config),
            _ => panic!("settings 应解析到 config"),
        }
        match registry.resolve("config") {
            Some(CommandRef::Builtin(spec)) => assert_eq!(spec.id, Id::Config),
            _ => panic!("插件同名命令不得遮蔽内置命令"),
        }
        match registry.resolve("deploy") {
            Some(CommandRef::Plugin(command)) => {
                assert_eq!(command.plugin, "demo");
                assert_eq!(command.execution, CommandExecutionKind::MainOperation);
                assert!(!command.available_during_task);
                assert_eq!(command.conflicts, vec![SessionConflictTag::SwarmMember]);
                assert!(command.requires.is_empty());
            }
            _ => panic!("deploy 应解析到插件命令"),
        }
        assert!(registry.resolve("/quit").is_some(), "前导斜杠可省略");
        assert!(registry.resolve("nothing").is_none());
    }

    #[test]
    fn nested_command_detection_rejects_known_commands_without_false_positives() {
        let mut registry = CommandRegistry::new(SPECS);
        registry.set_plugins(&[plugin("demo", &["deploy"])]);

        assert_eq!(registry.find_nested_command("/ask 查一下"), Some("ask"));
        assert_eq!(registry.find_nested_command("  /exit"), Some("exit"));
        assert_eq!(registry.find_nested_command("/deploy prod"), Some("deploy"));
        // 路径、技能调用与未知词均不得误报。
        assert_eq!(registry.find_nested_command("/etc/hosts"), None);
        assert_eq!(registry.find_nested_command("/ask/foo"), None);
        assert_eq!(registry.find_nested_command("/skill:demo 做事"), None);
        assert_eq!(registry.find_nested_command("/unknown"), None);
        assert_eq!(registry.find_nested_command("普通文本 /ask"), None);
    }

    #[test]
    fn conflict_and_requirement_gates_use_deterministic_priority() {
        let state = SessionConflictState {
            swarm_active: true,
            plan_active: true,
            goal_active: true,
            fusion_pending: true,
            ..SessionConflictState::default()
        };
        assert_eq!(
            state.first_conflict(&[
                SessionConflictTag::GoalActive,
                SessionConflictTag::SwarmActive,
                SessionConflictTag::PlanActive,
            ]),
            Some(SessionConflictTag::SwarmActive)
        );
        assert_eq!(
            state.first_conflict(&[SessionConflictTag::SwarmMember]),
            None
        );

        let draft_plan = SessionConflictState {
            plan_active: true,
            ..SessionConflictState::default()
        };
        assert_eq!(
            draft_plan.check_gate(
                &[SessionConflictTag::PlanActive],
                &[SessionRequirementTag::SwarmActive]
            ),
            Some(SessionGateFailure::Conflict(SessionConflictTag::PlanActive))
        );
        assert_eq!(
            draft_plan.check_gate(&[], &[SessionRequirementTag::SwarmActive]),
            Some(SessionGateFailure::MissingRequirement(
                SessionRequirementTag::SwarmActive
            ))
        );
    }

    #[test]
    fn complete_lists_canonical_and_alias_candidates() {
        let mut registry = CommandRegistry::new(SPECS);
        registry.set_plugins(&[plugin("demo", &["deploy"])]);
        // hidden 的 /ask 不出候选；主名命中时别名不重复成行（/config、/quit）。
        let values: Vec<_> = registry
            .complete("", |_| true)
            .into_iter()
            .map(|candidate| candidate.value)
            .collect();
        assert_eq!(values, ["/config", "/quit", "/deploy"]);

        // visible 只过滤内置命令（插件命令无 spec 元数据，始终可见）。
        let values: Vec<_> = registry
            .complete("", |spec| spec.id == Id::Config)
            .into_iter()
            .map(|candidate| candidate.value)
            .collect();
        assert_eq!(values, ["/config", "/deploy"]);

        // 主名不匹配、别名匹配时给别名候选。
        assert!(registry.complete("se", |_| true)[0].value == "/settings");
        assert!(registry.complete("ex", |_| true)[0].value == "/exit");
        assert!(registry.complete("zzz", |_| true).is_empty());
    }

    #[test]
    fn complete_supports_fuzzy_case_insensitive_and_description_matching() {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum RichId {
            ConfirmPlan,
            Plan,
            Compact,
            Config,
            DebugInfo,
        }

        const RICH_SPECS: &[CommandSpec<RichId>] = &[
            CommandSpec {
                id: RichId::ConfirmPlan,
                name: "confirm-plan",
                aliases: &[],
                usage: "",
                description: "重新打开当前待审计划",
                group: CommandGroup::Mode,
                execution: CommandExecutionKind::ReadOnly,
                needs_session: false,
                available_during_task: true,
                available_in_side: true,
                conflicts: &[],
                requires: &[],
                reject_nested_command: false,
                hidden: false,
                args: ArgCompletion::None,
                flag: None,
            },
            CommandSpec {
                id: RichId::Plan,
                name: "plan",
                aliases: &[],
                usage: "",
                description: "进入或退出 plan 模式",
                group: CommandGroup::Mode,
                execution: CommandExecutionKind::ConfigMutation,
                needs_session: false,
                available_during_task: true,
                available_in_side: true,
                conflicts: &[],
                requires: &[],
                reject_nested_command: false,
                hidden: false,
                args: ArgCompletion::None,
                flag: None,
            },
            CommandSpec {
                id: RichId::Compact,
                name: "compact",
                aliases: &[],
                usage: "",
                description: "压缩当前上下文",
                group: CommandGroup::Context,
                execution: CommandExecutionKind::MainOperation,
                needs_session: false,
                available_during_task: true,
                available_in_side: true,
                conflicts: &[],
                requires: &[],
                reject_nested_command: false,
                hidden: false,
                args: ArgCompletion::None,
                flag: None,
            },
            CommandSpec {
                id: RichId::Config,
                name: "config",
                aliases: &["settings"],
                usage: "",
                description: "Open Settings: UI and models",
                group: CommandGroup::Ui,
                execution: CommandExecutionKind::ReadOnly,
                needs_session: false,
                available_during_task: true,
                available_in_side: true,
                conflicts: &[],
                requires: &[],
                reject_nested_command: false,
                hidden: false,
                args: ArgCompletion::None,
                flag: None,
            },
            CommandSpec {
                id: RichId::DebugInfo,
                name: "debuginfo",
                aliases: &[],
                usage: "",
                description: "Show stats and compaction count",
                group: CommandGroup::Ui,
                execution: CommandExecutionKind::ReadOnly,
                needs_session: false,
                available_during_task: true,
                available_in_side: true,
                conflicts: &[],
                requires: &[],
                reject_nested_command: false,
                hidden: false,
                args: ArgCompletion::None,
                flag: None,
            },
        ];

        let registry = CommandRegistry::new(RICH_SPECS);

        // 1. `/an` 连续子串联想 `/plan` 与 `/confirm-plan`，位置更靠前的 `/plan` 排在前面，且不误撞英文描述里的 `and`。
        let an = registry.complete("an", |_| true);
        let an_values: Vec<&str> = an.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(an_values, ["/plan", "/confirm-plan"]);
        assert_eq!(an[0].label_matches, vec![3, 4]);
        assert_eq!(an[1].label_matches, vec![11, 12]);

        // 2. 大小写不敏感：`/PL` 命中 `/plan`（前缀）优先于 `/confirm-plan`（词边界子串）。
        let pl = registry.complete("PL", |_| true);
        assert_eq!(
            pl.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
            ["/plan", "/confirm-plan"]
        );
        assert_eq!(pl[0].label_matches, vec![1, 2]);
        assert_eq!(pl[1].label_matches, vec![9, 10]);

        // 3. 词边界子序列缩写：`/cp` 同时命中 `/confirm-plan`（双词首优先）与 `/compact`。
        let cp = registry.complete("cp", |_| true);
        assert_eq!(
            cp.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
            ["/confirm-plan", "/compact"]
        );
        assert_eq!(cp[0].label_matches, vec![1, 9]);
        assert_eq!(cp[1].label_matches, vec![1, 4]);

        // 4. 非词边界起点的散落子序列不误撞（如 `/go` 不撞 `debu[g]inf[o]`）。
        assert!(registry.complete("go", |_| true).is_empty());

        // 5. 描述搜索：中文子串 `/压缩`、英文关键词 `/models` 与 2 字符独立词 `/ui` 均命中并给出高亮下标。
        let zh = registry.complete("压缩", |_| true);
        assert_eq!(
            zh.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
            ["/compact"]
        );
        assert_eq!(zh[0].description_matches, vec![0, 1]);

        let ui = registry.complete("ui", |_| true);
        assert_eq!(
            ui.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
            ["/config"]
        );
        assert_eq!(ui[0].description_matches, vec![15, 16]);

        // 6. 名称命中严格优先于描述命中：`/compact` 时 `/compact` 在前、描述含 `compaction` 的 `/debuginfo` 在后。
        let compact = registry.complete("compact", |_| true);
        assert_eq!(
            compact.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
            ["/compact", "/debuginfo"]
        );
    }

    #[test]
    fn failed_plugins_contribute_no_commands() {
        let mut broken = plugin("broken", &["oops"]);
        broken.error = Some("load failed".into());
        let mut registry = CommandRegistry::new(SPECS);
        registry.set_plugins(&[broken]);
        assert!(registry.plugins().is_empty());
        assert!(registry.resolve("oops").is_none());
    }
}
