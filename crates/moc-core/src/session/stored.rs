//! 内存中的日志顺序只保存共享展示记录与少量日志专属字段。
//! 对外持久化仍使用 Entry；消息元数据不在两份大数组中重复存储。
use super::entries::{Entry, PersistedContextAnchor, PromptFailure, UserInput};
use moc_protocol::TranscriptEntry;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum StoredEntry {
    Message {
        parent_id: Option<String>,
        entry: Arc<TranscriptEntry>,
        user_input: Option<UserInput>,
        context_anchor: Option<Box<PersistedContextAnchor>>,
        failure: Option<PromptFailure>,
    },
    Other(Box<Entry>),
}

impl StoredEntry {
    pub(super) fn new(log: Entry, projected: Option<Arc<TranscriptEntry>>) -> Self {
        match log {
            Entry::Message {
                parent_id,
                user_input,
                context_anchor,
                failure,
                ..
            } => Self::Message {
                parent_id,
                user_input,
                context_anchor,
                failure,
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

    pub fn message_entry(&self) -> Option<&TranscriptEntry> {
        match self {
            Self::Message { entry, .. } => Some(entry),
            Self::Other(_) => None,
        }
    }

    pub fn to_entry(&self) -> Entry {
        match self {
            Self::Message {
                parent_id,
                entry,
                user_input,
                context_anchor,
                failure,
            } => Entry::Message {
                id: entry.id.clone(),
                parent_id: parent_id.clone(),
                at_ms: entry.at_ms,
                message: entry.message.clone(),
                tool: entry.tool.clone(),
                finish_reason: entry.finish_reason.clone(),
                failure: *failure,
                bash: entry.bash.clone(),
                agent: entry.agent.clone(),
                agent_result: entry.agent_result.clone(),
                goal: entry.goal_round.clone(),
                reminder: entry.reminder.clone(),
                job_notice: entry.job_notice.clone(),
                response: entry.response.clone(),
                user_input: user_input.clone(),
                context_anchor: context_anchor.clone(),
            },
            Self::Other(entry) => (**entry).clone(),
        }
    }
}
