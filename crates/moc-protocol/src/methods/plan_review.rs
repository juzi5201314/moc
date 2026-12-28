//! 独立计划审查。快照只携带摘要，逐轮论据按需读取。
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanReviewPhase {
    Reviewing,
    Revising,
    Verifying,
    Arbitrating,
    CheckingImpossibility,
    Passed,
    Impossible,
    Cancelled,
    Failed,
    Suspended,
}

impl PlanReviewPhase {
    pub fn running(self) -> bool {
        matches!(
            self,
            Self::Reviewing
                | Self::Revising
                | Self::Verifying
                | Self::Arbitrating
                | Self::CheckingImpossibility
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PlanSeverity {
    P0,
    P1,
    P2,
    P3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanDisposition {
    Open,
    Resolved,
    Dismissed,
    Suggested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanFinding {
    pub id: String,
    pub severity: PlanSeverity,
    pub disposition: PlanDisposition,
    pub title: String,
    pub problem: String,
    pub evidence: String,
    pub impact: String,
    pub recommendation: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub source: Option<String>,
    pub source_line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanImpossibility {
    pub goal: String,
    pub proof: String,
    pub alternatives: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanImpossible {
    pub review_id: String,
    pub planner: PlanImpossibility,
    pub reviewer: PlanImpossibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanReviewSummary {
    pub review_id: String,
    pub base_plan_id: Option<String>,
    pub plan_id: Option<String>,
    pub phase: PlanReviewPhase,
    pub model: String,
    /// 本轮审查者或仲裁者的子会话，可用 observe 订阅。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 运行中的工具、供应商排队或重试提示，不覆盖已提交的轮次结论。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    pub round: u32,
    pub started_at_ms: u64,
    pub elapsed_ms: u64,
    pub tokens: u64,
    pub cost_microusd: Option<u64>,
    pub open: u32,
    pub resolved: u32,
    pub suggestions: u32,
    pub detail: String,
    pub impossible: Option<PlanImpossible>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanReviewRound {
    pub plan_id: Option<String>,
    pub round: u32,
    pub summary: String,
    pub findings: Vec<PlanFinding>,
    pub limitations: Vec<String>,
    pub response: Option<String>,
    pub arbitration: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanReview {
    pub summary: PlanReviewSummary,
    pub focus: Option<String>,
    pub rounds: Vec<PlanReviewRound>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanReviewParams {
    pub session_id: String,
    pub plan_id: String,
    #[serde(default)]
    pub focus: Option<String>,
    /// 仅覆盖本次审查（含复核与仲裁），省略时使用 plan_reviewer 角色配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanReviewCancelParams {
    pub session_id: String,
    pub review_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanReviewsParams {
    pub session_id: String,
    #[serde(default)]
    pub plan_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionPlanReviewsResult {
    pub reviews: Vec<PlanReview>,
}

macro_rules! client_method {
    ($method:ident, $name:literal, $params:ty, $result:ty) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct $method;
        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = $params;
            type Result = $result;
            crate::method::json_codec!();
        }
        impl ClientRequest for $method {}
    };
}

client_method!(
    SessionPlanReview,
    "session/plan_review",
    SessionPlanReviewParams,
    PlanReviewSummary
);
client_method!(
    SessionPlanReviewCancel,
    "session/plan_review_cancel",
    SessionPlanReviewCancelParams,
    crate::Empty
);
client_method!(
    SessionPlanReviews,
    "session/plan_reviews",
    SessionPlanReviewsParams,
    SessionPlanReviewsResult
);
