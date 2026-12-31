//! 计划方法（批准 / 批注修订 / 版本 diff）与计划 DTO。

use serde::{Deserialize, Serialize};

use super::diff::ToolDiff;
use super::session::SessionEngine;
use crate::method::{ClientRequest, Method};

/// Plan 模式下的 Grill 访谈强度。
///
/// 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
/// 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GrillIntensity {
    #[default]
    Off,
    Quick,
    Balanced,
    Deep,
}

impl GrillIntensity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quick => "quick",
            Self::Balanced => "balanced",
            Self::Deep => "deep",
        }
    }

    pub const fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }

    pub const fn is_active(self) -> bool {
        !self.is_off()
    }

    /// 供快捷键循环切换：`off → quick → balanced → deep → off`。
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Quick,
            Self::Quick => Self::Balanced,
            Self::Balanced => Self::Deep,
            Self::Deep => Self::Off,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "quick" => Some(Self::Quick),
            "balanced" => Some(Self::Balanced),
            "deep" => Some(Self::Deep),
            _ => None,
        }
    }
}

/// 一条已拍板的访谈/计划决策短签（供前端单行决策面包屑展示）。
///
/// `topic` 与 `value` 严格为 1–2 个词的凝练短签（如 `Storage` / `SQLite`），
/// 绝不放完整句子；完整原问题与原回答保存在 `question` / `answer` 中供悬停或展开查阅。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GrillDecision {
    /// 对应 `ask` 问题 ID，作为去重与后续凝练回填的键。
    pub id: String,
    /// 1–2 词主题短签。
    pub topic: String,
    /// 1–2 词结论短签。
    pub value: String,
    /// 完整原问题正文。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// 完整用户回答正文。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub answer: String,
}

/// `session/set_grill`：实时切换当前 Plan 会话的 Grill 访谈强度。
///
/// 运行中（包括等待 `ask` 作答或模型工具探索期间）均可免提示锁调用，下一次模型轮次即时生效。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionSetGrill;

impl Method for SessionSetGrill {
    const NAME: &'static str = "session/set_grill";
    type Params = SessionSetGrillParams;
    type Result = super::session::SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionSetGrill {}

/// `session/set_grill` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSetGrillParams {
    pub session_id: String,
    pub intensity: GrillIntensity,
    /// 当会话尚未进入持久 Plan 模式且 `intensity != Off` 时，在单次 RPC 内原子切入 Plan 再设置强度；
    /// 任一校验失败时零副作用（不残留 `plan_active = true`）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enter_plan: bool,
}

/// `session/plan_mode`：进入或退出 plan 模式。
///
/// plan 是叠加在会话引擎上的持久模式；进出模式不改变模型。
/// plan 状态经 [`super::update::SessionUpdate::PlanModeChanged`] 推送。
/// 可在任意引擎、会话任意阶段进出，不影响原生工具表。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPlanMode;

impl Method for SessionPlanMode {
    const NAME: &'static str = "session/plan_mode";
    type Params = SessionPlanModeParams;
    type Result = super::session::SessionInfo;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPlanMode {}

/// plan 模式切换参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanModeParams {
    /// 目标会话。
    pub session_id: String,
    /// `true` 进入 plan，`false` 退出。
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planning_strategy: Option<super::PlanStrategy>,
}

/// `session/plan_approve`：批准待审或已归档的计划。
///
/// 批准后原地执行退出 plan 模式并保持当前模型；新会话执行缺省继承当前模型，
/// 也可由 `execution_model` 单独指定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPlanApprove;

impl Method for SessionPlanApprove {
    const NAME: &'static str = "session/plan_approve";
    type Params = SessionPlanApproveParams;
    type Result = SessionPlanApproveResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPlanApprove {}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// 计划批准参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanApproveParams {
    pub session_id: String,
    pub plan_id: String,
    pub action: PlanAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_strategy: Option<super::PlanStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_snapshot: Option<String>,
    /// `execute_new_session` 的目标会话引擎；缺省继承源会话引擎。
    /// 其他动作下忽略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_engine: Option<SessionEngine>,
    /// `execute_new_session` 的目标模型 selector（可为 Fusion 组合串）；缺省继承源会话当前模型。
    /// 其他动作下忽略：原地执行与压缩执行始终使用源会话当前模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_model: Option<String>,
    /// 批准产生执行提示时由 Core 直接在目标会话启动执行操作；默认 `true`。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_execute: bool,
    /// 用户明确确认当前审查中尚未核实的风险；与是否自动发出执行提示无关。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_risk: Option<super::plan_review::PlanReviewAction>,
}

/// 用户对计划的处理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Execute,
    ExecuteCompacted,
    ExecuteNewSession,
}

/// 计划批准后的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanApproveResult {
    pub session_id: String,
    /// 批准后生效的会话引擎：`execute_new_session` 是新会话引擎，其余是源会话引擎。
    pub engine: SessionEngine,
    /// 批准后 `session_id` 所指会话的 plan 状态。
    pub plan_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_markdown: Option<String>,
    /// 当 `auto_execute = true` 且 Core 已直接在目标会话启动执行时给出该操作 ID；前端不应重复发送 `session/prompt`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_operation_id: Option<String>,
}

/// `session/plan_revise`：提交审阅批注，请求模型按批注修订计划。
///
/// 本方法只负责落库与生成修订提示：它把批注写进会话、把计划置为「已收到修改
/// 意见」，并返回一条 core 生成的用户消息；前端随后按普通提示
/// （`session/prompt`）发送这条消息，修订轮因此与其他轮共用同一套流式、取消与
/// 压缩语义。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPlanRevise;

impl Method for SessionPlanRevise {
    const NAME: &'static str = "session/plan_revise";
    type Params = SessionPlanReviseParams;
    type Result = SessionPlanReviseResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPlanRevise {}

/// 计划修订请求参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanReviseParams {
    pub session_id: String,
    pub plan_id: String,
    /// 逐条批注；行号锚定在该计划版本的 markdown 上。
    pub annotations: Vec<PlanAnnotation>,
    /// 整体意见；与逐条批注一起发给模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 计划修订请求的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanReviseResult {
    pub session_id: String,
    /// 会话引擎；修订在 plan 模式内进行，引擎本身不变。
    pub engine: SessionEngine,
    /// 会话 plan 状态；修订要求它保持 `true`。
    pub plan_active: bool,
    /// 由 core 生成的修订提示；前端按普通用户消息发送。
    pub prompt: String,
}

/// `session/plan_diff`：某个计划版本与它上一版的差异。
///
/// 没有上一版时返回空的 `diff` 与 `previous_plan_id: None`，不视为错误。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPlanDiff;

impl Method for SessionPlanDiff {
    const NAME: &'static str = "session/plan_diff";
    type Params = SessionPlanDiffParams;
    type Result = SessionPlanDiffResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPlanDiff {}

/// 计划版本 diff 参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanDiffParams {
    pub session_id: String,
    pub plan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_plan_id: Option<String>,
}

/// 计划版本 diff 结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPlanDiffResult {
    pub plan_id: String,
    /// 作为对比基准的上一版；`None` 表示这是首版。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_plan_id: Option<String>,
    /// 结构化 diff；`files` 为空表示没有改动或没有上一版。
    pub diff: ToolDiff,
}

/// 会话当前已知的计划版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanInfo {
    pub plan_id: String,
    pub title: String,
    pub path: String,
    pub markdown: String,
    pub status: PlanStatus,
    /// 审阅版本号：从 1 开始，起草中的计划为 0。
    #[serde(default)]
    pub version: u32,
    /// 本次修订基于的上一版；首次提交为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_plan_id: Option<String>,
    /// 用户针对这一版提交过的批注；未提交过为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<PlanAnnotation>,
}

/// 计划生命周期状态。
///
/// 一次计划审阅的典型轨迹：`plan` 反复起草/修订（`draft`）→ `exit_plan`
/// 提交（`submitted`）→ 用户提交批注（`revised`）→ 模型写出新版后旧版
/// （`superseded`）。退出计划模式后未执行的计划归档，仍可手动批准。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// `plan` 已保存、还没 `exit_plan`；不进入审阅列表。
    Draft,
    /// 已提交，等待用户审阅。
    Submitted,
    /// 用户已提交批注，等待模型修订。
    Revised,
    /// 已有更新版本；保留用于回看与 diff。
    Superseded,
    Approved,
    /// 仅供回看和手动执行。旧日志中的已忽略计划也按归档处理。
    #[serde(alias = "rejected")]
    Archived,
}

impl PlanStatus {
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Submitted | Self::Revised)
    }
    pub fn can_approve(self) -> bool {
        matches!(self, Self::Submitted | Self::Archived)
    }
}

/// 一条计划批注。
///
/// 行区间定位计划源码，`quote` 标明用户在渲染后的正文中选中了哪段文字，
/// 供界面标记和模型修订时区分同一行的多条批注。`body` 保留用户意见原文，
/// 其中的 `suggestion` 围栏表示对所引源码行的替换建议。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanAnnotation {
    /// 前端生成的稳定 id。
    pub id: String,
    /// 锚定区间起始行（1-based，含）。
    pub start_line: u32,
    /// 锚定区间结束行（1-based，含）。
    pub end_line: u32,
    /// 用户选中的文本；按块级锚定时为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quote: String,
    /// 批注正文。
    pub body: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_action_and_result_shapes() {
        assert_eq!(
            serde_json::to_value(PlanAction::ExecuteNewSession).expect("动作可序列化"),
            serde_json::json!("execute_new_session")
        );
        for removed in ["reject", "restore"] {
            assert!(serde_json::from_value::<PlanAction>(serde_json::json!(removed)).is_err());
        }
        let legacy: PlanStatus = serde_json::from_value(serde_json::json!("rejected")).unwrap();
        assert_eq!(legacy, PlanStatus::Archived);
        assert_eq!(serde_json::to_value(legacy).unwrap(), "archived");
        assert_eq!(
            serde_json::to_value(PlanStatus::Submitted).expect("状态可序列化"),
            serde_json::json!("submitted")
        );
        assert_eq!(
            serde_json::to_value(PlanStatus::Draft).expect("起草态可序列化"),
            serde_json::json!("draft")
        );
        assert_eq!(
            serde_json::to_value(PlanStatus::Revised).expect("修订态可序列化"),
            serde_json::json!("revised")
        );
        assert_eq!(
            serde_json::to_value(PlanStatus::Superseded).expect("被取代态可序列化"),
            serde_json::json!("superseded")
        );
        let result = SessionPlanApproveResult {
            session_id: "ses_2".into(),
            engine: SessionEngine::Standard,
            plan_active: false,
            auto_prompt: Some("开始执行计划。".into()),
            plan_markdown: Some("# 计划".into()),
            started_operation_id: None,
        };
        let params = SessionPlanApproveParams {
            execution_strategy: None,
            approval_snapshot: None,
            session_id: "ses_1".into(),
            plan_id: "plan_1".into(),
            action: PlanAction::Execute,
            execution_engine: None,
            execution_model: None,
            auto_execute: true,
            accept_risk: None,
        };
        assert_eq!(
            serde_json::to_value(params).expect("缺省执行模型可序列化"),
            serde_json::json!({"session_id": "ses_1", "plan_id": "plan_1", "action": "execute"})
        );
        let parsed = serde_json::from_value::<SessionPlanApproveParams>(serde_json::json!({
            "session_id": "ses_1", "plan_id": "plan_1", "action": "execute_new_session", "execution_model": "vendor/model:high"
        }))
        .expect("带 execution_model 的审批参数可反序列化");
        assert_eq!(parsed.execution_model.as_deref(), Some("vendor/model:high"));
        assert!(parsed.auto_execute);
        assert_eq!(
            serde_json::to_value(SessionPlanApproveParams {
                execution_strategy: None,
                approval_snapshot: None,
                session_id: "ses_1".into(),
                plan_id: "plan_1".into(),
                action: PlanAction::ExecuteNewSession,
                execution_engine: Some(SessionEngine::Ptc),
                execution_model: Some("vendor/model:high".into()),
                auto_execute: true,
                accept_risk: None,
            })
            .expect("执行模型与引擎可序列化"),
            serde_json::json!({"session_id": "ses_1", "plan_id": "plan_1", "action": "execute_new_session", "execution_engine": "ptc", "execution_model": "vendor/model:high"})
        );
        assert_eq!(
            serde_json::to_value(result).expect("结果可序列化"),
            serde_json::json!({
                "session_id": "ses_2", "engine": "standard", "plan_active": false,
                "auto_prompt": "开始执行计划。", "plan_markdown": "# 计划"
            })
        );
    }

    /// 批注与版本信息按「缺省即省略」上线，旧计划数据不带这些键也能解析。
    #[test]
    fn plan_projection_and_annotations_round_trip() {
        let info = PlanInfo {
            plan_id: "plan_1".into(),
            title: "计划".into(),
            path: "local://plan_1.md".into(),
            markdown: "# 计划\n\n1. 做点什么\n".into(),
            status: PlanStatus::Revised,
            version: 2,
            previous_plan_id: Some("plan_0".into()),
            annotations: vec![PlanAnnotation {
                id: "a1".into(),
                start_line: 3,
                end_line: 3,
                quote: "做点什么".into(),
                body: "太笼统\n\n```suggestion\n改 App.tsx\n```".into(),
            }],
        };
        let value = serde_json::to_value(&info).expect("计划可序列化");
        assert_eq!(value["status"], serde_json::json!("revised"));
        assert_eq!(value["version"], serde_json::json!(2));
        assert_eq!(value["previous_plan_id"], serde_json::json!("plan_0"));
        assert_eq!(value["annotations"][0]["start_line"], serde_json::json!(3));
        assert_eq!(
            value["annotations"][0]["body"],
            serde_json::json!("太笼统\n\n```suggestion\n改 App.tsx\n```")
        );

        let legacy = serde_json::json!({
            "plan_id": "plan_1", "title": "计划", "path": "local://plan_1.md",
            "markdown": "# 计划", "status": "submitted"
        });
        let parsed: PlanInfo = serde_json::from_value(legacy).expect("旧形状可反序列化");
        assert_eq!(parsed.version, 0);
        assert_eq!(parsed.previous_plan_id, None);
        assert!(parsed.annotations.is_empty());
    }

    #[test]
    fn revise_and_diff_shapes() {
        let params = SessionPlanReviseParams {
            session_id: "ses_1".into(),
            plan_id: "plan_1".into(),
            annotations: Vec::new(),
            note: None,
        };
        assert_eq!(
            serde_json::to_value(params).expect("修订参数可序列化"),
            serde_json::json!({"session_id": "ses_1", "plan_id": "plan_1", "annotations": []})
        );
        let result = SessionPlanReviseResult {
            session_id: "ses_1".into(),
            engine: SessionEngine::Standard,
            plan_active: true,
            prompt: "请按批注修订".into(),
        };
        assert_eq!(
            serde_json::to_value(result).expect("修订结果可序列化"),
            serde_json::json!({"session_id": "ses_1", "engine": "standard", "plan_active": true, "prompt": "请按批注修订"})
        );
        let diff = SessionPlanDiffResult {
            plan_id: "plan_2".into(),
            previous_plan_id: None,
            diff: ToolDiff {
                files: Vec::new(),
                truncated: false,
            },
        };
        assert_eq!(
            serde_json::to_value(diff).expect("首版 diff 可序列化"),
            serde_json::json!({"plan_id": "plan_2", "diff": {"files": [], "truncated": false}})
        );
    }
}
