use super::ReplayCall;
use super::RetryTrim;
use super::tools::persist_tool_result_with_images;
use crate::service::CoreInner;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::session::entries::Entry;
use crate::session::entries::ToolRecovery;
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
    inner
        .check_session_policy(&project_config, epoch.mode)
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
        None,
        outcome.evidence,
    )
    .await
    .map(|_| ())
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
            agent_result: None,
            turn,
            ..
        } => Some((
            message,
            completed_reason(finish_reason.as_ref(), turn.as_deref()),
        )),
        _ => None,
    }))
}

pub(crate) fn stored_turn_completed(entries: &[StoredEntry]) -> bool {
    completed_tail(entries.iter().rev().filter_map(|stored| {
        let entry = stored.message_entry()?;
        if entry.agent_result.is_some() {
            return None;
        }
        Some((
            &entry.message,
            completed_reason(entry.finish_reason.as_ref(), stored.turn()),
        ))
    }))
}

fn completed_reason<'a>(
    reason: Option<&'a FinishReason>,
    commit: Option<&crate::session::entries::TurnCommit>,
) -> Option<&'a FinishReason> {
    if matches!(
        commit,
        Some(crate::session::entries::TurnCommit::Candidate { route: None, .. })
    ) {
        None
    } else {
        reason
    }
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
            | Entry::DegradationNotice { .. }
            | Entry::DegradationDismiss { .. }
            | Entry::FusionPending { .. }
            | Entry::FusionHandoff { .. }
            | Entry::SwarmCommit { .. }
            | Entry::AgentYield { .. }
            | Entry::AgentDelivery { .. }
    )
}

/// 只在同一 assistant 的原始结果段内配对。上游可以跨轮复用调用 ID，
/// 同一轮的重复 ID、结果缺失或执行记录与结果不匹配则没有可重放的证据。
fn replay_calls(
    assistant: &moc_protocol::TranscriptEntry,
    entries: &[StoredEntry],
    tail_start: usize,
) -> Vec<ReplayCall> {
    use std::collections::{HashMap, HashSet};
    let mut results = HashMap::new();
    for (index, stored) in entries.iter().enumerate().skip(tail_start) {
        let Some(entry) = stored
            .message_entry()
            .filter(|entry| entry.message.role == Role::Tool)
        else {
            continue;
        };
        let mut items = entry.message.tool_results();
        let first = items.next();
        match (first, items.next(), entry.tool.as_ref()) {
            (Some(result), None, Some(tool)) if result.tool_call_id == tool.tool_call_id => {
                results
                    .entry(result.tool_call_id.as_str())
                    .and_modify(|item| *item = None)
                    .or_insert(Some((result, tool, stored.recovery(), index)));
            }
            _ => {
                for id in entry.message.content.tool_result_ids() {
                    results.insert(id, None);
                }
                if let Some(tool) = &entry.tool {
                    results.insert(&tool.tool_call_id, None);
                }
            }
        }
    }
    let mut unique = HashSet::new();
    for id in assistant.message.content.tool_call_ids() {
        if !unique.insert(id) {
            results.remove(id);
        }
    }
    let owner: Arc<str> = assistant.id.as_str().into();
    assistant
        .message
        .tool_calls()
        .filter_map(|call| {
            let (result, tool, recovery, index) = results.remove(call.id.as_str())??;
            let wait = match ToolRecovery::for_result(call, result, tool, recovery)? {
                ToolRecovery::OutcomeUnknown => return None,
                ToolRecovery::NotDispatched => None,
                ToolRecovery::Suspended { mut wait } => {
                    if recovery.is_none() {
                        wait.bind_legacy_handoff(&owner, &entries[..index]);
                    }
                    Some(wait)
                }
            };
            Some(ReplayCall {
                owner: Arc::clone(&owner),
                call: call.clone(),
                wait,
            })
        })
        .collect()
}

/// 判定后仍可能追加权限变更或代理回执。持追加锁核对原末条，只裁剪已检查的区间。
pub(super) struct RetryTail {
    range: std::ops::Range<usize>,
    tip: String,
    calls: Vec<ReplayCall>,
}

impl RetryTail {
    fn new(entries: &[StoredEntry], start: usize, calls: Vec<ReplayCall>) -> Self {
        Self {
            range: start..entries.len(),
            tip: entries.last().expect("保留会话头").id().to_owned(),
            calls,
        }
    }

    pub(super) async fn commit(
        self,
        inner: &CoreInner,
        session_id: &str,
    ) -> Result<Vec<ReplayCall>, crate::CoreError> {
        inner
            .sessions
            .rewrite_current(session_id, move |state| async move {
                if state.entries.get(self.range.end - 1).map(StoredEntry::id)
                    != Some(self.tip.as_str())
                {
                    return Err(crate::CoreError::Session("重试期间原会话历史已改变".into()));
                }
                let kept = self.trimmed_entries(&state.entries);
                Ok((kept, self.calls))
            })
            .await
    }

    fn trimmed_entries(&self, entries: &[StoredEntry]) -> Vec<Entry> {
        let ids: std::collections::HashSet<_> = self
            .calls
            .iter()
            .map(|item| item.call.id.as_str())
            .collect();
        let replayed = |message: &moc_llm::Message| {
            message.role == Role::Tool
                && message.content.tool_result_ids().any(|id| ids.contains(id))
        };
        let keep = |stored: &StoredEntry| {
            if ids.is_empty() {
                return preserve_board(stored);
            }
            stored.message_entry().is_none_or(|entry| {
                !(entry.message.role == Role::Custom && entry.finish_reason.is_some())
                    && !replayed(&entry.message)
            })
        };
        let mut kept = Vec::with_capacity(entries.len());
        kept.extend(
            entries[..self.range.start]
                .iter()
                .map(StoredEntry::to_entry),
        );
        let mut context = entries[..self.range.start]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, stored)| Some((clm_snapshot(stored)?, i)));
        for (index, stored) in entries.iter().enumerate().skip(self.range.start) {
            if index < self.range.end && !keep(stored) {
                continue;
            }
            let mut entry = stored.to_entry();
            // CLM 快照逐条累加。只认本批追加的整条工具消息，不按文案删行，也不覆盖显式替换。
            if let Some(raw) = clm_snapshot(stored) {
                if let Some((previous, clean)) = context
                    && let Some(delta) = raw.strip_prefix(previous)
                {
                    if index < self.range.end
                        && let Some(line) = delta.strip_prefix('\n')
                        && let Ok(message) = serde_json::from_str(line)
                        && replayed(&message)
                    {
                        context = Some((raw, clean));
                        continue;
                    }
                    if let Entry::ClmContext {
                        content: prefix, ..
                    } = &kept[clean]
                        && prefix != previous
                        && let Entry::ClmContext { content, .. } = &mut entry
                    {
                        content.replace_range(..previous.len(), prefix);
                    }
                }
                context = Some((raw, kept.len()));
            }
            entry.set_parent_id(kept.last().expect("保留会话头").id().to_owned());
            kept.push(entry);
        }
        kept
    }
}

fn clm_snapshot(stored: &StoredEntry) -> Option<&str> {
    if let StoredEntry::Other(entry) = stored
        && let Entry::ClmContext { content, .. } = entry.as_ref()
    {
        Some(content)
    } else {
        None
    }
}

/// 普通重试保留已计费用量、模型和权限选择、Fusion 交接状态和成员提交的新进展。
fn preserve_board(stored: &StoredEntry) -> bool {
    matches!(stored, StoredEntry::Other(entry) if matches!(
        **entry,
        Entry::SwarmCommit { .. }
            | Entry::Boost { .. }
            | Entry::Turbo { .. }
            | Entry::MediaBoundary { .. }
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
/// 已完成轮拒绝重试（挂起的 Fusion 搭档除外）。只剪掉能接续的工具结果和提示级终态，
/// 保留同批已提交结果、未知结果和异步代理消息。普通失败回复仍按原规则裁剪。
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
    let (entries, model, plan_active, has_fusion, pending_sidekick, handoff_agent, revision) = {
        let state = record.state.lock().await;
        if state.turbo_active()
            || state.boost.as_ref().is_some_and(|cp| {
                matches!(
                    cp.summary.phase,
                    moc_protocol::BoostPhase::Work | moc_protocol::BoostPhase::Improve
                )
            })
        {
            // 已提交决定之后，主会话没有待重放的工具；由该棒直接接续。
            return Ok(RetryTrim::Nothing);
        }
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
            state.review_turn.as_ref().and_then(|_| {
                state
                    .review
                    .as_ref()?
                    .handoff
                    .as_ref()
                    .map(|h| h.id.clone())
            }),
        )
    };
    let floor = if let Some(handoff) = revision {
        // 父计划的前一个 exit_plan 已经完成，但不能阻断修订提醒后的无输入续跑。
        entries.iter().rposition(|e| matches!(e.turn(), Some(crate::session::entries::TurnCommit::ReviewReminder { handoff: id }) if *id == handoff)
            || e.message_entry().is_some_and(|m| m.reminder.as_ref().is_some_and(|r| r.items.iter().any(|i| i.key == crate::system_prompt::reminder::key::PLAN_REVIEW))))
            .ok_or_else(|| crate::service::invalid_params(moc_i18n::t!("core.err.review_evidence_input").into_owned()))? + 1
    } else {
        0
    };
    if stored_turn_completed(&entries[floor..]) {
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
    // 收集当前工具调用后的终态、挂起与记账消息，逐项核对调用 ID 和持久化恢复证据。
    let mut has_tools = false;
    let mut preserve_tail = false;
    let mut tail_start = entries.len();
    while tail_start > floor {
        let index = tail_start - 1;
        match &entries[index] {
            StoredEntry::Other(entry) if retry_bookkeeping(entry) => {}
            // 工具可以先提交待办、计划或 CLM 上下文，再提交结果。保留这些变更，
            // 它们不切断当前批次的归属，也不能随普通失败回复一起删除。
            StoredEntry::Other(entry)
                if !matches!(
                    **entry,
                    Entry::Header { .. } | Entry::ResetBoundary { .. } | Entry::Compaction { .. }
                ) =>
            {
                preserve_tail = true
            }
            StoredEntry::Message { entry, .. }
                if entry.agent_result.is_some() || entry.agent.is_some() =>
            {
                preserve_tail = true;
            }
            StoredEntry::Message { entry, .. }
                if entry.message.role == Role::Custom && entry.finish_reason.is_some() => {}
            StoredEntry::Message { entry, .. } if entry.message.role == Role::Tool => {
                has_tools = true
            }
            _ => break,
        }
        tail_start -= 1;
    }
    let assistant = entries[floor..tail_start]
        .last()
        .and_then(StoredEntry::message_entry);
    if let Some(entry) = assistant
        && entry.message.role == Role::Assistant
        && entry.message.tool_calls().next().is_some()
    {
        if !has_tools
            || entries[..tail_start - 1]
                .iter()
                .chain(&entries[tail_start..])
                .any(|stored| stored.id() == entry.id)
        {
            return Ok(RetryTrim::Nothing);
        }
        let mut replay = replay_calls(entry, &entries, tail_start);
        if replay.is_empty() {
            return Ok(RetryTrim::Nothing);
        }
        if has_fusion && !crate::config::model::is_fusion_selector(&model) {
            let mut ready = Vec::with_capacity(replay.len());
            for item in replay {
                let preserve_for_fusion = if item.call.name == "sidekick" {
                    true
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
                    true
                } else if item.call.name == "wait_agent"
                    && (matches!(
                        &item.wait,
                        Some(crate::session::entries::ToolWait::Agents {
                            fusion: Some(_),
                            ..
                        })
                    ) || is_sidekick_only_wait(
                        inner,
                        session_id,
                        pending_sidekick.as_deref(),
                        handoff_agent.as_deref(),
                        &item.call.arguments,
                    )
                    .await)
                {
                    true
                } else {
                    false
                };
                if !preserve_for_fusion {
                    ready.push(item);
                }
            }
            replay = ready;
        }
        if replay.is_empty() {
            return Ok(RetryTrim::Nothing);
        }
        return Ok(RetryTrim::Replay(RetryTail::new(
            &entries, tail_start, replay,
        )));
    }
    if has_tools || preserve_tail {
        return Ok(RetryTrim::Nothing);
    }
    let Some(entry) = assistant else {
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
    if message.tool_calls().next().is_some() {
        return Ok(RetryTrim::Nothing);
    }
    RetryTail::new(&entries, tail_start - 1, Vec::new())
        .commit(inner, session_id)
        .await
        .map_err(to_rpc)?;
    Ok(RetryTrim::Dropped)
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

    #[test]
    fn recovery_matches_tool_identity_and_never_parses_new_display_text() {
        use crate::session::entries::{FusionWait, NOT_EXECUTED, ToolWait};
        let call = moc_llm::ToolCall::new("call-1", "sidekick", "{}");
        let mut result = moc_llm::ToolResult {
            tool_call_id: call.id.clone(),
            content: NOT_EXECUTED.into(),
            is_error: true,
            images: Vec::new(),
        };
        let mut tool = moc_protocol::ToolExecution {
            approval: None,
            tool_call_id: call.id.clone(),
            status: ToolStatus::Cancelled,
            duration_ms: None,
            diff: None,
            display: None,
        };
        assert_eq!(
            ToolRecovery::for_result(&call, &result, &tool, None),
            Some(ToolRecovery::NotDispatched)
        );
        let unknown = ToolRecovery::OutcomeUnknown;
        assert_eq!(
            ToolRecovery::for_result(&call, &result, &tool, Some(&unknown)),
            Some(unknown)
        );
        result.content = "别的展示文案".into();
        let handoff = ToolRecovery::Suspended {
            wait: ToolWait::Sidekick(FusionWait {
                agent_id: "agent-1".into(),
                handoff_id: Some("handoff-1".into()),
            }),
        };
        assert_eq!(
            ToolRecovery::for_result(&call, &result, &tool, Some(&handoff)),
            Some(handoff.clone())
        );
        let execute = moc_llm::ToolCall::new("call-1", "execute", "{}");
        assert!(ToolRecovery::for_result(&execute, &result, &tool, Some(&handoff)).is_none());
        tool.status = ToolStatus::Completed;
        assert!(ToolRecovery::for_result(&call, &result, &tool, Some(&handoff)).is_none());
        tool.status = ToolStatus::Cancelled;
        tool.tool_call_id = "call-2".into();
        assert!(ToolRecovery::for_result(&call, &result, &tool, Some(&handoff)).is_none());
    }
}
