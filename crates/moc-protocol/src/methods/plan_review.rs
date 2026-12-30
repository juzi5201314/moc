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
    NeedsInput,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanCheckStatus {
    Pending,
    Verified,
    Dismissed,
    Acceptance,
    NeedsInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanCheckScope {
    Fact,
    Implementation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanAcceptance {
    pub line: u32,
    pub step: String,
    pub expected: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanCheck {
    pub id: String,
    pub scope: PlanCheckScope,
    pub claim: String,
    pub impact: String,
    pub status: PlanCheckStatus,
    pub basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<PlanAcceptance>,
    /// 复核时提出外部依赖，只有仲裁者能将其确认为用户阻塞。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanEvidenceKind {
    Source,
    Probe,
    Change,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanEvidence {
    pub id: String,
    pub kind: PlanEvidenceKind,
    pub method: String,
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternative: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanCheckCounts {
    pub pending: u32,
    pub verified: u32,
    pub dismissed: u32,
    pub acceptance: u32,
    pub needs_input: u32,
}

/// 在用户打开确认时冻结；即使同版计划被拒绝再恢复，原操作也会失效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanReviewAction {
    pub session_id: String,
    pub plan_id: String,
    pub version: u32,
    pub submission: String,
    pub checkpoint: String,
    pub review_id: String,
    pub round: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanReviewSupplement {
    pub action: PlanReviewAction,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanReviewInput {
    pub ids: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanReviewRecovery {
    LegacyLimitations,
    FromChild,
    Unavailable,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<PlanCheckCounts>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<PlanCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<PlanEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplement: Option<PlanReviewInput>,
    pub response: Option<String>,
    pub arbitration: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanReview {
    pub summary: PlanReviewSummary,
    pub focus: Option<String>,
    pub rounds: Vec<PlanReviewRound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PlanReviewAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<PlanReviewRecovery>,
    /// 仅当原交接仍可继续时显示恢复入口；终止裁决和旧验证失败必须重审。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_resume: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplement: Option<PlanReviewSupplement>,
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
    /// 当前项目新审查的默认模型（含思考等级）；`inherit` 表示跟随主会话，Fusion 取 Lead。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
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
