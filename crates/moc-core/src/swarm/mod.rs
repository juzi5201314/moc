//! 当前会话蜂群。持久身份属于会话分支；前端、模型和插件都不持有调度权。

mod api;
mod board;
mod delivery;
mod journal;
mod monitor;
pub(crate) mod reconcile;
mod recovery;
mod replay;
mod roster;
mod scheduler;
#[cfg(test)]
mod tests;
mod tools;
mod workspace;

use moc_protocol::methods::{SwarmKind, SwarmPhase};
use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::session::state::SessionState;

pub(crate) use api::{
    activity_changed, agent_projection, attach, check_start, control, controller, inspect_role,
    messages, screenshot_path, start, summary, view,
};
pub(crate) use journal::{Commit, Store, cold_active_workers};
pub(crate) use recovery::resume;
pub(crate) use scheduler::{
    after_child, after_root, begin, job_done, kick, pause, stop_runtime, supervisor_escalate,
    supervisor_wake,
};
pub(crate) use tools::{BoardTool, NAMES as TOOLS};

pub(crate) fn is_member(session: &moc_protocol::methods::SessionInfo) -> bool {
    is_member_preset(session.agent_preset.as_deref())
}

pub(crate) fn is_member_preset(preset: Option<&str>) -> bool {
    preset
        .and_then(|p| p.strip_prefix("swarm-"))
        // 保留旧版 "narrator" 识别，避免已退役历史子会话泄漏进普通子代理列表。
        .is_some_and(|s| s == "narrator" || SwarmKind::ALL.iter().any(|k| k.key() == s))
}

pub(crate) const COORDINATOR: &str = "coordinator";
const MAIN: &str = "main";

pub(crate) fn supported(frontend: &str) -> bool {
    matches!(frontend, "tui" | "webui")
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Session(reason.into())
}

fn stale() -> CoreError {
    invalid(moc_i18n::t!("core.swarm.stale"))
}

/// 成员的不可变身份。直接父会话始终是协调者，实际招募者在名册中。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRef {
    pub swarm_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// `None` 仅用于反序列化已移除的旧版 `"narrator"` 成员头；活跃成员必为 `Some`。
    #[serde(deserialize_with = "deserialize_member_kind")]
    pub kind: Option<SwarmKind>,
}

fn deserialize_member_kind<'de, D>(deserializer: D) -> Result<Option<SwarmKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw.as_deref() {
        None | Some("narrator") => Ok(None),
        Some(other) => serde_json::from_value(serde_json::Value::String(other.to_owned()))
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Coordinator(SwarmPhase),
    Member(SwarmKind),
}

impl SessionState {
    pub(crate) fn swarm_member(&self) -> Option<&MemberRef> {
        self.agent.as_ref()?.swarm.as_ref()
    }

    pub(crate) fn swarm_role(&self) -> Option<Role> {
        if let Some(identity) = self.swarm_member() {
            return identity.kind.map(Role::Member);
        }
        let summary = &self.swarm.as_ref()?.summary;
        (summary.phase != SwarmPhase::Off && summary.root_id == self.session.id)
            .then_some(Role::Coordinator(summary.phase))
    }
}

impl Role {
    pub(crate) fn skills(self) -> &'static [&'static str] {
        match self {
            Self::Coordinator(SwarmPhase::Off) => &[],
            Self::Coordinator(_) => &["swarm", "swarm-pane"],
            Self::Member(SwarmKind::Monitor) => &["swarm-monitor"],
            _ => &[],
        }
    }

    /// 模型可见、按需说明、原生调用与嵌套调用共享这一项裁决；仍须通过模式与角色白名单。
    pub(crate) fn permits(self, tool: &str) -> bool {
        match tool {
            "spawn_agent" | "message_agent" | "list_agents" | "retry_agent" | "stop_agent"
            | "wait_agent" | "yield" | "sidekick" | "get_goal" | "create_goal" | "update_goal"
            | "plan" | "exit_plan" => false,
            "swarm" => true,
            "post_message" | "read_board" | "swarm_wait" => !matches!(
                self,
                Self::Coordinator(SwarmPhase::Planning | SwarmPhase::Pending | SwarmPhase::Off)
            ),
            "ask" => matches!(self, Self::Coordinator(_)),
            "execute" | "clm_context" | "skill" => true,
            _ => match self {
                Self::Coordinator(_) => true,
                Self::Member(kind) => !kind.auxiliary(),
            },
        }
    }
}
