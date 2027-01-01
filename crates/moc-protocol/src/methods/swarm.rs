//! 蜂群协议。控制请求绑定群与草案版本；看板查询不推进任何模型的收件游标。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{InputPart, ModelUsageSummary, PromptResult};
use crate::method::{ClientRequest, Method};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmStart;
impl Method for SwarmStart {
    const NAME: &'static str = "swarm/start";
    type Params = SwarmStartParams;
    type Result = PromptResult;
    crate::method::json_codec!();
}
impl ClientRequest for SwarmStart {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmControl;
impl Method for SwarmControl {
    const NAME: &'static str = "swarm/control";
    type Params = SwarmControlParams;
    type Result = SwarmViewResult;
    crate::method::json_codec!();
}
impl ClientRequest for SwarmControl {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmView;
impl Method for SwarmView {
    const NAME: &'static str = "swarm/view";
    type Params = SwarmViewParams;
    type Result = SwarmViewResult;
    crate::method::json_codec!();
}
impl ClientRequest for SwarmView {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmMessages;
impl Method for SwarmMessages {
    const NAME: &'static str = "swarm/messages";
    type Params = SwarmMessagesParams;
    type Result = SwarmMessagesResult;
    crate::method::json_codec!();
}
impl ClientRequest for SwarmMessages {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmStartParams {
    pub session_id: String,
    pub input: Vec<InputPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SwarmKind {
    Explore,
    Execute,
    Review,
    Verify,
    Docs,
    Browser,
    Monitor,
}

impl SwarmKind {
    pub const ALL: [Self; 7] = [
        Self::Explore,
        Self::Execute,
        Self::Review,
        Self::Verify,
        Self::Docs,
        Self::Browser,
        Self::Monitor,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::Execute => "execute",
            Self::Review => "review",
            Self::Verify => "verify",
            Self::Docs => "docs",
            Self::Browser => "browser",
            Self::Monitor => "monitor",
        }
    }

    pub fn auxiliary(self) -> bool {
        matches!(self, Self::Monitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SwarmPhase {
    Planning,
    Pending,
    Running,
    Complete,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SwarmStatus {
    Working,
    Waiting,
    Stopped,
    Killed,
}

/// 随会话通知一起下发；关闭看板时不需要再拉名册。人数包含协调者和辅助成员。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmPulse {
    pub members: usize,
    pub working: usize,
    pub queued: usize,
    pub interrupted: usize,
    /// 未移除的非辅助工蜂数量；历史日志未记录该字段时为 `None`，冷投影按 `members > 1` 回退。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmSummary {
    pub root_id: String,
    pub swarm_id: String,
    pub phase: SwarmPhase,
    pub title: String,
    pub revision: u64,
    pub version: u64,
    pub head: u64,
    pub paused: bool,
    pub automatic: bool,
    #[serde(default)]
    pub pulse: SwarmPulse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmControlParams {
    pub session_id: String,
    pub swarm_id: String,
    pub version: u64,
    pub action: SwarmAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SwarmAction {
    Approve,
    Revise {
        feedback: String,
    },
    Cancel,
    Off,
    Model {
        name: String,
        model: String,
    },
    /// 精确成员名，不展开组名。先整批登记下轮模型，再仅恢复选中的中断工作。
    Batch {
        names: Vec<String>,
        model: Option<String>,
        resume: bool,
    },
    /// 精确成员名（不含协调者）。挂起选中成员并在途取消保存进度，不影响其他成员。
    BatchPause {
        names: Vec<String>,
    },
    /// 精确成员名（不含协调者）。整批校验后移除并取消对应子会话。
    BatchKill {
        names: Vec<String>,
    },
    KindModel {
        kind: SwarmKind,
        model: String,
    },
    DecideModel {
        name: String,
        accept: bool,
    },
    Kill {
        name: String,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    SwarmAction,
    tag = "type",
    deny_unknown = true,
    variants = [
        "approve" => Approve,
        "revise" => Revise { feedback: req },
        "cancel" => Cancel,
        "off" => Off,
        "model" => Model { name: req, model: req },
        "batch" => Batch { names: req, model: opt, resume: req },
        "batch_pause" => BatchPause { names: req },
        "batch_kill" => BatchKill { names: req },
        "kind_model" => KindModel { kind: req, model: req },
        "decide_model" => DecideModel { name: req, accept: req },
        "kill" => Kill { name: req },
    ]
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmViewParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmViewResult {
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<SwarmBoard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmBoard {
    pub summary: SwarmSummary,
    pub goal: String,
    /// 可选的一句话目标副标题，供总览 Goal 卡片简洁展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_summary: Option<String>,
    /// 可选的分组（Thread）一句话目标摘要（键为 `group` 名），供总览 Thread 卡片直接展示。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_summaries: BTreeMap<String, String>,
    pub members: Vec<SwarmMember>,
    pub channels: Vec<SwarmChannel>,
    pub models: BTreeMap<String, String>,
    /// 当前项目可供按类型选模的全局角色引用（如 `role:explore`），只在看板查询时填充。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_roles: Vec<String>,
    pub warnings: Vec<String>,
    pub decisions: Vec<SwarmEvidence>,
    /// 只读投影的最近几条消息摘要，不参与已读游标。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<SwarmEvidence>,
    pub max_members: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmChannel {
    pub name: String,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmMember {
    pub name: String,
    /// 协调者没有任务类型；首批草案的任务成员在批准前没有会话。
    pub kind: Option<SwarmKind>,
    pub session_id: Option<String>,
    pub recruiter: String,
    pub group: String,
    /// 群内稳定任务标识；缺省沿用共享检出。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// 可选的一句话短任务标题，用于总览与成员列表，避免直接截断长简报。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub brief: String,
    pub writes: Vec<String>,
    pub dependencies: String,
    pub acceptance: String,
    pub fork: Option<String>,
    pub channels: Vec<String>,
    pub model: String,
    pub source: String,
    pub next_model: Option<String>,
    pub proposed_model: Option<String>,
    pub status: SwarmStatus,
    #[serde(default)]
    pub done: bool,
    pub reason: Option<String>,
    pub suspended: bool,
    #[serde(default)]
    pub queued: bool,
    pub activity: Option<String>,
    /// 只读投影的该成员最近一条有效发帖摘要与序号，不推进已读游标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post: Option<SwarmEvidence>,
    pub steps: u64,
    pub tokens: u64,
    pub posts: u64,
    pub unread: u64,
    pub processed: u64,
    pub waiting_since: u64,
    pub mentions_only: bool,
}

/// 本群的会话用量子集，不与整棵会话树的合计相加。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmUsage {
    pub swarm_id: String,
    pub total: ModelUsageSummary,
    pub members: Vec<SwarmMemberUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmMemberUsage {
    pub name: String,
    pub total: ModelUsageSummary,
    /// 按实际计费模型分开，换模前的请求仍按原价计算。
    pub models: Vec<ModelUsageSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmEvidence {
    pub seq: u64,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct SwarmMessagesParams {
    pub session_id: String,
    pub swarm_id: String,
    pub before: Option<u64>,
    pub since: Option<u64>,
    pub seq: Option<u64>,
    pub limit: Option<usize>,
    pub channel: Option<String>,
    pub author: Option<String>,
    pub recipient: Option<String>,
    pub search: Option<String>,
    pub screenshots: bool,
    pub export: Option<SwarmReplay>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmReplay {
    pub realtime: bool,
    pub speed: u8,
    pub broadcast: bool,
    pub hide_idle: bool,
    pub hive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmMessagesResult {
    pub summary: SwarmSummary,
    pub messages: Vec<SwarmMessage>,
    pub more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gif: Option<String>,
    /// 同时指定 screenshots 与 seq 才返回这条消息对应的已验证位图。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SwarmMessage {
    pub seq: u64,
    pub at_ms: u64,
    pub author: String,
    pub channel: String,
    pub text: String,
    pub control: bool,
    pub recipients: Vec<String>,
    pub broadcast: bool,
    pub screenshot: Option<String>,
    /// 是否为成员启动时的自动简报帖；历史日志未记录该字段时默认为 `false`。
    #[serde(default)]
    pub brief: bool,
}

/// 蜂群调度器唤醒成员的投递类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SwarmWakeKind {
    /// 消息板有新帖或点名，需要通过 `read_board` 审阅后处理。
    Board,
    /// 成员首次开工的初始简报。
    Brief,
    /// 调度器或监控员下达的内部指令（草案退回修订、停滞核查等）。
    Task,
}

/// 蜂群唤醒消息的结构化元信息；随 transcript 持久化并用于模型包装与前端活动行展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmWakeMeta {
    pub swarm_id: String,
    pub kind: SwarmWakeKind,
    /// 唤醒时刻消息板的最新帖序号；`board` 类型必填，便于前端跳转对应帖。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<u64>,
}

impl SwarmWakeMeta {
    /// 为模型上下文包装明确的系统边界，避免在无 `developer` 角色的协议中被当成人类输入。
    pub fn context_text(&self, body: &str) -> String {
        let kind = match self.kind {
            SwarmWakeKind::Board => "board",
            SwarmWakeKind::Brief => "brief",
            SwarmWakeKind::Task => "task",
        };
        match self.head {
            Some(head) => {
                format!("<swarm-wake kind=\"{kind}\" head=\"{head}\">\n{body}\n</swarm-wake>")
            }
            None => format!("<swarm-wake kind=\"{kind}\">\n{body}\n</swarm-wake>"),
        }
    }
}
