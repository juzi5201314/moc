use super::entries::Entry;
use super::state::SessionState;
use super::stored::StoredEntry;
use moc_llm::Message;

/// 冷加载后的驻留堆容量估算；直接按核心字段长度累加，避免加载大会话时对每条日志做 JSON 序列化。
/// 返回值仅作为缓存驱逐权重，不是分配器或 RSS 的精确统计。
pub(super) fn state_cache_bytes(state: &SessionState) -> usize {
    state.entries.iter().fold(0usize, |total, entry| {
        let bytes = match entry {
            StoredEntry::Message {
                entry,
                parent_id,
                user_input,
                turn,
                context_anchor,
                recovery,
                evidence,
            } => {
                let mut size = message_storage_bytes(&entry.message)
                    .saturating_add(entry.id.len())
                    .saturating_add(parent_id.as_ref().map_or(0, String::len))
                    .saturating_add(evidence.as_ref().map_or(0, serialized_bytes))
                    .saturating_add(entry.error.as_ref().map_or(0, String::len));
                if let Some(turn) = turn {
                    size = size.saturating_add(serialized_bytes(turn));
                }
                if let Some(tool) = &entry.tool {
                    size = size
                        .saturating_add(tool.tool_call_id.len())
                        .saturating_add(tool.display.as_ref().map_or(0, String::len))
                        .saturating_add(tool.diff.as_ref().map_or(0, tool_diff_bytes));
                }
                if let Some(bash) = &entry.bash {
                    size = size.saturating_add(bash.command.len());
                }
                if let Some(agent) = &entry.agent {
                    size = size
                        .saturating_add(agent.from_id.len())
                        .saturating_add(agent.from_title.len());
                }
                if let Some(goal) = &entry.goal_round {
                    size = size.saturating_add(goal.goal_id.len());
                }
                if let Some(reminder) = &entry.reminder {
                    for item in &reminder.items {
                        size = size
                            .saturating_add(item.key.len())
                            .saturating_add(item.digest.len());
                    }
                }
                if let Some(wake) = &entry.swarm_wake {
                    size = size.saturating_add(wake.swarm_id.len());
                }
                if let Some(recovery) = recovery.as_deref() {
                    size = size.saturating_add(std::mem::size_of_val(recovery));
                }
                if let Some(super::entries::ToolRecovery::Suspended { wait }) = recovery.as_deref()
                {
                    use super::entries::{FusionWait, ToolWait};
                    let handoff = |wait: &FusionWait| {
                        wait.agent_id.len() + wait.handoff_id.as_ref().map_or(0, String::len)
                    };
                    size = size.saturating_add(match wait {
                        ToolWait::Execute { arguments, .. } => {
                            arguments.as_ref().map_or(0, String::len)
                        }
                        ToolWait::Agents { agent_ids, fusion } => {
                            std::mem::size_of_val(agent_ids.as_slice())
                                + agent_ids.iter().map(String::len).sum::<usize>()
                                + fusion.as_ref().map_or(0, handoff)
                        }
                        ToolWait::Sidekick(wait) => handoff(wait),
                    });
                }
                if let Some(input) = user_input {
                    match input {
                        super::entries::UserInput::PlanExecution(text)
                        | super::entries::UserInput::BeforeSkill(text) => {
                            size = size.saturating_add(text.len());
                        }
                        super::entries::UserInput::Manual
                        | super::entries::UserInput::Generated => {}
                    }
                }
                if let Some(anchor) = context_anchor {
                    size = size.saturating_add(anchor.model.len()).saturating_add(64);
                }
                if entry.failure.is_some() {
                    size = size.saturating_add(48);
                }
                size
            }
            StoredEntry::Other(entry) => entry_heap_bytes(entry).saturating_mul(2),
        };
        total.saturating_add(bytes).saturating_add(1024)
    })
}

fn tool_diff_bytes(diff: &moc_protocol::ToolDiff) -> usize {
    diff.files.iter().fold(0usize, |acc, file| {
        acc.saturating_add(file.path.len())
            .saturating_add(file.hunks.iter().fold(0usize, |hunk_acc, hunk| {
                hunk_acc.saturating_add(hunk.lines.iter().fold(0usize, |line_acc, line| {
                    line_acc.saturating_add(line.text.len()).saturating_add(32)
                }))
            }))
    })
}

fn json_value_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(s) => s.len(),
        serde_json::Value::Array(items) => items.iter().fold(0usize, |acc, item| {
            acc.saturating_add(json_value_bytes(item))
                .saturating_add(24)
        }),
        serde_json::Value::Object(map) => map.iter().fold(0usize, |acc, (key, item)| {
            acc.saturating_add(key.len())
                .saturating_add(json_value_bytes(item))
                .saturating_add(32)
        }),
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => 16,
    }
}

fn entry_heap_bytes(entry: &Entry) -> usize {
    match entry {
        Entry::Header {
            cwd,
            model,
            title,
            agent,
            ..
        } => cwd
            .len()
            .saturating_add(model.len())
            .saturating_add(title.len())
            .saturating_add(agent.as_ref().map_or(0, |meta| {
                meta.preset
                    .as_ref()
                    .map_or(0, String::len)
                    .saturating_add(meta.prompt.as_ref().map_or(0, String::len))
                    .saturating_add(meta.output_schema.as_ref().map_or(0, json_value_bytes))
            }))
            .saturating_add(128),
        Entry::Compaction {
            summary,
            reminder,
            instructions,
            native,
            ..
        } => summary
            .len()
            .saturating_add(reminder.as_ref().map_or(0, String::len))
            .saturating_add(instructions.as_ref().map_or(0, String::len))
            .saturating_add(native.as_ref().map_or(0, |value| json_value_bytes(value)))
            .saturating_add(128),
        Entry::SwarmCommit { commit, .. } => commit.sessions.iter().fold(128usize, |acc, id| {
            acc.saturating_add(id.len()).saturating_add(24)
        }),
        Entry::Plan {
            title,
            path,
            markdown,
            review,
            ..
        } => title
            .len()
            .saturating_add(path.len())
            .saturating_add(markdown.len())
            .saturating_add(review.as_ref().map_or(0, serialized_bytes))
            .saturating_add(128),
        Entry::PlanReview { checkpoint, .. } => serialized_bytes(checkpoint),
        Entry::PlanActivity { activity, .. } => serialized_bytes(activity),
        Entry::Boost { change, .. } => serialized_bytes(change),
        Entry::Turbo { summary, .. } => serialized_bytes(summary),
        Entry::PlanFeedback {
            annotations, note, ..
        } => annotations
            .iter()
            .fold(note.as_ref().map_or(64, String::len), |acc, item| {
                acc.saturating_add(item.body.len())
                    .saturating_add(item.quote.len())
                    .saturating_add(48)
            }),
        Entry::ChildTool {
            call,
            review,
            evidence,
            ..
        } => call
            .name
            .len()
            .saturating_add(call.arguments.len())
            .saturating_add(call.result.len())
            .saturating_add(call.display.as_ref().map_or(0, String::len))
            .saturating_add(call.diff.as_ref().map_or(0, tool_diff_bytes))
            .saturating_add(review.as_ref().map_or(0, serialized_bytes))
            .saturating_add(evidence.as_ref().map_or(0, serialized_bytes))
            .saturating_add(96),
        Entry::PtcState { change, .. } => match change {
            super::entries::PtcStateChange::Put { key, value } => key
                .len()
                .saturating_add(json_value_bytes(value))
                .saturating_add(64),
            super::entries::PtcStateChange::Delete { key } => key.len().saturating_add(48),
        },
        Entry::ClmContext { content, .. } => content.len().saturating_add(64),
        Entry::AgentDelivery { candidate, .. } => candidate.len().saturating_add(64),
        Entry::AgentYield {
            report,
            result,
            changes,
            ..
        } => report
            .len()
            .saturating_add(result.as_ref().map_or(0, json_value_bytes))
            .saturating_add(changes.iter().fold(0usize, |acc, item| {
                acc.saturating_add(item.len()).saturating_add(24)
            }))
            .saturating_add(64),
        Entry::GoalChange { goal, .. } => goal
            .as_ref()
            .map_or(32, |item| item.objective.len().saturating_add(96)),
        Entry::Todos { phases, .. } => phases.iter().fold(64usize, |acc, phase| {
            acc.saturating_add(phase.phase.len())
                .saturating_add(phase.items.iter().fold(0usize, |task_acc, item| {
                    task_acc
                        .saturating_add(item.task.len())
                        .saturating_add(item.reason.as_ref().map_or(0, String::len))
                        .saturating_add(48)
                }))
        }),
        Entry::FusionHandoff { context, .. } => {
            context.as_ref().map_or(64, String::len).saturating_add(64)
        }
        Entry::SessionSuspend {
            detail,
            terminated_jobs,
            ..
        } => detail.as_ref().map_or(64, String::len).saturating_add(
            terminated_jobs.iter().fold(0usize, |acc, job| {
                acc.saturating_add(job.len()).saturating_add(24)
            }),
        ),
        Entry::DegradationNotice { notice, .. } => notice
            .wave_id
            .len()
            .saturating_add(notice.model.len())
            .saturating_add(notice.summary.len())
            .saturating_add(
                notice
                    .evidence
                    .iter()
                    .fold(64usize, |acc, line| acc.saturating_add(line.len())),
            ),
        Entry::DegradationDismiss { wave_id, .. } => wave_id.len().saturating_add(64),
        Entry::Usage { model, .. } | Entry::ModelChange { model, .. } => {
            model.len().saturating_add(96)
        }
        Entry::TitleChange { title, .. } => title.len().saturating_add(64),
        Entry::GrillDecisions { decisions, .. } => decisions.iter().fold(64usize, |acc, item| {
            acc.saturating_add(item.question.len())
                .saturating_add(item.answer.len())
                .saturating_add(48)
        }),
        Entry::Message { .. }
        | Entry::EngineChange { .. }
        | Entry::PlanMode { .. }
        | Entry::GrillChange { .. }
        | Entry::WorkflowActivated { .. }
        | Entry::AutonomyChange { .. }
        | Entry::PermissionChange { .. }
        | Entry::FastModeChange { .. }
        | Entry::WorktreeChange { .. }
        | Entry::ResetBoundary { .. }
        | Entry::ReasoningBoundary { .. }
        | Entry::MediaBoundary { .. }
        | Entry::FusionAnchor { .. }
        | Entry::FusionPending { .. } => 96,
    }
}

pub(super) fn message_storage_bytes(message: &Message) -> usize {
    message.content.heap_capacity_bytes()
}

/// 单条搜索语料文本项的堆字节估算（原始文本 + 预折叠小写文本 + 条目 ID + 结构体开销）。
pub(super) fn search_text_item_bytes(
    entry_id: &str,
    text: &str,
    lowered: &str,
    struct_bytes: usize,
) -> usize {
    entry_id
        .len()
        .saturating_add(text.len())
        .saturating_add(lowered.len())
        .saturating_add(struct_bytes)
}

/// 缓存键与元数据开销估算，避免大量空 transcript 绕过字节预算。
pub(super) fn search_entry_overhead_bytes(path: &std::path::Path, struct_bytes: usize) -> usize {
    path.as_os_str()
        .len()
        .saturating_mul(2)
        .saturating_add(struct_bytes)
        .saturating_add(64)
}

pub(super) fn serialized_bytes(value: &impl serde::Serialize) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let writer: &mut dyn std::io::Write = &mut counter;
    serde_json::to_writer(writer, value).expect("会话记录可序列化且计数写者不会失败");
    counter.0
}
