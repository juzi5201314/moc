//! 一次性的串行代理接力。控制请求绑定根任务，避免迟到的取消影响新任务。
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoostStart;
impl Method for BoostStart {
    const NAME: &'static str = "boost/start";
    type Params = BoostStartParams;
    type Result = super::PromptResult;
    crate::method::json_codec!();
}
impl ClientRequest for BoostStart {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoostAbandon;
impl Method for BoostAbandon {
    const NAME: &'static str = "boost/abandon";
    type Params = BoostAbandonParams;
    type Result = crate::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for BoostAbandon {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoostStartParams {
    pub session_id: String,
    pub input: Vec<super::InputPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoostAbandonParams {
    pub session_id: String,
    pub task_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BoostKind {
    Code,
    Investigate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BoostPhase {
    Route,
    Work,
    Improve,
    Verify,
    Answer,
}

/// 只展示当前轮次，报告和模型上下文不随每次更新重复发送。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoostSummary {
    pub task_id: String,
    pub phase: BoostPhase,
    pub round: u32,
    pub max_rounds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<BoostKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub improver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended: Option<String>,
}
