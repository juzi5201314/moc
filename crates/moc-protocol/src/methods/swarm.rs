//! 蜂群协议。控制请求绑定群与草案版本；看板查询不推进任何模型的收件游标。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{InputPart, PromptResult};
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
    Narrator,
}

impl SwarmKind {
    pub const ALL: [Self; 8] = [
        Self::Explore,
        Self::Execute,
        Self::Review,
        Self::Verify,
        Self::Docs,
        Self::Browser,
        Self::Monitor,
        Self::Narrator,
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
            Self::Narrator => "narrator",
        }
    }

    pub fn auxiliary(self) -> bool {
        matches!(self, Self::Monitor | Self::Narrator)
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SwarmAction {
    Approve,
    Revise { feedback: String },
    Cancel,
    Off,
    Model { name: String, model: String },
    KindModel { kind: SwarmKind, model: String },
    DecideModel { name: String, accept: bool },
    Kill { name: String },
    Narrator { enabled: bool },
    Feedback { text: String, save_default: bool },
}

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
    pub members: Vec<SwarmMember>,
    pub channels: Vec<SwarmChannel>,
    pub models: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    pub decisions: Vec<SwarmEvidence>,
    pub max_members: usize,
    pub preferences: String,
    pub feedback: String,
    pub narrator_error: Option<String>,
    pub narration: Option<SwarmNarration>,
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
    pub reason: Option<String>,
    pub suspended: bool,
    pub activity: Option<String>,
    pub steps: u64,
    pub tokens: u64,
    pub posts: u64,
    pub unread: u64,
    pub processed: u64,
    pub waiting_since: u64,
    pub mentions_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmEvidence {
    pub seq: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SwarmNarration {
    pub through: u64,
    pub overview: String,
    pub threads: Vec<SwarmEvidence>,
    pub receipt: String,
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
}
