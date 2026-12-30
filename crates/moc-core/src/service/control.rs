//! 会话级编排与模式的统一控制面：单源冲突矩阵、自动续跑门控与非提示操作收尾续接。
//!
//! 将原先分散在 `swarm`、`goal`、`mode`、`protocol`、`reminders` 与 `lifecycle` 中的
//! 模式互斥、成员锁与自动续跑条件集中在本模块：
//! - **顶层编排所有权**：活跃 `Swarm`、持久 `Plan` 与活跃 `Goal`
//!   三者互斥；蜂群成员子会话拒绝一切直接外部控制。
//! - **动作准入矩阵（[`check_action`]）**：所有会改写会话状态或切换模式的 RPC 与工具
//!   入口映射为 [`SessionAction`]，经过同一张纯函数表裁决。
//! - **续跑与提醒护栏**：[`SessionControlSnapshot::can_continue_goal`] 与
//!   [`SessionControlSnapshot::should_inject_goal_reminder`] 确保即使历史日志里遗留混合状态，
//!   也不会在 `Plan` / 待审计划 / `Swarm` 中误触发 Goal 续跑或注入不可用工具提醒。

use std::sync::Arc;

use moc_i18n::t;
use moc_protocol::RpcError;
use moc_protocol::methods::{GoalPhase, GrillIntensity, PlanStatus, SwarmPhase};

use super::operation::ClientCapabilitySnapshot;
use super::{CoreInner, invalid_params, to_rpc};
use crate::CoreError;
use crate::session::state::SessionState;

/// 仅对顶层会话开放且彼此存在强互斥关系的重型能力标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TopLevelFeature {
    Plan,
    Goal,
    Swarm,
}

/// `session/goal` 的状态变更子动作（`Show` 属于纯只读查询，不走冲突拦截）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoalMutation {
    Create,
    Edit,
    Pause,
    Resume,
    Clear,
}

/// 统一裁决的会话控制动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionAction {
    /// 发起单次提示（支持原子 `enter_plan`、`enter_goal` 与单次只读 `ask`）。
    Prompt {
        enter_plan: bool,
        enter_goal: bool,
        ask: bool,
    },
    /// 原地重试 / 恢复。
    Retry,
    /// 手动 `!bash` 命令。
    Bash,
    /// 手动上下文压缩。
    Compact,
    /// 运行中补充消息（`session/steer`）。
    Steer,
    /// 会话树休眠（`session/pause`）。
    Pause,
    /// 历史回退 / 重答 / 前滚（`rewind` / `reask` / `redo`）。
    HistoryRewrite,
    /// 删除会话。
    Delete,
    /// 修改会话策略配置（`model` / `engine` / `autonomy` / `permission` / `fast_mode`）。
    ConfigChange,
    /// 等待普通子代理（`agent/wait`）。
    AgentWait,
    /// 执行插件斜杠命令（`plugin/run_command`）。
    PluginCommand,
    /// 切换持久 Plan 模式。
    PlanMode {
        active: bool,
    },
    /// 调整 Plan 模式下的 Grill 访谈强度。
    Grill {
        intensity: GrillIntensity,
    },
    /// 批准 / 拒绝 / 恢复计划。
    PlanApprove,
    /// 批注修订计划。
    PlanRevise,
    /// 变更持久 Goal 状态。
    Goal(GoalMutation),
    /// 释放会话写租约（`session/unlock`）。
    Unlock,
    /// 启动或续开蜂群任务（`swarm/start`）。
    SwarmStart,
    BoostStart,
    TurboStart,
}

/// 从 [`SessionState`] 提取的轻量级控制面快照；所有裁决逻辑保持无锁纯函数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionControlSnapshot {
    pub is_subagent: bool,
    pub swarm_member: bool,
    /// 根协调者处于非 `Off` 蜂群时的阶段；非蜂群或已退出为 `None`。
    pub swarm_phase: Option<SwarmPhase>,
    pub swarm_paused: bool,
    pub plan_active: bool,
    /// 是否存在处于 `Submitted`（等待人工审阅）状态的计划。
    pub has_submitted_plan: bool,
    pub goal_phase: Option<GoalPhase>,
    pub pending_sidekick: bool,
    pub boost: bool,
    pub turbo: bool,
}

impl SessionControlSnapshot {
    pub(crate) fn from_state(state: &SessionState) -> Self {
        let swarm_member = state.swarm_member().is_some();
        let (swarm_phase, swarm_paused) = match state.swarm.as_ref() {
            Some(commit)
                if commit.summary.phase != SwarmPhase::Off
                    && commit.summary.root_id == state.session.id =>
            {
                (Some(commit.summary.phase), commit.summary.paused)
            }
            _ => (None, false),
        };
        Self {
            is_subagent: state.session.is_subagent(),
            swarm_member,
            swarm_phase,
            swarm_paused,
            plan_active: state.plan_active,
            has_submitted_plan: state
                .plans
                .iter()
                .any(|plan| plan.status == PlanStatus::Submitted),
            goal_phase: state.goal.as_ref().map(|goal| goal.phase),
            pending_sidekick: state.pending_sidekick.is_some(),
            boost: state.boost.is_some(),
            turbo: state.turbo_active(),
        }
    }

    /// 根会话是否处于活跃蜂群（`phase != Off`）。
    pub(crate) fn swarm_active(&self) -> bool {
        self.swarm_phase.is_some()
    }

    /// 是否存在活跃 Goal（`Paused`/`Blocked`/`Complete` 不占控制权）。
    pub(crate) fn goal_active(&self) -> bool {
        self.goal_phase == Some(GoalPhase::Active)
    }

    /// 纵深防御续跑门控：仅顶层非蜂群、非 Plan、无待审计划且 Goal 为 `Active` 时允许自动续跑。
    pub(crate) fn can_continue_goal(&self) -> bool {
        !self.is_subagent
            && !self.swarm_member
            && !self.swarm_active()
            && !self.plan_active
            && !self.has_submitted_plan
            && !self.boost
            && !self.turbo
            && self.goal_active()
    }

    /// 是否允许向模型上下文注入 `<goal_context>` 运行时提醒。
    ///
    /// 活跃蜂群期间屏蔽历史 `Paused`/`Blocked` 目标的提醒，避免向被禁用 `*_goal` 工具的协调者发出矛盾指引。
    pub(crate) fn should_inject_goal_reminder(&self) -> bool {
        !self.is_subagent
            && !self.swarm_member
            && !self.swarm_active()
            && !self.boost
            && !self.turbo
            && self.goal_phase.is_some()
    }
}

/// 统一冲突裁决错误：RPC、Swarm 与 Goal 工具共享同一语义分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlConflict {
    /// 蜂群成员子会话拒绝直接外部控制。
    SwarmMemberLocked,
    /// 活跃蜂群中拒绝进入 Plan / Goal 等其他编排模式。
    SwarmActive,
    /// 蜂群处于规划中/待审/暂停态时不能重新开群。
    SwarmStale,
    /// 子代理不支持该顶层编排能力。
    SubagentUnsupported(TopLevelFeature),
    /// 处于 Plan 模式时禁止激活 Goal 或启动 Swarm。
    PlanActive(TopLevelFeature),
    /// 存在活跃 Goal 时禁止进入 Plan 或启动 Swarm。
    GoalActive(TopLevelFeature),
    /// 存在未收回的 Fusion 搭档交接时禁止启动 Swarm。
    FusionPending,
    /// 同一条 `session/prompt` 声明了互斥的模式选项（`enter_plan` / `enter_goal` / `mode = ask` / 活跃 `grill`）。
    PromptModeConflict,
    BoostConflict,
    TurboConflict,
}

impl ControlConflict {
    /// 稳定机器错误码前缀（供 `tools/goal.rs` 等工具侧映射结构化 `error_code`）。
    pub(crate) fn goal_code(self) -> Option<&'static str> {
        match self {
            Self::SubagentUnsupported(TopLevelFeature::Goal) => Some("GOAL_NOT_SUPPORTED"),
            Self::PlanActive(TopLevelFeature::Goal) => Some("GOAL_CONFLICT_PLAN"),
            Self::SwarmActive | Self::SwarmMemberLocked => Some("GOAL_CONFLICT_SWARM"),
            _ => None,
        }
    }

    /// 面向用户的本地化错误正文。
    pub(crate) fn message(self) -> String {
        match self {
            Self::BoostConflict => t!("core.boost.conflict").into_owned(),
            Self::TurboConflict => t!("core.turbo.conflict").into_owned(),
            Self::SwarmMemberLocked => t!("core.swarm.member").into_owned(),
            Self::SwarmActive => t!("core.swarm.exit_first").into_owned(),
            Self::SwarmStale => t!("core.swarm.stale").into_owned(),
            Self::SubagentUnsupported(TopLevelFeature::Goal) => {
                t!("core.goal.not_supported").into_owned()
            }
            Self::SubagentUnsupported(TopLevelFeature::Plan) => {
                t!("core.control.subagent_plan_unsupported").into_owned()
            }
            Self::SubagentUnsupported(TopLevelFeature::Swarm)
            | Self::PlanActive(TopLevelFeature::Swarm)
            | Self::GoalActive(TopLevelFeature::Swarm)
            | Self::FusionPending => t!("core.swarm.conflict").into_owned(),
            Self::PlanActive(TopLevelFeature::Goal) => {
                t!("core.control.goal_conflict_plan").into_owned()
            }
            Self::GoalActive(TopLevelFeature::Plan) => {
                t!("core.control.plan_conflict_goal").into_owned()
            }
            Self::PromptModeConflict => t!("core.control.prompt_mode_conflict").into_owned(),
            Self::PlanActive(TopLevelFeature::Plan) | Self::GoalActive(TopLevelFeature::Goal) => {
                unreachable!("同类模式不会与自身发生冲突")
            }
        }
    }

    /// 转为带标准错误码前缀（面向 Goal 域）或普通 `InvalidParams` 的 [`RpcError`]。
    pub(crate) fn into_rpc(self) -> RpcError {
        if let Some(code) = self.goal_code() {
            invalid_params(format!("{code}: {}", self.message()))
        } else {
            invalid_params(self.message())
        }
    }

    /// 转为 [`CoreError::Session`]（供 `swarm::check_start` 等内部域校验返回）。
    pub(crate) fn into_core(self) -> CoreError {
        CoreError::Session(self.message())
    }
}

/// 统一会话控制面裁决函数：所有动作与编排状态的互斥规则以此表为唯一事实来源。
pub(crate) fn check_action(
    snapshot: &SessionControlSnapshot,
    action: SessionAction,
) -> Result<(), ControlConflict> {
    // 1. 蜂群成员子会话一律由协调者与调度器托管，拒绝所有外部控制动作。
    if snapshot.swarm_member {
        return Err(ControlConflict::SwarmMemberLocked);
    }

    if (snapshot.boost || snapshot.turbo)
        && !matches!(
            action,
            SessionAction::Retry
                | SessionAction::Compact
                | SessionAction::Steer
                | SessionAction::Pause
                | SessionAction::AgentWait
                | SessionAction::Delete
                | SessionAction::HistoryRewrite
        )
    {
        return Err(if snapshot.turbo {
            ControlConflict::TurboConflict
        } else {
            ControlConflict::BoostConflict
        });
    }
    match action {
        SessionAction::BoostStart | SessionAction::TurboStart => {
            if snapshot.is_subagent
                || snapshot.swarm_active()
                || snapshot.plan_active
                || snapshot.has_submitted_plan
                || snapshot.goal_active()
                || snapshot.pending_sidekick
            {
                return Err(if matches!(action, SessionAction::TurboStart) {
                    ControlConflict::TurboConflict
                } else {
                    ControlConflict::BoostConflict
                });
            }
            Ok(())
        }
        SessionAction::Prompt {
            enter_plan,
            enter_goal,
            ask,
        } => {
            if (enter_plan && ask) || (enter_goal && (ask || enter_plan)) {
                return Err(ControlConflict::PromptModeConflict);
            }
            if enter_plan {
                if snapshot.swarm_active() {
                    return Err(ControlConflict::SwarmActive);
                }
                if snapshot.is_subagent {
                    return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Plan));
                }
                if snapshot.goal_active() {
                    return Err(ControlConflict::GoalActive(TopLevelFeature::Plan));
                }
            }
            if enter_goal {
                if snapshot.is_subagent {
                    return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Goal));
                }
                if snapshot.swarm_active() {
                    return Err(ControlConflict::SwarmActive);
                }
                if snapshot.plan_active {
                    return Err(ControlConflict::PlanActive(TopLevelFeature::Goal));
                }
            }
            Ok(())
        }
        SessionAction::PlanMode { active } => {
            if snapshot.swarm_active() {
                return Err(ControlConflict::SwarmActive);
            }
            if active {
                if snapshot.is_subagent {
                    return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Plan));
                }
                if snapshot.goal_active() {
                    return Err(ControlConflict::GoalActive(TopLevelFeature::Plan));
                }
            }
            Ok(())
        }
        SessionAction::Grill { intensity } => {
            if intensity.is_active() {
                if snapshot.swarm_active() {
                    return Err(ControlConflict::SwarmActive);
                }
                if snapshot.is_subagent {
                    return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Plan));
                }
                if snapshot.goal_active() {
                    return Err(ControlConflict::GoalActive(TopLevelFeature::Plan));
                }
            }
            Ok(())
        }
        SessionAction::PlanApprove | SessionAction::PlanRevise | SessionAction::Unlock => {
            if snapshot.swarm_active() {
                return Err(ControlConflict::SwarmActive);
            }
            Ok(())
        }
        SessionAction::Goal(mutation) => {
            if snapshot.is_subagent {
                return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Goal));
            }
            if snapshot.swarm_active() {
                return Err(ControlConflict::SwarmActive);
            }
            if snapshot.plan_active
                && matches!(mutation, GoalMutation::Create | GoalMutation::Resume)
            {
                return Err(ControlConflict::PlanActive(TopLevelFeature::Goal));
            }
            Ok(())
        }
        SessionAction::SwarmStart => {
            if snapshot.is_subagent {
                return Err(ControlConflict::SubagentUnsupported(TopLevelFeature::Swarm));
            }
            if snapshot.plan_active {
                return Err(ControlConflict::PlanActive(TopLevelFeature::Swarm));
            }
            if snapshot.pending_sidekick {
                return Err(ControlConflict::FusionPending);
            }
            if snapshot.goal_active() {
                return Err(ControlConflict::GoalActive(TopLevelFeature::Swarm));
            }
            if matches!(
                snapshot.swarm_phase,
                Some(SwarmPhase::Pending | SwarmPhase::Planning)
            ) || snapshot.swarm_paused
            {
                return Err(ControlConflict::SwarmStale);
            }
            Ok(())
        }
        SessionAction::Retry
        | SessionAction::Bash
        | SessionAction::Compact
        | SessionAction::Steer
        | SessionAction::Pause
        | SessionAction::HistoryRewrite
        | SessionAction::Delete
        | SessionAction::ConfigChange
        | SessionAction::AgentWait
        | SessionAction::PluginCommand => Ok(()),
    }
}

/// 读取会话状态并执行统一动作裁决（RPC 入口便捷封装）。
pub(crate) async fn check_session_action(
    inner: &CoreInner,
    session_id: &str,
    action: SessionAction,
) -> Result<(), RpcError> {
    let record = inner.sessions.get(session_id).await.map_err(to_rpc)?;
    let snapshot = {
        let state = record.state.lock().await;
        if crate::agents::managed::managed(state.session.agent_preset.as_deref())
            && !matches!(action, SessionAction::AgentWait)
        {
            return Err(ControlConflict::BoostConflict.into_rpc());
        }
        if crate::agents::roles::is_sidekick(state.session.agent_preset.as_deref())
            && !matches!(action, SessionAction::AgentWait)
        {
            return Err(super::invalid_params(
                moc_i18n::t!("core.err.fusion_control").into_owned(),
            ));
        }
        SessionControlSnapshot::from_state(&state)
    };
    check_action(&snapshot, action).map_err(ControlConflict::into_rpc)
}

/// 非提示主操作（`!bash`、`/compact`、插件命令）正常结束并释放主操作槽后，
/// 重新评估因操作占槽而被延后的自动续跑（如期间武装的 Goal）。
pub(crate) async fn after_non_prompt_op(
    inner: &Arc<CoreInner>,
    caps: &ClientCapabilitySnapshot,
    session_id: &str,
) {
    crate::goal::maybe_continue(inner, caps, session_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> SessionControlSnapshot {
        SessionControlSnapshot::default()
    }

    #[test]
    fn plan_and_goal_mutually_exclude_activation_while_allowing_escape() {
        let in_plan = SessionControlSnapshot {
            plan_active: true,
            ..standard()
        };
        assert_eq!(
            check_action(&in_plan, SessionAction::Goal(GoalMutation::Create)),
            Err(ControlConflict::PlanActive(TopLevelFeature::Goal))
        );
        assert_eq!(
            check_action(&in_plan, SessionAction::Goal(GoalMutation::Resume)),
            Err(ControlConflict::PlanActive(TopLevelFeature::Goal))
        );
        // 暂停/清除/改写非活跃目标允许执行，确保用户不被困住。
        assert!(check_action(&in_plan, SessionAction::Goal(GoalMutation::Pause)).is_ok());
        assert!(check_action(&in_plan, SessionAction::Goal(GoalMutation::Clear)).is_ok());
        assert!(check_action(&in_plan, SessionAction::Goal(GoalMutation::Edit)).is_ok());
        assert!(!in_plan.can_continue_goal());

        let in_goal = SessionControlSnapshot {
            goal_phase: Some(GoalPhase::Active),
            ..standard()
        };
        assert_eq!(
            check_action(&in_goal, SessionAction::PlanMode { active: true }),
            Err(ControlConflict::GoalActive(TopLevelFeature::Plan))
        );
        assert_eq!(
            check_action(
                &in_goal,
                SessionAction::Prompt {
                    enter_plan: true,
                    enter_goal: false,
                    ask: false,
                }
            ),
            Err(ControlConflict::GoalActive(TopLevelFeature::Plan))
        );
        // 退出 Plan 始终放行；普通提示与 /ask 也允许在活跃目标下执行。
        assert!(check_action(&in_goal, SessionAction::PlanMode { active: false }).is_ok());
        assert!(
            check_action(
                &in_goal,
                SessionAction::Prompt {
                    enter_plan: false,
                    enter_goal: false,
                    ask: true,
                }
            )
            .is_ok()
        );
        assert!(in_goal.can_continue_goal());
    }

    #[test]
    fn swarm_blocks_all_competing_orchestrations_and_member_direct_control() {
        let swarm_root = SessionControlSnapshot {
            swarm_phase: Some(SwarmPhase::Running),
            goal_phase: Some(GoalPhase::Paused),
            ..standard()
        };
        assert_eq!(
            check_action(&swarm_root, SessionAction::PlanMode { active: true }),
            Err(ControlConflict::SwarmActive)
        );
        assert_eq!(
            check_action(&swarm_root, SessionAction::PlanApprove),
            Err(ControlConflict::SwarmActive)
        );
        assert_eq!(
            check_action(&swarm_root, SessionAction::PlanRevise),
            Err(ControlConflict::SwarmActive)
        );
        assert_eq!(
            check_action(&swarm_root, SessionAction::Goal(GoalMutation::Resume)),
            Err(ControlConflict::SwarmActive)
        );
        // 活跃蜂群下不向协调者注入历史暂停目标的提醒。
        assert!(!swarm_root.should_inject_goal_reminder());
        assert!(!swarm_root.can_continue_goal());

        let member = SessionControlSnapshot {
            is_subagent: true,
            swarm_member: true,
            ..standard()
        };
        for action in [
            SessionAction::Prompt {
                enter_plan: false,
                enter_goal: false,
                ask: false,
            },
            SessionAction::Retry,
            SessionAction::Bash,
            SessionAction::Compact,
            SessionAction::Steer,
            SessionAction::Pause,
            SessionAction::HistoryRewrite,
            SessionAction::Delete,
            SessionAction::ConfigChange,
            SessionAction::AgentWait,
            SessionAction::PluginCommand,
            SessionAction::PlanMode { active: true },
            SessionAction::Goal(GoalMutation::Create),
            SessionAction::SwarmStart,
        ] {
            assert_eq!(
                check_action(&member, action),
                Err(ControlConflict::SwarmMemberLocked),
                "成员会话必须拒绝外部控制动作：{action:?}"
            );
        }
    }

    #[test]
    fn prompt_rejects_conflicting_mode_flags() {
        assert_eq!(
            check_action(
                &standard(),
                SessionAction::Prompt {
                    enter_plan: true,
                    enter_goal: false,
                    ask: true,
                }
            ),
            Err(ControlConflict::PromptModeConflict)
        );
        assert_eq!(
            check_action(
                &standard(),
                SessionAction::Prompt {
                    enter_plan: false,
                    enter_goal: true,
                    ask: true,
                }
            ),
            Err(ControlConflict::PromptModeConflict)
        );
        assert_eq!(
            check_action(
                &standard(),
                SessionAction::Prompt {
                    enter_plan: true,
                    enter_goal: true,
                    ask: false,
                }
            ),
            Err(ControlConflict::PromptModeConflict)
        );
        let in_plan = SessionControlSnapshot {
            plan_active: true,
            ..standard()
        };
        assert_eq!(
            check_action(
                &in_plan,
                SessionAction::Prompt {
                    enter_plan: false,
                    enter_goal: true,
                    ask: false,
                }
            ),
            Err(ControlConflict::PlanActive(TopLevelFeature::Goal))
        );
    }

    #[test]
    fn submitted_plan_suppresses_goal_continuation_as_defense_in_depth() {
        let hybrid = SessionControlSnapshot {
            goal_phase: Some(GoalPhase::Active),
            has_submitted_plan: true,
            ..standard()
        };
        assert!(!hybrid.can_continue_goal());
    }
}
