//! 并行候选、独立验收与单次交付。详情按需拉取，不在通知中携带补丁。
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy)]
pub struct TurboStart;
impl Method for TurboStart {
    const NAME: &'static str = "turbo/start";
    type Params = TurboStartParams;
    type Result = super::PromptResult;
    crate::method::json_codec!();
}
impl ClientRequest for TurboStart {}

#[derive(Debug, Clone, Copy)]
pub struct TurboView;
impl Method for TurboView {
    const NAME: &'static str = "turbo/view";
    type Params = TurboViewParams;
    type Result = TurboViewResult;
    crate::method::json_codec!();
}
impl ClientRequest for TurboView {}

#[derive(Debug, Clone, Copy)]
pub struct TurboControl;
impl Method for TurboControl {
    const NAME: &'static str = "turbo/control";
    type Params = TurboControlParams;
    type Result = crate::Empty;
    crate::method::json_codec!();
}
impl ClientRequest for TurboControl {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TurboStartParams {
    pub session_id: String,
    pub input: Vec<super::InputPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TurboViewParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TurboControlParams {
    pub session_id: String,
    pub task_id: String,
    pub version: u64,
    pub action: TurboAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurboAction {
    Choose { candidate: String },
    Abandon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TurboViewResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turbo: Option<TurboSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TurboSelection {
    #[default]
    Best,
    FirstVerified,
    Manual,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TurboPhase {
    #[default]
    Planning,
    Running,
    Choosing,
    Integrating,
    Paused,
    Delivered,
    Abandoned,
}

impl TurboPhase {
    pub fn active(self) -> bool {
        !matches!(self, Self::Delivered | Self::Abandoned)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TurboStatus {
    Queued,
    Working,
    Ready,
    Testing,
    Passed,
    Failed,
    Cancelled,
    Selected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TurboCandidate {
    pub id: String,
    pub group: String,
    pub direction: String,
    pub model: String,
    pub status: TurboStatus,
    pub attempt: u32,
    pub tests: u32,
    pub files: u32,
    pub reason: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TurboSummary {
    pub task_id: String,
    pub version: u64,
    pub revision: u64,
    pub phase: TurboPhase,
    pub selection: TurboSelection,
    pub candidates: Vec<TurboCandidate>,
    pub message: String,
    pub started_ms: u64,
    pub elapsed_ms: u64,
    pub wait_ms: u64,
    pub verification_ms: u64,
    pub tokens: u64,
}
