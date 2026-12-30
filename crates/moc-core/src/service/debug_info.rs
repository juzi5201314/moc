//! `/debuginfo` 仅统计保留历史中的工具终态和压缩记录。

use super::{CoreInner, to_rpc};
use moc_i18n::t;
use moc_protocol::{
    RpcError, SessionDebugInfoResult, ToolStatus, ToolUsageCounts, ToolUsageRow,
    TranscriptChildCall, TranscriptEntry,
};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

pub(super) async fn report(
    inner: &CoreInner,
    session_id: &str,
) -> Result<SessionDebugInfoResult, RpcError> {
    let record = inner.sessions.get(session_id).await.map_err(to_rpc)?;
    let (transcript, children) = {
        let state = record.state.lock().await;
        (
            Arc::clone(&state.transcript),
            Arc::clone(&state.child_calls),
        )
    };
    // 冻结的消息可能需要解码；不占用异步执行线程或持有会话状态锁。
    moc_shared::task::spawn_blocking(move || {
        let stats = collect(&transcript, &children);
        build_result(stats, &transcript)
    })
    .await
    .map_err(|error| to_rpc(crate::CoreError::Session(error.to_string())))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    completed: u64,
    error: u64,
    denied: u64,
    cancelled: u64,
    pending: u64,
}

impl Counts {
    fn add(&mut self, status: Option<ToolStatus>) {
        match status {
            Some(ToolStatus::Completed) => self.completed += 1,
            Some(ToolStatus::Error) => self.error += 1,
            Some(ToolStatus::Denied) => self.denied += 1,
            Some(ToolStatus::Cancelled) => self.cancelled += 1,
            None => self.pending += 1,
        }
    }

    fn calls(&self) -> u64 {
        self.completed + self.error + self.denied + self.cancelled + self.pending
    }

    fn merge(&mut self, other: &Self) {
        self.completed += other.completed;
        self.error += other.error;
        self.denied += other.denied;
        self.cancelled += other.cancelled;
        self.pending += other.pending;
    }

    fn to_dto(&self) -> ToolUsageCounts {
        ToolUsageCounts {
            calls: self.calls(),
            completed: self.completed,
            error: self.error,
            denied: self.denied,
            cancelled: self.cancelled,
            pending: self.pending,
        }
    }

    fn rate(&self) -> String {
        let finished = self.completed + self.error;
        if finished == 0 {
            "—".into()
        } else {
            let tenths = (u128::from(self.completed) * 1000 + u128::from(finished) / 2)
                / u128::from(finished);
            format!("{}.{:01}%", tenths / 10, tenths % 10)
        }
    }
}

fn collect(
    transcript: &[Arc<TranscriptEntry>],
    children: &[TranscriptChildCall],
) -> HashMap<String, Counts> {
    // 避免借用已归档消息的内部切片触发永久解冻；工具名和调用 ID 数量远小于正文体积。
    let mut outcomes: HashMap<String, ToolStatus> = HashMap::new();
    for entry in transcript {
        if entry.bash.is_some() {
            continue;
        }
        if let Some(tool) = &entry.tool {
            outcomes.insert(tool.tool_call_id.clone(), tool.status);
        } else if entry.message.role == moc_llm::Role::Tool
            && entry.message.content.tool_result_ids().next().is_some()
        {
            // 旧日志可能只有工具结果，没有 ToolExecution 元数据。
            entry.message.content.with_parts(|parts| {
                for part in parts {
                    if let moc_llm::ContentPart::ToolResult(result) = part {
                        outcomes.insert(
                            result.tool_call_id.clone(),
                            if result.is_error {
                                ToolStatus::Error
                            } else {
                                ToolStatus::Completed
                            },
                        );
                    }
                }
            });
        }
    }
    let mut groups: HashMap<String, Counts> = HashMap::new();
    for entry in transcript {
        if entry.bash.is_some()
            || entry.message.role != moc_llm::Role::Assistant
            || entry.message.content.tool_call_ids().next().is_none()
        {
            continue;
        }
        entry.message.content.with_parts(|parts| {
            for part in parts {
                if let moc_llm::ContentPart::ToolCall(call) = part {
                    let status = outcomes.get(call.id.as_str()).copied();
                    if let Some(counts) = groups.get_mut(call.name.as_str()) {
                        counts.add(status);
                    } else {
                        let mut counts = Counts::default();
                        counts.add(status);
                        groups.insert(call.name.clone(), counts);
                    }
                }
            }
        });
    }
    // PTC 内部调用不在 transcript 中，每条只从 child_calls 统计一次。
    for call in children {
        if let Some(counts) = groups.get_mut(call.name.as_str()) {
            counts.add(Some(call.status));
        } else {
            let mut counts = Counts::default();
            counts.add(Some(call.status));
            groups.insert(call.name.clone(), counts);
        }
    }
    groups
}

fn build_result(
    groups: HashMap<String, Counts>,
    transcript: &[Arc<TranscriptEntry>],
) -> SessionDebugInfoResult {
    let compaction_history: Vec<_> = transcript
        .iter()
        .filter_map(|entry| entry.compaction.clone())
        .collect();
    let compactions = compaction_history.len();
    let mut rows: Vec<_> = groups.into_iter().collect();
    rows.sort_unstable_by(|(left_name, left), (right_name, right)| {
        right
            .calls()
            .cmp(&left.calls())
            .then_with(|| left_name.cmp(right_name))
    });
    let mut text = t!("core.debug.title").into_owned();
    let mut total = Counts::default();
    let mut tools = Vec::with_capacity(rows.len());
    for (name, counts) in rows {
        append_counts(&mut text, &name, &counts);
        tools.push(ToolUsageRow {
            name,
            counts: counts.to_dto(),
        });
        total.merge(&counts);
    }
    append_counts(&mut text, &t!("core.debug.total"), &total);
    let _ = write!(text, "\n{}", t!("core.debug.compactions", n = compactions));
    SessionDebugInfoResult {
        text,
        tools,
        total: total.to_dto(),
        compactions: compactions as u64,
        compaction_history,
    }
}

fn append_counts(text: &mut String, name: &str, counts: &Counts) {
    let _ = write!(
        text,
        "{}",
        t!(
            "core.debug.row",
            name = name,
            calls = counts.calls(),
            ok = counts.completed,
            err = counts.error,
            rate = counts.rate()
        )
    );
    for (key, count) in [
        ("core.debug.denied", counts.denied),
        ("core.debug.cancelled", counts.cancelled),
        ("core.debug.pending", counts.pending),
    ] {
        if count != 0 {
            let _ = write!(text, " · {} {count}", t!(key));
        }
    }
    text.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_llm::{ContentPart, Message, Role, ToolCall};
    use moc_protocol::{ToolExecution, session::CompactionInfo};

    fn entry(message: Message, tool: Option<ToolExecution>) -> Arc<TranscriptEntry> {
        Arc::new(TranscriptEntry {
            compaction: None,
            degradation: None,
            id: String::new(),
            at_ms: 0,
            message,
            tool,
            bash: None,
            agent: None,
            agent_result: None,
            goal_round: None,
            reminder: None,
            plan_execution: false,
            plan_execution_start: false,
            job_notice: None,
            swarm_wake: None,
            response: None,
            finish_reason: None,
            failure: None,
            error: None,
        })
    }

    #[test]
    fn tool_counts_keep_outcomes_and_nested_calls_distinct() {
        let ids = ["ok", "error", "denied", "cancelled", "pending", "legacy"];
        let calls = ids
            .iter()
            .map(|id| ContentPart::ToolCall(ToolCall::new(*id, "read", "{}")))
            .collect::<Vec<_>>();
        let mut transcript = vec![entry(
            Message {
                role: Role::Assistant,
                content: calls.into(),
            },
            None,
        )];
        for (id, status) in ids.iter().zip([
            ToolStatus::Completed,
            ToolStatus::Error,
            ToolStatus::Denied,
            ToolStatus::Cancelled,
        ]) {
            transcript.push(entry(
                Message::tool_result(*id, "", true),
                Some(ToolExecution {
                    approval: None,
                    tool_call_id: (*id).into(),
                    status,
                    duration_ms: None,
                    diff: None,
                    display: None,
                }),
            ));
        }
        transcript.push(entry(Message::tool_result("legacy", "", false), None));
        let mut manual = entry(Message::tool_result("ok", "", true), None);
        Arc::get_mut(&mut manual).unwrap().bash = Some(moc_protocol::BashCommand {
            command: "false".into(),
            exclude_from_context: true,
        });
        transcript.push(manual);
        let children = [TranscriptChildCall {
            id: "nested".into(),
            parent_tool_call_id: "execute".into(),
            name: "read".into(),
            arguments: "{}".into(),
            result: String::new(),
            status: ToolStatus::Completed,
            duration_ms: None,
            diff: None,
            display: None,
        }];
        let history = [
            CompactionInfo {
                method: "soft".into(),
                model: None,
                tokens_before: 120_000,
                tokens_after: 24_000,
                duration_ms: None,
                full: None,
                stages: Vec::new(),
            },
            CompactionInfo {
                method: "shake".into(),
                model: None,
                tokens_before: 269_340,
                tokens_after: 163_047,
                duration_ms: Some(391),
                full: Some(false),
                stages: Vec::new(),
            },
        ];
        for info in &history {
            let mut checkpoint = entry(Message::custom(""), None);
            Arc::get_mut(&mut checkpoint).unwrap().compaction = Some(info.clone());
            transcript.push(checkpoint);
        }
        let stats = collect(&transcript, &children);
        assert_eq!(
            stats["read"],
            Counts {
                completed: 3,
                error: 1,
                denied: 1,
                cancelled: 1,
                pending: 1
            }
        );
        assert_eq!(stats["read"].calls(), 7);
        assert_eq!(stats["read"].rate(), "75.0%");
        assert_eq!(
            Counts {
                denied: 2,
                cancelled: 1,
                ..Counts::default()
            }
            .rate(),
            "—"
        );
        let result = build_result(stats, &transcript);
        assert_eq!(result.compactions, 2);
        assert_eq!(result.compaction_history, history);
        assert_eq!(result.tools.len(), 1);
        assert_eq!(result.tools[0].name, "read");
        assert_eq!(result.tools[0].counts.calls, 7);
        assert_eq!(result.total.completed, 3);
        assert!(result.text.contains("read: 7 calls"));
    }
}
