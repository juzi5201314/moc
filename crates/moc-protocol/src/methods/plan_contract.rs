//! 任务契约扩展独立于旧客户端严格解码的计划信息。
use super::{GrillDecision, PlanAcceptance, PlanReviewAction};
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

#[derive(Debug, Copy, Default, Hash, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanStrategy {
    #[default]
    Normal,
    Boost,
    Swarm,
    Turbo,
}
impl PlanStrategy {
    pub const ALL: [Self; 4] = [Self::Normal, Self::Boost, Self::Swarm, Self::Turbo];
    pub fn parse_prefix(text: &str) -> (Option<Self>, &str) {
        let text = text.trim_start();
        let (prefix, body) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        if prefix == "--" {
            return (None, body);
        }
        if let Some(flag) = prefix.strip_prefix("--")
            && let Some(strategy) = Self::ALL.into_iter().find(|s| s.flag() == flag)
        {
            return (Some(strategy), body.trim_start());
        }
        (None, text)
    }
    pub fn flag(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Boost => "boost",
            Self::Swarm => "swarm",
            Self::Turbo => "turbo",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Boost => "Boost",
            Self::Swarm => "Swarm",
            Self::Turbo => "Turbo",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanContract {
    pub source_session_id: String,
    pub plan_id: String,
    pub version: u32,
    pub planning_strategy: PlanStrategy,
    pub recommended_execution_strategy: PlanStrategy,
    pub requirements: String,
    pub decisions: Vec<GrillDecision>,
    pub acceptance: Vec<PlanAcceptance>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanApproval {
    pub contract: PlanContract,
    pub snapshot: String,
    pub risk: Option<PlanReviewAction>,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanRunStatus {
    Starting,
    Running,
    Verifying,
    Paused,
    Completed,
    Cancelled,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    Pending,
    Passed,
    Failed,
    Blocked,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanCheckResult {
    pub status: PlanItemStatus,
    pub observation: String,
    pub evidence: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanRun {
    pub run_id: String,
    pub target_session_id: String,
    pub approval: PlanApproval,
    pub strategy: PlanStrategy,
    pub status: PlanRunStatus,
    pub results: Vec<PlanCheckResult>,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanResearch {
    pub round: String,
    pub strategy: PlanStrategy,
    pub assignment: String,
    pub reports: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanContractParams {
    pub session_id: String,
    #[serde(default)]
    pub plan_ids: Vec<String>,
}
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionPlanContractResult {
    pub sequence: u64,
    pub planning_strategy: PlanStrategy,
    pub approvals: Vec<PlanApproval>,
    pub run: Option<PlanRun>,
    pub research: Option<PlanResearch>,
    pub available: Vec<PlanStrategy>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPlanContract;
impl Method for SessionPlanContract {
    const NAME: &'static str = "session/plan_contract";
    type Params = SessionPlanContractParams;
    type Result = SessionPlanContractResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionPlanContract {}
