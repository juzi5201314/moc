//! 内存中的日志顺序只保存共享展示记录与少量日志专属字段。
//! 对外持久化仍使用 Entry；消息元数据不在两份大数组中重复存储。
use super::entries::{Entry, PersistedContextAnchor, ToolEvidence, ToolRecovery, UserInput};
use moc_protocol::TranscriptEntry;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum StoredEntry {
    Message {
        parent_id: Option<String>,
        entry: Arc<TranscriptEntry>,
        user_input: Option<UserInput>,
        turn: Option<Box<super::entries::TurnCommit>>,
        context_anchor: Option<Box<PersistedContextAnchor>>,
        // 只有少数中断结果携带等待目标，避免扩大每条常驻日志记录。
        recovery: Option<Box<ToolRecovery>>,
        evidence: Option<Box<ToolEvidence>>,
    },
    Other(Box<Entry>),
}

/// 新会话执行时，首条业务记录是从源会话复制的已批准计划。
/// 只看日志开头，避免误认普通分叉里的原地审批，也不依赖插件改写后的指令。
pub(crate) fn opening_plan(entries: &[StoredEntry]) -> Option<(&str, &str, &str)> {
    let [StoredEntry::Other(header), StoredEntry::Other(plan), ..] = entries else {
        return None;
    };
    match (header.as_ref(), plan.as_ref()) {
        (
            Entry::Header {
                forked_from: Some(_),
                ..
            },
            Entry::Plan {
                plan_id,
                title,
                markdown,
                status: moc_protocol::PlanStatus::Approved,
                ..
            },
        ) => Some((plan_id, title, markdown)),
        _ => None,
    }
}

impl StoredEntry {
    pub(super) fn new(log: Entry, projected: Option<Arc<TranscriptEntry>>) -> Self {
        match log {
            Entry::Message {
                parent_id,
                user_input,
                turn,
                context_anchor,
                recovery,
                evidence,
                ..
            } => Self::Message {
                parent_id,
                user_input,
                turn,
                context_anchor,
                recovery: recovery.map(Box::new),
                evidence,
                entry: projected.expect("消息已有共享投影"),
            },
            other => Self::Other(Box::new(other)),
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Message { entry, .. } => &entry.id,
            Self::Other(entry) => entry.id(),
        }
    }

    pub(crate) fn evidence(&self) -> Option<&ToolEvidence> {
        match self {
            Self::Message { evidence, .. } => evidence.as_deref(),
            Self::Other(entry) => match entry.as_ref() {
                Entry::ChildTool { evidence, .. } => evidence.as_deref(),
                _ => None,
            },
        }
    }

    pub fn message_entry(&self) -> Option<&TranscriptEntry> {
        match self {
            Self::Message { entry, .. } => Some(entry),
            Self::Other(_) => None,
        }
    }

    /// 从结果之前的原始日志找所属调用。异步代理消息不切断当前批次。
    pub(crate) fn tool_owner(before: &[Self]) -> Option<&TranscriptEntry> {
        use moc_llm::Role;
        before
            .iter()
            .rev()
            .filter_map(Self::message_entry)
            .find(|entry| {
                matches!(entry.message.role, Role::Assistant | Role::User)
                    && entry.agent.is_none()
                    && entry.agent_result.is_none()
            })
            .filter(|entry| entry.message.role == Role::Assistant)
    }

    pub(crate) fn recovery(&self) -> Option<&ToolRecovery> {
        match self {
            Self::Message { recovery, .. } => recovery.as_deref(),
            Self::Other(_) => None,
        }
    }

    pub(crate) fn turn(&self) -> Option<&super::entries::TurnCommit> {
        match self {
            Self::Message { turn, .. } => turn.as_deref(),
            Self::Other(_) => None,
        }
    }
    pub fn to_entry(&self) -> Entry {
        match self {
            Self::Message {
                parent_id,
                entry,
                user_input,
                turn,
                context_anchor,
                recovery,
                evidence,
            } => Entry::Message {
                id: entry.id.clone(),
                parent_id: parent_id.clone(),
                at_ms: entry.at_ms,
                message: entry.message.clone(),
                tool: entry.tool.clone(),
                recovery: recovery.as_deref().cloned(),
                evidence: evidence.clone(),
                finish_reason: entry.finish_reason.clone(),
                failure: entry.failure,
                bash: entry.bash.clone(),
                agent: entry.agent.clone(),
                agent_result: entry.agent_result.clone(),
                goal: entry.goal_round.clone(),
                reminder: entry.reminder.clone(),
                job_notice: entry.job_notice.clone(),
                swarm_wake: entry.swarm_wake.clone(),
                response: entry.response.clone(),
                user_input: user_input.clone(),
                turn: turn.clone(),
                context_anchor: context_anchor.clone(),
            },
            Self::Other(entry) => (**entry).clone(),
        }
    }
}
