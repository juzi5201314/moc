use super::ReplayCall;
use super::RetryTrim;
use super::tools::NOT_EXECUTED;
use super::tools::SUSPENDED_WAIT;
use super::tools::persist_tool_result_with_images;
use super::tools::suspended_sidekick_id;
use crate::service::CoreInner;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::session::entries::Entry;
use crate::session::stored::StoredEntry;
use crate::tools::ToolOutput;
use moc_llm::FinishReason;
use moc_llm::Role;
use moc_protocol::RpcError;
use moc_protocol::methods::ToolStatus;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// 重新作答：把 `tool_call_id` 标识的 ask 调用截回未回答状态后原样重放，
/// 新答案落库为该调用的结果。
///
/// 调用方须先持提示锁——重放期间会话对外表现为「进行中的操作」。会话停在
/// 「等模型续跑」的状态，前端随后用 `session/retry` 让模型带着新答案继续。
pub(crate) async fn finish_reask(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    session_id: &str,
    record: &Arc<crate::session::SessionRecord>,
    call: moc_llm::ToolCall,
) -> Result<(), RpcError> {
    // 参数原样取自落库调用，走与首次提问完全相同的 Core 交互协调器管线。`prompt_id`
    // 只给前端标记请求归属；重放不在提示轮次里，用独立前缀避免误并入某个
    // live turn。
    let meta = record.state.lock().await.metadata();
    let cwd = Path::new(&meta.session.cwd);
    let project_config = inner.project_config(cwd).map_err(to_rpc)?;
    let accepts_image = project_config
        .resolve_model(&meta.model)
        .map(|model| model.capabilities.image)
        .unwrap_or(false);
    let runtime = inner.runtime(session_id).await;
    let epoch = inner
        .sessions
        .permission(session_id)
        .await
        .map_err(to_rpc)?;
    let grants = runtime.sandbox_grants(&epoch);
    let run_ctx = crate::tools::ask::AskRunContext {
        cwd,
        anchors: &runtime.anchors,
        config: &project_config,
        sandbox_grants: &grants,
        accepts_image,
    };
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let started = Instant::now();
    let outcome = match crate::tools::ask::run_ask(
        inner,
        &record.state,
        op,
        &format!("reask_{}", crate::ids::entry_id()),
        args,
        true,
        &run_ctx,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => error.into_outcome(),
    };
    let ToolOutput::Text(content) = outcome.content else {
        unreachable!("ask 只产生文本结果");
    };
    persist_tool_result_with_images(
        inner,
        session_id,
        call.id,
        content,
        outcome.images,
        outcome.is_error,
        outcome.status.unwrap_or(if outcome.is_error {
            ToolStatus::Error
        } else {
            ToolStatus::Completed
        }),
        started.elapsed().as_millis() as u64,
    )
    .await
    .map_err(to_rpc)
}

/// 判断 transcript 尾部是否带有正常结束标记。
///
/// 跳过记账/状态条目（Usage、ChildTool、PtcState、ModelChange、Compaction、Todos、
/// Plan、Reminder、Bash 等），按尾部可见消息角色判定：
/// - `Custom`（含 `finish_reason`）：`Stop` / `StopSequence` 为真。
/// - 连续 `Tool` 结果段：任一条带 `finish_reason == Some(Stop)` 即为真（EndTurn 同批后续调用可能含未执行占位）。
/// - `Assistant`：`Stop` / `StopSequence`、无工具调用且含可见输出为真。
/// - 其它情况（`User`、无 `finish_reason` 的 `Custom`、空记录）均为假。
pub(crate) fn turn_completed(entries: &[Entry]) -> bool {
    completed_tail(entries.iter().rev().filter_map(|entry| match entry {
        Entry::Message {
            message,
            finish_reason,
            ..
        } => Some((message, finish_reason.as_ref())),
        _ => None,
    }))
}

pub(super) fn stored_turn_completed(entries: &[StoredEntry]) -> bool {
    completed_tail(entries.iter().rev().filter_map(|stored| {
        let entry = stored.message_entry()?;
        Some((&entry.message, entry.finish_reason.as_ref()))
    }))
}

fn completed_tail<'a>(
    mut messages: impl Iterator<Item = (&'a moc_llm::Message, Option<&'a FinishReason>)>,
) -> bool {
    let Some((message, reason)) = messages.next() else {
        return false;
    };
    let stopped = matches!(
        reason,
        Some(FinishReason::Stop | FinishReason::StopSequence)
    );
    match message.role {
        Role::Custom => stopped,
        Role::Tool => {
            // EndTurn 后同批的未执行占位也在连续工具结果段里。
            reason == Some(&FinishReason::Stop)
                || messages
                    .take_while(|(message, _)| message.role == Role::Tool)
                    .any(|(_, reason)| reason == Some(&FinishReason::Stop))
        }
        Role::Assistant => {
            stopped && message.tool_calls().next().is_none() && has_visible_output(message)
        }
        _ => false,
    }
}

fn retry_bookkeeping(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::Usage { .. }
            | Entry::ModelChange { .. }
            | Entry::PermissionChange { .. }
            | Entry::ChildTool { .. }
            | Entry::PtcState { .. }
            | Entry::SessionSuspend { .. }
            | Entry::FusionPending { .. }
            | Entry::FusionHandoff { .. }
            | Entry::SwarmCommit { .. }
            | Entry::AgentYield { .. }
    )
}

/// 仅在需要重写时还原日志，只重连裁剪点之后的父链。
fn trimmed_entries(
    entries: &[StoredEntry],
    start: usize,
    keep: impl Fn(&StoredEntry) -> bool,
) -> Vec<Entry> {
    let mut kept = Vec::with_capacity(entries.len());
    kept.extend(entries[..start].iter().map(StoredEntry::to_entry));
    for stored in entries[start..].iter().filter(|entry| keep(entry)) {
        let mut entry = stored.to_entry();
        entry.set_parent_id(kept.last().expect("保留会话头").id().to_owned());
        kept.push(entry);
    }
    kept
}

/// 普通重试保留已计费用量、模型和权限选择、Fusion 交接状态和成员提交的新进展。
fn preserve_board(stored: &StoredEntry) -> bool {
    matches!(stored, StoredEntry::Other(entry) if matches!(
        **entry,
        Entry::SwarmCommit { .. }
            | Entry::ModelChange { .. }
            | Entry::PermissionChange { .. }
            | Entry::Usage { .. }
            | Entry::FusionHandoff { .. }
            | Entry::FusionPending { .. }
    ))
}

async fn is_sidekick_only_wait(
    inner: &CoreInner,
    session_id: &str,
    pending_sidekick: Option<&str>,
    handoff_agent: Option<&str>,
    arguments: &str,
) -> bool {
    let args: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
    let ids: Vec<String> = args
        .get("agent_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let summaries = inner.sessions.peer_summaries(session_id).await.ok();
    let is_sidekick_id = |id: &str| {
        if pending_sidekick == Some(id) || handoff_agent == Some(id) {
            return true;
        }
        summaries.as_ref().is_some_and(|list| {
            list.iter().any(|s| {
                s.info.id == id
                    && s.info.parent_session_id.as_deref() == Some(session_id)
                    && crate::agents::roles::is_sidekick(s.info.agent_preset.as_deref())
            })
        })
    };
    if !ids.is_empty() {
        return ids.iter().all(|id| is_sidekick_id(id));
    }
    if pending_sidekick.is_none() && handoff_agent.is_none() {
        return false;
    }
    let Some(list) = summaries else {
        return pending_sidekick.is_some();
    };
    let orphans = inner.sessions.orphan_marks(session_id).await;
    let registry = inner.agents.lock().await;
    let has_other_active = list.iter().any(|s| {
        if s.info.parent_session_id.as_deref() != Some(session_id)
            || orphans.contains(&s.info.id)
            || crate::swarm::is_member(&s.info)
            || crate::agents::roles::is_sidekick(s.info.agent_preset.as_deref())
        {
            return false;
        }
        let status = registry
            .items
            .get(&s.info.id)
            .map(|rt| rt.info.status)
            .unwrap_or_else(|| {
                crate::agents::persisted_status_with_reason(
                    s.last_finish_reason.as_ref(),
                    s.suspend_reason,
                    s.has_message,
                )
                .0
            });
        crate::agents::live(status) || status == moc_protocol::methods::AgentStatus::Suspended
    });
    !has_other_active
}

/// 裁剪未完成的尾部，供 `/retry` 重试。
///
/// 若 [`turn_completed`] 为真则直接拒绝（存在挂起的 Fusion 搭档时除外）。对挂起等待占位，仅移除占位并重放对应调用；
/// 对 [`failed_turn_reason`] 结束的半截正文则整条移除；对全部停在未执行占位的工具批次，
/// 移除占位并重放调用；批次已有真实结果时保持不变，避免重复执行副作用。
pub(super) async fn trim_failed_tail(
    inner: &Arc<CoreInner>,
    session_id: &str,
    record: &crate::session::SessionRecord,
    sidekick_resumed: bool,
    abandoned_ptc_journals: &mut Vec<std::path::PathBuf>,
) -> Result<RetryTrim, RpcError> {
    // 失败轮改写期间不要让并发成员在旧快照之后追加提交点。
    let runtime = inner.runtime(session_id).await;
    let _board = match runtime.swarm.get() {
        Some(store) => Some(store.lock().await),
        None => None,
    };
    let _permission = record.permission_change.lock().await;
    // 按原始日志顺序检查尾部，不能用已按调用顺序重排工具结果的展示投影。
    let (entries, model, plan_active, has_fusion, pending_sidekick, handoff_agent) = {
        let state = record.state.lock().await;
        (
            Arc::clone(&state.entries),
            state.model.clone(),
            state.plan_active,
            state.has_fusion,
            state.pending_sidekick.clone(),
            state
                .fusion_handoff
                .as_ref()
                .map(|handoff| handoff.agent_id.clone()),
        )
    };
    if stored_turn_completed(&entries) {
        let sidekick_suspended = if !plan_active {
            match pending_sidekick.as_deref() {
                Some(id) => crate::agents::sidekick::is_suspended(inner, id).await,
                None => false,
            }
        } else {
            false
        };
        if !plan_active && (sidekick_resumed || sidekick_suspended) {
            // 保留已完成的 /ask 问答，直接进入 Lead 的搭档恢复/接管路径。
            return Ok(RetryTrim::Nothing);
        }
        return Err(crate::service::invalid_params(
            moc_i18n::t!("core.err.retry_turn_completed").into_owned(),
        ));
    }
    // 尾部先剥掉不属于模型上下文、但同属这一轮的东西：取消/挂起路径给未完成工具补的
    // 占位结果，以及用量、PTC 子结果这类记账条目。整段一起剪掉，留下的前缀 parent 链才连续。
    let mut placeholders = Vec::new();
    let mut has_async_messages = false;
    let mut tail_start = entries.len();
    while tail_start > 0 {
        match &entries[tail_start - 1] {
            StoredEntry::Other(entry) if retry_bookkeeping(entry) => {}
            StoredEntry::Message { entry, .. }
                if entry.agent_result.is_some() || entry.agent.is_some() =>
            {
                has_async_messages = true;
            }
            // 提示级终态只供展示，不能挡住失败响应裁剪。
            StoredEntry::Message { entry, .. }
                if entry.message.role == Role::Custom && entry.finish_reason.is_some() => {}
            StoredEntry::Message { entry, .. }
                if entry
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool.status == ToolStatus::Cancelled) =>
            {
                placeholders.extend(entry.message.tool_results());
            }
            _ => break,
        }
        tail_start -= 1;
    }
    // 分支 A：等待中的子代理全部上游挂起导致的暂停占位（支持同批前面已有真实完成的工具）。
    // 只剪掉尾部的挂起占位，按原调用顺序原地重放被暂停的调用；已完成的真实工具结果保留不动。
    if !placeholders.is_empty()
        && placeholders.iter().all(|result| {
            result.content == SUSPENDED_WAIT || suspended_sidekick_id(&result.content).is_some()
        })
    {
        let assistant = entries[..tail_start]
            .iter()
            .rev()
            .find(|stored| match stored {
                StoredEntry::Other(entry) => !retry_bookkeeping(entry),
                StoredEntry::Message { entry, .. } => entry.message.role != Role::Tool,
            });
        if let Some(StoredEntry::Message { entry, .. }) = assistant
            && entry.message.role == Role::Assistant
        {
            let suspended_map: std::collections::HashMap<&str, Option<&str>> = placeholders
                .iter()
                .map(|result| {
                    (
                        result.tool_call_id.as_str(),
                        suspended_sidekick_id(&result.content),
                    )
                })
                .collect();
            let replay: Vec<ReplayCall> = entry
                .message
                .tool_calls()
                .filter_map(|call| {
                    suspended_map
                        .get(call.id.as_str())
                        .map(|sidekick| ReplayCall {
                            call: call.clone(),
                            resume_sidekick: sidekick.map(str::to_owned),
                        })
                })
                .collect();
            if replay.len() == suspended_map.len() {
                if has_fusion && !crate::config::model::is_fusion_selector(&model) {
                    let mut skip_batch = false;
                    for item in &replay {
                        if item.resume_sidekick.is_some() || item.call.name == "sidekick" {
                            skip_batch = true;
                        } else if item.call.name == "execute"
                            && crate::tools::ptc::has_suspended_sidekick(
                                &record.paths.sidecar,
                                &entry.id,
                                &item.call.id,
                            )
                            .await
                        {
                            abandoned_ptc_journals.push(crate::tools::ptc::journal_dir(
                                &record.paths.sidecar,
                                &entry.id,
                                &item.call.id,
                            ));
                            skip_batch = true;
                        } else if item.call.name == "wait_agent"
                            && is_sidekick_only_wait(
                                inner,
                                session_id,
                                pending_sidekick.as_deref(),
                                handoff_agent.as_deref(),
                                &item.call.arguments,
                            )
                            .await
                        {
                            skip_batch = true;
                        }
                    }
                    if skip_batch {
                        // 保留占位，由 sanitize_context_message 投影为 "Work paused before completion."。
                        return Ok(RetryTrim::Nothing);
                    }
                }
                // 仅撤销挂起占位和提示终态，保留已提交子工具、命名状态与异步代理结果。
                let kept = trimmed_entries(&entries, tail_start, |stored| {
                    let Some(entry) = stored.message_entry() else {
                        return true;
                    };
                    if let Some(tool) = &entry.tool {
                        return !suspended_map.contains_key(tool.tool_call_id.as_str());
                    }
                    entry.message.role != Role::Custom || entry.finish_reason.is_none()
                });
                inner
                    .sessions
                    .rewrite(session_id, kept)
                    .await
                    .map_err(to_rpc)?;
                return Ok(RetryTrim::Replay(replay));
            }
        }
    }
    // 普通失败裁剪不能越过新到的代理消息；挂起分支已显式保留它们并重连父链。
    if has_async_messages {
        return Ok(RetryTrim::Nothing);
    }
    let Some(entry) = entries[..tail_start]
        .last()
        .and_then(StoredEntry::message_entry)
    else {
        return Ok(RetryTrim::Nothing);
    };
    // 兼容历史会话中已记录的空 assistant 回复：允许 `/retry` 剪掉重跑。
    let message = &entry.message;
    if message.role != Role::Assistant {
        return Ok(RetryTrim::Nothing);
    }
    let empty_assistant = !has_visible_output(message);
    if !entry.finish_reason.as_ref().is_some_and(failed_turn_reason) && !empty_assistant {
        return Ok(RetryTrim::Nothing);
    }
    let calls: Vec<moc_llm::ToolCall> = message.tool_calls().cloned().collect();
    if calls.is_empty() {
        let entries = trimmed_entries(&entries, tail_start - 1, preserve_board);
        inner
            .sessions
            .rewrite(session_id, entries)
            .await
            .map_err(to_rpc)?;
        return Ok(RetryTrim::Dropped);
    }
    if placeholders.len() != calls.len()
        || placeholders
            .iter()
            .any(|result| result.content != NOT_EXECUTED)
    {
        return Ok(RetryTrim::Nothing);
    }
    let entries = trimmed_entries(&entries, tail_start, preserve_board);
    inner
        .sessions
        .rewrite(session_id, entries)
        .await
        .map_err(to_rpc)?;
    Ok(RetryTrim::Replay(
        calls
            .into_iter()
            .map(|call| ReplayCall {
                call,
                resume_sidekick: None,
            })
            .collect(),
    ))
}

/// 这个结束原因是否代表「这一轮没跑完、可以整轮重来」。
pub(super) fn failed_turn_reason(reason: &FinishReason) -> bool {
    matches!(
        reason,
        FinishReason::Cancelled
            | FinishReason::Interrupted
            | FinishReason::LoopDetected
            | FinishReason::Refusal
            | FinishReason::ContentFilter
    )
}

/// assistant 消息是否包含实质可见输出（非空正文或工具调用）。
///
/// 纯空白文本、孤立 `ThoughtSignature` / `ResponsePhase` 以及仅有思考而无结论均不算实质输出。
pub(super) fn has_visible_output(message: &moc_llm::Message) -> bool {
    message.content.iter().any(|part| match part {
        moc_llm::ContentPart::Text(text) => !text.trim().is_empty(),
        moc_llm::ContentPart::ToolCall(_) => true,
        _ => false,
    })
}

/// assistant 消息是否包含非空的可展示思考内容。
pub(super) fn has_visible_reasoning(message: &moc_llm::Message) -> bool {
    message.content.iter().any(|part| {
        matches!(
            part,
            moc_llm::ContentPart::Reasoning(block)
                if block
                    .display_text()
                    .is_some_and(|text| !text.trim().is_empty())
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::entries::{EntryPayload, FusionHandoffState};

    #[test]
    fn preserve_board_keeps_fusion_handoff_and_pending() {
        let handoff = StoredEntry::Other(Box::new(Entry::from_payload(
            EntryPayload::FusionHandoff {
                handoff_id: "h1".into(),
                agent_id: "sk".into(),
                lead_entry_id: "e1".into(),
                state: FusionHandoffState::Cancelled,
                context: None,
            },
            "e1".into(),
            1,
        )));
        let pending = StoredEntry::Other(Box::new(Entry::from_payload(
            EntryPayload::FusionPending {
                agent_id: Some("sk".into()),
            },
            "e1".into(),
            2,
        )));
        assert!(preserve_board(&handoff));
        assert!(preserve_board(&pending));
    }
}
