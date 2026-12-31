//! 会话恢复：`SessionLoadResult.entries` → 转写块。
//!
//! transcript 里 assistant 消息携带 ToolCall、后随的 Tool 消息携带
//! ToolResult；恢复时按 tool_call_id 把结果回填到调用块上。

use moc_protocol::methods::{
    ToolExecution, ToolStatus, TranscriptEntry, session::TranscriptChildCall,
};
use moc_protocol::{ContentPart, Role};

use crate::transcript::{Block, Entry, ToolCallBlock};

/// 把 transcript 条目折叠成渲染块。
pub fn blocks_from_entries(entries: &[TranscriptEntry]) -> Vec<Entry> {
    let mut blocks: Vec<Entry> = Vec::new();
    // tool_call_id → 已创建工具块的下标（结果回填用）
    let mut call_index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for record in entries {
        let TranscriptEntry { message, tool, .. } = record;
        if let Some(command) = &record.bash {
            if let Some(tool) = tool {
                blocks.push(Entry::new(Block::Tool(Box::new(ToolCallBlock {
                    id: tool.tool_call_id.clone(),
                    batch_id: None,
                    parent_id: None,
                    name: "bash".into(),
                    arguments: serde_json::to_string(command).expect("Bash 参数可序列化"),
                    status: Some(tool.status),
                    result: Some(message.text()),
                    diff: None,
                    duration_ms: tool.duration_ms,
                    running: false,
                    progress: None,
                    job_id: None,
                    live_output: None,
                    preview: None,
                    images: Vec::new(),
                }))));
            }
            continue;
        }
        // 代理消息：带来源元数据的卡片，而不是用户输入。
        if let Some(meta) = &record.agent {
            blocks.push(Entry::new(Block::AgentMessage {
                meta: meta.clone(),
                body: message.text(),
            }));
            continue;
        }
        if let Some(meta) = &record.agent_result {
            blocks.push(Entry {
                at_ms: Some(record.at_ms),
                ..Entry::new(Block::AgentResult {
                    meta: meta.clone(),
                    body: message.text(),
                })
            });
            continue;
        }
        // 任务通知：送达模型的原文带 `job_notice` 快照，恢复成任务卡片。
        if let Some(job) = &record.job_notice {
            blocks.push(Entry {
                at_ms: Some(record.at_ms),
                ..Entry::new(Block::job_notice(job.clone(), message.text()))
            });
            continue;
        }
        // goal 续跑轮：带轮次标记的用户消息，恢复成独立卡片而不是普通输入。
        if let Some(meta) = &record.goal_round {
            blocks.push(Entry::new(Block::GoalRound {
                meta: meta.clone(),
                body: message.text(),
            }));
            continue;
        }
        // 蜂群系统唤醒：独立活动行/卡片，不冒充用户输入。
        if let Some(meta) = &record.swarm_wake {
            blocks.push(Entry {
                at_ms: Some(record.at_ms),
                ..Entry::new(Block::SwarmWake {
                    entry_id: Some(record.id.clone()),
                    meta: meta.clone(),
                    body: message.text(),
                })
            });
            continue;
        }
        if let Some(notice) = &record.degradation {
            if !notice.dismissed {
                blocks.push(Entry {
                    at_ms: Some(record.at_ms),
                    ..Entry::new(Block::Note {
                        text: format_degradation_note(notice),
                        tone: crate::transcript::NoteTone::Warn,
                    })
                });
            }
            continue;
        }
        // 原地执行沿用计划卡；新会话没有计划卡，保留开场的执行指令。
        if record.reminder.is_some() || (record.plan_execution && !record.plan_execution_start) {
            continue;
        }
        match message.role {
            Role::Custom => {
                if matches!(
                    &record.finish_reason,
                    Some(moc_protocol::FinishReason::Other(kind)) if kind == "error"
                ) {
                    if let Some(error) = record
                        .error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        blocks.push(Entry::new(Block::Note {
                            text: moc_i18n::t!(
                                "tui.event.error_fmt",
                                message = error,
                                retryable = ""
                            )
                            .into_owned(),
                            tone: crate::transcript::NoteTone::Error,
                        }));
                    } else if let Some(failure) = record.failure {
                        blocks.push(Entry::new(Block::Note {
                            text: format_prompt_failure(failure),
                            tone: crate::transcript::NoteTone::Error,
                        }));
                    } else {
                        blocks.push(Entry::new(Block::Note {
                            text: moc_i18n::t!("tui.event.incomplete_error").into_owned(),
                            tone: crate::transcript::NoteTone::Error,
                        }));
                    }
                }
            }
            Role::User => {
                let text = content_text(&message.content);
                if !text.is_empty() {
                    blocks.push(Entry::new(Block::User { text }));
                }
            }
            Role::Assistant => {
                let batch_id =
                    (message.tool_calls().count() > 1).then(|| format!("history-{}", record.id));
                let mut last_thinking_index = None;
                for part in &message.content {
                    match part {
                        ContentPart::Text(text) => {
                            blocks.push(Entry::new(Block::Assistant { text: text.clone() }));
                        }
                        ContentPart::Reasoning(reasoning) => {
                            if let Some(text) = reasoning.display_text()
                                && !text.trim().is_empty()
                            {
                                last_thinking_index = Some(blocks.len());
                                blocks.push(Entry::new(Block::Thinking {
                                    text,
                                    reasoning_tokens: None,
                                    duration_ms: None,
                                }));
                            }
                        }
                        ContentPart::ToolCall(call) => {
                            let block = ToolCallBlock {
                                id: call.id.clone(),
                                batch_id: batch_id.clone(),
                                parent_id: None,
                                name: call.name.clone(),
                                arguments: call.arguments.clone(),
                                status: None,
                                result: None,
                                diff: None,
                                duration_ms: None,
                                running: false,
                                progress: None,
                                job_id: None,
                                live_output: None,
                                preview: None,
                                images: Vec::new(),
                            };
                            call_index.insert(call.id.clone(), blocks.len());
                            blocks.push(Entry::new(Block::Tool(Box::new(block))));
                        }
                        _ => {}
                    }
                }
                if let (Some(index), Some(response)) =
                    (last_thinking_index, record.response.as_ref())
                    && let Block::Thinking {
                        reasoning_tokens,
                        duration_ms,
                        ..
                    } = &mut blocks[index].block
                {
                    *reasoning_tokens = response.reasoning_tokens;
                    *duration_ms = response.reasoning_duration_ms;
                }
            }
            Role::Tool => {
                for part in &message.content {
                    let ContentPart::ToolResult(result) = part else {
                        continue;
                    };
                    if let Some(&index) = call_index.get(&result.tool_call_id)
                        && let Some(entry) = blocks.get_mut(index)
                        && let Block::Tool(tool) = &mut entry.block
                    {
                        tool.status = Some(if result.is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Completed
                        });
                        tool.result = Some(result.content.clone());
                        entry.touch();
                    }
                }
            }
            _ => {}
        }
        // 恢复条目的终态（含 denied / cancelled）
        if let Some(ToolExecution {
            approval: _,
            tool_call_id,
            status,
            duration_ms,
            diff,
            display: _,
        }) = tool
            && let Some(&index) = call_index.get(tool_call_id)
            && let Some(entry) = blocks.get_mut(index)
            && let Block::Tool(tool_block) = &mut entry.block
        {
            tool_block.status = Some(*status);
            tool_block.duration_ms = *duration_ms;
            tool_block.diff.clone_from(diff);
            tool_block.running = false;
            entry.touch();
        }
    }
    blocks
}

/// 在模型 transcript 基础上恢复 PTC 子工具，并按父调用插入层级块。
pub fn blocks_from_entries_with_children(
    entries: &[TranscriptEntry],
    child_calls: &[TranscriptChildCall],
) -> Vec<Entry> {
    let mut blocks = blocks_from_entries(entries);
    let mut next_positions = std::collections::HashMap::<String, usize>::new();
    for child in child_calls {
        let Some(parent_index) = blocks.iter().position(|entry| {
            matches!(&entry.block, Block::Tool(tool) if tool.id == child.parent_tool_call_id)
        }) else {
            continue;
        };
        let insert_at = next_positions
            .get(&child.parent_tool_call_id)
            .copied()
            .unwrap_or(parent_index + 1);
        for position in next_positions.values_mut() {
            if *position >= insert_at {
                *position += 1;
            }
        }
        let block = ToolCallBlock {
            id: child.id.clone(),
            batch_id: None,
            parent_id: Some(child.parent_tool_call_id.clone()),
            name: child.name.clone(),
            arguments: child.arguments.clone(),
            status: Some(child.status),
            result: Some(child.result.clone()),
            diff: child.diff.clone(),
            duration_ms: child.duration_ms,
            running: false,
            progress: None,
            job_id: None,
            live_output: None,
            preview: None,
            images: Vec::new(),
        };
        blocks.insert(insert_at, Entry::new(Block::Tool(Box::new(block))));
        next_positions.insert(child.parent_tool_call_id.clone(), insert_at + 1);
    }
    blocks
}

/// `@` 附件注入块还原成 chip 标记：`[file path]` / `[dir path]`，按路径引用的文件是
/// `[#name path]`；图片标签块返回空串——紧随其后的图片块自己显示为 `[image#N]`。
fn attachment_marker(text: &str) -> Option<String> {
    let attachment = moc_shared::attach::parse_attachment(text)?;
    Some(match (attachment.path, attachment.reference) {
        (None, _) => String::new(),
        (Some(path), Some(reference)) => format!("[{reference} {path}]"),
        (Some(path), None) => format!("[{} {path}]", attachment.kind),
    })
}

/// 用户消息正文还原成输入时的形态：图片块按顺序显示为 `[image#N]` 标记，
/// 连续文本块之间补回换行；其余块不展示。
pub(crate) fn content_text(parts: &[ContentPart]) -> String {
    let mut out = String::new();
    let mut images = 0usize;
    let mut previous_text = false;
    let mut label = None;
    for part in parts {
        let previous_label = label.take();
        match part {
            ContentPart::Text(text) => {
                if let Some(number) = moc_shared::attach::image_number(text) {
                    label = Some(number);
                    continue;
                }
                if let Some(number) = previous_label
                    && text == "[image omitted]"
                {
                    out.push_str(&format!("[image#{number}]"));
                    previous_text = false;
                    continue;
                }
                if let Some(marker) = attachment_marker(text) {
                    if marker.is_empty() {
                        continue;
                    }
                    if previous_text {
                        out.push('\n');
                    }
                    out.push_str(&marker);
                    previous_text = false;
                    continue;
                }
                if previous_text {
                    out.push('\n');
                }
                out.push_str(text);
                previous_text = true;
            }
            ContentPart::Image { .. } => {
                images = previous_label.unwrap_or(images + 1);
                out.push_str(&format!("[image#{images}]"));
                previous_text = false;
            }
            _ => previous_text = false,
        }
    }
    out
}

/// 将持久化的脱敏失败诊断字段拼成紧凑的一行说明；无有效字段时回退通用错误提示。
fn format_prompt_failure(failure: moc_protocol::methods::PromptFailure) -> String {
    use moc_protocol::methods::{FailureCategory, FailurePhase};

    let mut parts: Vec<String> = Vec::new();
    if let Some(status) = failure.http_status {
        parts.push(format!("HTTP {status}"));
    }
    let category = match failure.category {
        FailureCategory::Transport => Some(moc_i18n::t!("tui.event.failure_cat_transport")),
        FailureCategory::Api => Some(moc_i18n::t!("tui.event.failure_cat_api")),
        FailureCategory::Stream => Some(moc_i18n::t!("tui.event.failure_cat_stream")),
        FailureCategory::Decode => Some(moc_i18n::t!("tui.event.failure_cat_decode")),
        FailureCategory::Encode => Some(moc_i18n::t!("tui.event.failure_cat_encode")),
        FailureCategory::Capacity => Some(moc_i18n::t!("tui.event.failure_cat_capacity")),
        FailureCategory::Persistent => Some(moc_i18n::t!("tui.event.failure_cat_persistent")),
        FailureCategory::Guard => Some(moc_i18n::t!("tui.event.failure_cat_guard")),
        FailureCategory::Validation => Some(moc_i18n::t!("tui.event.failure_cat_validation")),
        FailureCategory::Session => Some(moc_i18n::t!("tui.event.failure_cat_session")),
        FailureCategory::Io => Some(moc_i18n::t!("tui.event.failure_cat_io")),
        FailureCategory::Protocol => Some(moc_i18n::t!("tui.event.failure_cat_protocol")),
        FailureCategory::Tool => Some(moc_i18n::t!("tui.event.failure_cat_tool")),
        FailureCategory::Unknown => None,
    };
    if let Some(label) = category {
        parts.push(label.into_owned());
    }
    let redundant_phase = matches!(
        (failure.category, failure.phase),
        (FailureCategory::Stream, FailurePhase::Stream)
            | (FailureCategory::Tool, FailurePhase::ToolDispatch)
            | (FailureCategory::Api, FailurePhase::Request)
            | (
                FailureCategory::Validation | FailureCategory::Io | FailureCategory::Session,
                FailurePhase::Local
            )
    );
    if !redundant_phase {
        let phase = match failure.phase {
            FailurePhase::Preparation => Some(moc_i18n::t!("tui.event.failure_phase_preparation")),
            FailurePhase::Request => Some(moc_i18n::t!("tui.event.failure_phase_request")),
            FailurePhase::Stream => Some(moc_i18n::t!("tui.event.failure_phase_stream")),
            FailurePhase::Compaction => Some(moc_i18n::t!("tui.event.failure_phase_compaction")),
            FailurePhase::ToolDispatch => {
                Some(moc_i18n::t!("tui.event.failure_phase_tool_dispatch"))
            }
            FailurePhase::Local => Some(moc_i18n::t!("tui.event.failure_phase_local")),
            FailurePhase::Unknown => None,
        };
        if let Some(label) = phase {
            parts.push(label.into_owned());
        }
    }
    if let Some(attempts) = failure.attempts
        && attempts > 0
    {
        parts.push(if attempts == 1 {
            moc_i18n::t!("tui.event.failure_attempt_one").into_owned()
        } else {
            moc_i18n::t!("tui.event.failure_attempts_fmt", n = attempts).into_owned()
        });
    }
    if let Some(retryable) = failure.retryable {
        parts.push(
            if retryable {
                moc_i18n::t!("tui.event.failure_retryable")
            } else {
                moc_i18n::t!("tui.event.failure_non_retryable")
            }
            .into_owned(),
        );
    }
    let prefix = moc_i18n::t!("tui.event.incomplete_error");
    if parts.is_empty() {
        prefix.into_owned()
    } else {
        format!("{prefix} · {}", parts.join(" · "))
    }
}

/// 格式化疑似降智提醒的 TUI 便签正文（单行摘要 + 可选数值证据）。
pub fn format_degradation_note(notice: &moc_protocol::DegradationNoticeInfo) -> String {
    let head = moc_i18n::t!(
        "tui.event.degradation_note",
        summary = notice.summary.as_str()
    )
    .into_owned();
    if notice.evidence.is_empty() {
        head
    } else {
        format!("{head}\n{}", notice.evidence.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::methods::ToolStatus;
    use moc_protocol::{Message, ToolCall, ToolResult};

    fn entry(message: Message, tool: Option<ToolExecution>) -> TranscriptEntry {
        TranscriptEntry {
            compaction: None,
            id: "entry".into(),
            at_ms: 0,
            message,
            tool,
            bash: None,
            agent: None,
            goal_round: None,
            reminder: None,
            plan_execution: false,
            plan_execution_start: false,
            agent_result: None,
            job_notice: None,
            swarm_wake: None,
            response: None,
            degradation: None,
            finish_reason: None,
            failure: None,
            error: None,
        }
    }

    #[test]
    fn runtime_reminders_do_not_enter_the_scrollback() {
        let mut reminder = entry(
            Message::user_text("<system-reminder>Sandbox mode: full.</system-reminder>"),
            None,
        );
        reminder.reminder = Some(moc_protocol::ReminderStamp {
            items: vec![moc_protocol::ReminderItem {
                key: "sandbox".into(),
                digest: "abc".into(),
            }],
        });
        let entries = [entry(Message::user_text("你好"), None), reminder];
        let blocks = blocks_from_entries(&entries);
        assert_eq!(blocks.len(), 1, "提醒是模型内部状态，不该进 scrollback");
        assert!(matches!(
            &blocks[0].block,
            Block::User { text } if text == "你好"
        ));
    }

    #[test]
    fn pairs_tool_calls_with_results() {
        let call = ToolCall::new("call_1", "edit", "{\"path\":\"a.rs\"}");
        let diff = moc_protocol::methods::ToolDiff {
            files: vec![moc_protocol::methods::ToolFileDiff {
                path: "/repo/a.rs".into(),
                hunks: Vec::new(),
            }],
            truncated: false,
        };
        let entries = [
            entry(
                Message {
                    role: Role::User,
                    content: moc_protocol::message_content![ContentPart::Text("跑 ls".into())],
                },
                None,
            ),
            entry(
                Message {
                    role: Role::Assistant,
                    content: moc_protocol::message_content![
                        ContentPart::Text("执行命令".into()),
                        ContentPart::ToolCall(call),
                    ],
                },
                None,
            ),
            entry(
                Message {
                    role: Role::Tool,
                    content: moc_protocol::message_content![ContentPart::ToolResult(ToolResult {
                        tool_call_id: "call_1".into(),
                        content: "a.rs".into(),
                        is_error: false,
                        images: Vec::new(),
                    })],
                },
                Some(ToolExecution {
                    approval: None,
                    tool_call_id: "call_1".into(),
                    status: ToolStatus::Completed,
                    duration_ms: Some(12),
                    diff: Some(diff.clone()),
                    display: None,
                }),
            ),
        ];
        let blocks = blocks_from_entries(&entries);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0].block, Block::User { .. }));
        let Block::Tool(tool) = &blocks[2].block else {
            panic!("第三个块应是工具块");
        };
        assert_eq!(tool.status, Some(ToolStatus::Completed));
        assert_eq!(tool.result.as_deref(), Some("a.rs"));
        assert_eq!(
            tool.diff.as_ref(),
            Some(&diff),
            "历史回放要带回 edit 的 diff"
        );
    }

    #[test]
    fn restores_ptc_children_under_parent_tool() {
        let entries = [entry(
            Message {
                role: Role::Assistant,
                content: moc_protocol::message_content![ContentPart::ToolCall(ToolCall::new(
                    "parent", "execute", "{}",
                ))],
            },
            None,
        )];
        let diff = moc_protocol::methods::ToolDiff {
            files: vec![moc_protocol::methods::ToolFileDiff {
                path: "a.rs".into(),
                hunks: Vec::new(),
            }],
            truncated: false,
        };
        let children = [TranscriptChildCall {
            id: "parent:child".into(),
            parent_tool_call_id: "parent".into(),
            name: "read".into(),
            arguments: "{}".into(),
            result: "ok".into(),
            status: ToolStatus::Completed,
            duration_ms: Some(3),
            diff: Some(diff.clone()),
            display: None,
        }];
        let blocks = blocks_from_entries_with_children(&entries, &children);
        assert_eq!(blocks.len(), 2);
        let Block::Tool(child) = &blocks[1].block else {
            panic!("第二个块应是 PTC 子工具");
        };
        assert_eq!(child.parent_id.as_deref(), Some("parent"));
        assert_eq!(child.result.as_deref(), Some("ok"));
        assert_eq!(child.diff.as_ref(), Some(&diff), "子调用的 diff 要带回");
    }

    #[test]
    fn agent_message_entries_restore_as_cards() {
        let mut record = entry(Message::user_text("恢复后仍要看得到"), None);
        record.agent = Some(moc_protocol::methods::AgentMessageMeta {
            from_id: "ses_child".into(),
            from_title: "探查者".into(),
            delivery: moc_protocol::methods::AgentMessageOutcome::Woken,
        });
        let blocks = blocks_from_entries(&[record]);
        match blocks.as_slice() {
            [
                Entry {
                    block: Block::AgentMessage { meta, body },
                    ..
                },
            ] => {
                assert_eq!(meta.from_title, "探查者");
                assert_eq!(
                    meta.delivery,
                    moc_protocol::methods::AgentMessageOutcome::Woken
                );
                assert_eq!(body, "恢复后仍要看得到");
            }
            other => panic!("代理消息必须恢复成卡片：{other:?}"),
        }
    }

    #[test]
    fn restores_reasoning_duration_and_tokens_from_response_meta() {
        let mut record = entry(
            Message {
                role: Role::Assistant,
                content: moc_protocol::message_content![
                    ContentPart::Reasoning(moc_protocol::ReasoningBlock::Text {
                        text: "先查实现".into(),
                        signature: None,
                    }),
                    ContentPart::Text("完成".into()),
                ],
            },
            None,
        );
        record.response = Some(moc_protocol::ResponseMeta {
            model: "test/m".into(),
            block_ids: Vec::new(),
            text_spans: Vec::new(),
            reasoning_duration_ms: Some(1_450),
            reasoning_tokens: Some(320),
        });
        let blocks = blocks_from_entries(&[record]);
        assert!(matches!(
            &blocks[0].block,
            Block::Thinking {
                duration_ms: Some(1_450),
                reasoning_tokens: Some(320),
                ..
            }
        ));
    }

    #[test]
    fn restores_prompt_end_error_detail_and_structured_failure() {
        use crate::transcript::NoteTone;
        use moc_protocol::FinishReason;
        use moc_protocol::methods::{FailureCategory, FailurePhase, PromptFailure};

        let mut with_error = entry(
            Message {
                role: Role::Custom,
                content: moc_protocol::message_content![],
            },
            None,
        );
        with_error.finish_reason = Some(FinishReason::Other("error".into()));
        with_error.error = Some("HTTP 502 Bad Gateway".into());

        let mut with_failure = entry(
            Message {
                role: Role::Custom,
                content: moc_protocol::message_content![],
            },
            None,
        );
        with_failure.finish_reason = Some(FinishReason::Other("error".into()));
        with_failure.failure = Some(PromptFailure {
            category: FailureCategory::Api,
            phase: FailurePhase::Request,
            retryable: Some(false),
            attempts: Some(2),
            http_status: Some(429),
        });

        let mut bare = entry(
            Message {
                role: Role::Custom,
                content: moc_protocol::message_content![],
            },
            None,
        );
        bare.finish_reason = Some(FinishReason::Other("error".into()));

        let blocks = blocks_from_entries(&[with_error, with_failure, bare]);
        assert_eq!(blocks.len(), 3);
        match &blocks[0].block {
            Block::Note {
                text,
                tone: NoteTone::Error,
            } => assert!(text.contains("HTTP 502 Bad Gateway"), "{text}"),
            other => panic!("预期错误便签：{other:?}"),
        }
        match &blocks[1].block {
            Block::Note {
                text,
                tone: NoteTone::Error,
            } => {
                assert!(text.contains("HTTP 429"), "{text}");
                assert!(text.contains("2"), "{text}");
            }
            other => panic!("预期结构化失败便签：{other:?}"),
        }
        assert!(matches!(
            &blocks[2].block,
            Block::Note {
                tone: NoteTone::Error,
                text,
            } if !text.is_empty()
        ));
    }

    #[test]
    fn swarm_wake_entries_restore_as_swarm_wake_blocks() {
        let mut wake = entry(
            Message::custom(
                "Board update through #103. Read relevant posts with read_board before responding.",
            ),
            None,
        );
        wake.id = "e_wake".into();
        wake.at_ms = 42;
        wake.swarm_wake = Some(moc_protocol::methods::SwarmWakeMeta {
            swarm_id: "sw_1".into(),
            kind: moc_protocol::methods::SwarmWakeKind::Board,
            head: Some(103),
        });
        let blocks = blocks_from_entries(&[wake]);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].at_ms, Some(42));
        assert!(matches!(
            &blocks[0].block,
            Block::SwarmWake { entry_id, meta, body }
                if entry_id.as_deref() == Some("e_wake")
                    && meta.kind == moc_protocol::methods::SwarmWakeKind::Board
                    && meta.head == Some(103)
                    && body.contains("#103")
        ));
    }
}
