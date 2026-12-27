//! 工具恢复证据只写会话日志，不进入前端协议。历史占位正文仅在这里解释。
use super::{Entry, FusionHandoffState};
use crate::session::state::SessionState;
use crate::session::stored::StoredEntry;
use moc_llm::{ToolCall, ToolResult};
use moc_protocol::{ToolExecution, ToolStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const NOT_EXECUTED: &str = "Prompt cancelled; this call was not executed.";
pub(crate) const SUSPENDED_WAIT: &str =
    "Suspended while waiting for subagents; retry will resume subagents and replay this wait.";
pub(crate) const SUSPENDED_SIDEKICK_PREFIX: &str =
    "Suspended while waiting for sidekick; retry will resume and continue waiting. sidekick_id=";

/// 普通终态直接使用同条消息里的结果（包括失败和拒绝）。
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolRecovery {
    NotDispatched,
    OutcomeUnknown,
    Suspended { wait: ToolWait },
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolWait {
    /// 下一个尚未收到的宿主序号。旧脚本没有边界，必须从旧日志核实。
    Execute {
        next_id: Option<u64>,
        /// 仅在插件改写参数时保存。接续时不再运行钩子，也不能退回模型原稿。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments: Option<String>,
    },
    Agents {
        agent_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fusion: Option<FusionWait>,
    },
    Sidekick(FusionWait),
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FusionWait {
    pub agent_id: String,
    /// 只有尚无 FusionHandoff 的旧会话允许仅按已核验的搭档身份续等。
    pub handoff_id: Option<String>,
}

impl FusionWait {
    pub(crate) fn current(state: &SessionState) -> Option<Self> {
        let agent_id = state.pending_sidekick.as_ref()?;
        let handoff_id = match &state.fusion_handoff {
            Some(handoff) if &handoff.agent_id == agent_id => Some(handoff.handoff_id.clone()),
            Some(_) => return None,
            None => None,
        };
        Some(Self {
            agent_id: agent_id.clone(),
            handoff_id,
        })
    }
}

impl ToolWait {
    pub(crate) fn matches(&self, name: &str, args: &Value) -> bool {
        match self {
            Self::Execute { .. } => name == "execute",
            Self::Sidekick(wait) => {
                name == "sidekick"
                    && !wait.agent_id.is_empty()
                    && args.get("block").and_then(Value::as_bool) != Some(false)
            }
            Self::Agents { agent_ids, fusion } => {
                name == "wait_agent"
                    && !agent_ids.is_empty()
                    && agent_ids.iter().all(|id| !id.is_empty())
                    && fusion
                        .as_ref()
                        .is_none_or(|wait| agent_ids.contains(&wait.agent_id))
                    && args.get("agent_ids").is_none_or(|ids| {
                        ids.is_null()
                            || ids.as_array().is_some_and(|ids| {
                                ids.is_empty()
                                    || ids
                                        .iter()
                                        .map(Value::as_str)
                                        .eq(agent_ids.iter().map(|id| Some(id.as_str())))
                            })
                    })
            }
        }
    }

    pub(crate) fn legacy(name: &str, args: &Value, content: &str) -> Option<Self> {
        let wait = match (name, content) {
            ("execute", SUSPENDED_WAIT) => Self::Execute {
                next_id: None,
                arguments: None,
            },
            ("wait_agent", SUSPENDED_WAIT) => Self::Agents {
                // 旧版未保存省略参数时解析出的目标，不能改等今天的全部子代理。
                agent_ids: serde_json::from_value(args.get("agent_ids")?.clone()).ok()?,
                fusion: None,
            },
            ("sidekick", text) => {
                let id = text.strip_prefix(SUSPENDED_SIDEKICK_PREFIX)?;
                let suffix = id.strip_prefix(crate::ids::SESSION_PREFIX)?;
                if suffix.len() != 12 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                Self::Sidekick(FusionWait {
                    agent_id: id.into(),
                    handoff_id: None,
                })
            }
            _ => return None,
        };
        wait.matches(name, args).then_some(wait)
    }

    /// 占位只含搭档 ID 时，从结果提交前的日志取交接身份。不能拿重试时的最新交接补全，
    /// 同一搭档可能已接受另一项任务。阻塞投递的锚点还必须属于本轮 assistant。
    pub(crate) fn bind_legacy_handoff(&mut self, owner: &str, before: &[StoredEntry]) {
        if matches!(self, Self::Execute { .. }) {
            return;
        }
        let Some(Entry::FusionHandoff {
            agent_id,
            handoff_id,
            lead_entry_id,
            state:
                FusionHandoffState::Running
                | FusionHandoffState::Suspended
                | FusionHandoffState::Delivered,
            ..
        }) = before.iter().rev().find_map(|stored| match stored {
            StoredEntry::Other(entry)
                if matches!(
                    **entry,
                    Entry::FusionHandoff { .. } | Entry::FusionPending { .. }
                ) =>
            {
                Some(entry.as_ref())
            }
            _ => None,
        })
        else {
            return;
        };
        let Some(anchor) = before.iter().rposition(|entry| entry.id() == lead_entry_id) else {
            return;
        };
        match self {
            Self::Sidekick(wait)
                if wait.agent_id == *agent_id
                    && StoredEntry::tool_owner(&before[..=anchor])
                        .is_some_and(|entry| entry.id == owner) =>
            {
                wait.handoff_id = Some(handoff_id.clone());
            }
            Self::Agents { agent_ids, fusion } if agent_ids.contains(agent_id) => {
                *fusion = Some(FusionWait {
                    agent_id: agent_id.clone(),
                    handoff_id: Some(handoff_id.clone()),
                });
            }
            _ => {}
        }
    }
}

impl ToolRecovery {
    /// 调用方先限定拥有这条结果的 assistant 和唯一调用，再核对两个结果 ID。
    pub(crate) fn for_result(
        call: &ToolCall,
        result: &ToolResult,
        tool: &ToolExecution,
        recovery: Option<&Self>,
    ) -> Option<Self> {
        if call.id != result.tool_call_id || call.id != tool.tool_call_id || !result.is_error {
            return None;
        }
        match recovery {
            Some(Self::OutcomeUnknown) if tool.status == ToolStatus::Error => {
                Some(Self::OutcomeUnknown)
            }
            _ if tool.status != ToolStatus::Cancelled => None,
            Some(Self::Suspended { wait }) => {
                let args = serde_json::from_str(&call.arguments).ok()?;
                wait.matches(&call.name, &args)
                    .then(|| Self::Suspended { wait: wait.clone() })
            }
            Some(fact) => Some(fact.clone()),
            None if !result.images.is_empty() || tool.diff.is_some() => None,
            None if result.content == NOT_EXECUTED => Some(Self::NotDispatched),
            None => {
                let args = serde_json::from_str(&call.arguments).ok()?;
                ToolWait::legacy(&call.name, &args, &result.content)
                    .map(|wait| Self::Suspended { wait })
            }
        }
    }
}
