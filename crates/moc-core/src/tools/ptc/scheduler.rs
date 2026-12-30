//! 调度脚本发起的宿主调用：按提交顺序进入有上限的队列；不能并行的操作充当屏障；取消后让进行中的事务完整结束。
use super::{
    process::Guest,
    replay::{Dispatch, Journal, Replay},
    result::{script_result, status},
    state::error,
};
use crate::{
    goal::progress::ToolSignal,
    service::prompt::guard::{ToolCycles, observe_tool},
    session::entries::{EntryPayload, ToolWait},
    tools::{ToolControl, ToolCtx, ToolError, ToolOutcome},
};
use moc_protocol::{SessionUpdate, ToolStatus, methods::session::TranscriptChildCall};
use moc_ptc_protocol::wire::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    pin::Pin,
    sync::Arc,
    time::Instant,
};

type Completion = (
    u32,
    Result<Value, ScriptError>,
    Option<ToolOutcome>,
    Option<(u128, bool, bool)>,
);

/// 只扣除用户提问/授权等待的并集；普通工具等待仍受整次 execute 期限约束。
struct ExecutionClock {
    deadline: tokio::time::Instant,
    waiting: usize,
    paused_at: Option<tokio::time::Instant>,
    events: tokio::sync::mpsc::UnboundedReceiver<(bool, tokio::time::Instant)>,
}

impl ExecutionClock {
    #[inline(never)]
    async fn wait_interrupt(
        &mut self,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Box<ToolOutcome> {
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Box::new(ToolOutcome::failure("E_CANCELLED", "script cancelled")),
                Some((started, at)) = self.events.recv() => {
                    if started {
                        if self.waiting == 0 { self.paused_at = Some(at); }
                        self.waiting += 1;
                    } else {
                        debug_assert!(self.waiting > 0);
                        self.waiting -= 1;
                        if self.waiting == 0 {
                            self.deadline += at - self.paused_at.take().expect("存在用户等待起点");
                        }
                    }
                }
                _ = tokio::time::sleep_until(self.deadline), if self.waiting == 0 => {
                    return Box::new(ToolOutcome::failure("E_TIMEOUT", "script timed out"));
                }
            }
        }
    }

    /// 通过 `Pin<&mut dyn Future>` 擦除被等待的 future 类型，避免在调用方重复单态化 `select!` 状态机。
    #[inline(never)]
    async fn wait_erased<T>(
        &mut self,
        future: Pin<&mut (dyn Future<Output = T> + Send)>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<T, Box<ToolOutcome>> {
        tokio::select! {
            biased;
            error = self.wait_interrupt(cancel) => Err(error),
            result = future => Ok(result),
        }
    }

    async fn wait<F: Future + Send>(
        &mut self,
        future: F,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<F::Output, Box<ToolOutcome>> {
        let mut future = std::pin::pin!(future);
        self.wait_erased(future.as_mut(), cancel).await
    }
}

fn parallel(ctx: &ToolCtx, operation: &Operation) -> bool {
    match operation {
        Operation::Store { .. } | Operation::Remove { .. } => false,
        Operation::Tool { name, .. } => ctx.catalog.get(name).is_some_and(|tool| {
            !(name == "bash" && ctx.permission == moc_protocol::SessionPermission::Workspace)
                && tool.parallel_safe()
        }),
        _ => true,
    }
}

/// 挂起重试保持原调用 ID；已完成调用交还结果，未知调用不再派发。
async fn perform_recorded(
    ctx: &ToolCtx,
    journal: Arc<Journal>,
    request: HostRequest,
    rejected: bool,
) -> Completion {
    let id = request.id;
    let label = operation_label(&request.operation).to_owned();
    let (recorded, end) = match super::review::replay(ctx, &journal, &request).await {
        Err(err) => return replay_fault(id, err),
        Ok(value) => value,
    };
    let wait = match recorded {
        Replay::Completed(result, images, access) => {
            if !super::access::permits(ctx, &request.operation, &access, &result, images.is_empty())
                .await
            {
                return replay_fault(
                    id,
                    error(
                        "E_REPLAY_ACCESS",
                        format!(
                            "Current permissions do not allow reuse of host call {id} ({label}). The call was not repeated."
                        ),
                    ),
                );
            }
            let tool = matches!(request.operation, Operation::Tool { .. }).then(|| {
                let mut tool = end
                    .map(ToolOutcome::end_prompt)
                    .unwrap_or_else(|| ToolOutcome::success(""));
                tool.images = images;
                tool
            });
            return (id, result, tool, None);
        }
        Replay::Wait { .. } if rejected => {
            return replay_fault(
                id,
                error(
                    "E_REPLAY_LIMIT",
                    "The pending wait exceeds the current queue limit.",
                ),
            );
        }
        Replay::Wait { mut wait, legacy } => {
            if legacy && !journal.bind_legacy_wait(ctx, &request, &mut wait).await {
                return unknown_host_outcome(id, &label, None);
            }
            Some(wait)
        }
        Replay::New | Replay::NotDispatched => None,
        Replay::Unknown => return unknown_host_outcome(id, &label, None),
    };
    let dispatch = Arc::new(Dispatch::new(journal, &request));
    let mut ctx = ctx.clone();
    ctx.op.approval = Default::default();
    ctx.execution_started = Arc::default();
    ctx.replay_dispatch = Some(Arc::clone(&dispatch));
    ctx.resume_wait = wait;
    let (_, result, tool, observation) = if rejected {
        (
            id,
            Err(error(
                "E_QUEUE_LIMIT",
                "pending requests exceed the count or byte limit",
            )),
            None,
            None,
        )
    } else {
        perform(&ctx, request, None).await
    };
    if let Err(err) = &result
        && is_replay_fault(&err.code)
    {
        return replay_fault(id, err.clone());
    }
    if ctx.resume_wait.is_some() && result.as_ref().is_err_and(|err| err.code == "E_AGENT") {
        return unknown_host_outcome(id, &label, None);
    }
    match dispatch
        .save(
            ctx.started(),
            ctx.resume_wait.as_ref(),
            &result,
            tool.as_ref(),
        )
        .await
    {
        Ok(false) => (id, result, tool, observation),
        Ok(true) => unknown_host_outcome(id, &label, None),
        Err(err) if ctx.started() || ctx.resume_wait.is_some() => {
            unknown_host_outcome(id, &label, Some(&err))
        }
        Err(err) => replay_fault(id, err),
    }
}

fn is_replay_fault(code: &str) -> bool {
    code == "E_OUTCOME_UNKNOWN" || code.starts_with("E_REPLAY_")
}

fn replay_fault(id: u32, err: ScriptError) -> Completion {
    let outcome = ToolOutcome::failure(&err.code, &err.message);
    (id, Err(err), Some(outcome), None)
}

fn operation_label(operation: &Operation) -> &str {
    match operation {
        Operation::Tool { name, .. } => name,
        Operation::Store { .. } => "state.store",
        Operation::Remove { .. } => "state.remove",
        _ => "host operation",
    }
}

fn unknown_host_outcome(id: u32, operation: &str, write_error: Option<&ScriptError>) -> Completion {
    let mut message = format!(
        "Host call {id} ({operation}) may have run. Verify its external state before retrying it."
    );
    if let Some(err) = write_error {
        message.push_str(&format!(
            " Its recovery record could not be committed: {}",
            err.message
        ));
    }
    let mut outcome = ToolOutcome::failure("E_OUTCOME_UNKNOWN", &message);
    outcome.status = Some(ToolStatus::Cancelled);
    (
        id,
        Err(error("E_OUTCOME_UNKNOWN", message)),
        Some(outcome),
        None,
    )
}

async fn perform(ctx: &ToolCtx, request: HostRequest, cancelled: Option<&str>) -> Completion {
    let id = request.id;
    if let Operation::Tool { name, arguments } = request.operation {
        let call_id = format!("{}:{id}", ctx.tool_call_id);
        let arguments = arguments.to_string();
        let started = Instant::now();
        // 沙盒内的嵌套调用和模型直接发起的调用推送同样的开始/结束更新：`parent_tool_call_id`
        // 指明它属于哪个 `execute`，参数就是马上要执行的那一份。
        ctx.op.emit(SessionUpdate::ToolStarted {
            prompt_id: ctx.prompt_id.clone(),
            tool_call_id: call_id.clone(),
            name: name.clone(),
            parent_tool_call_id: Some(ctx.tool_call_id.clone()),
            arguments: arguments.clone(),
        });
        let call = moc_llm::ToolCall {
            id: call_id.clone(),
            name: name.clone(),
            arguments,
        };
        let mut outcome = if let Some(code) = cancelled {
            let mut outcome =
                ToolOutcome::failure(code, "code execution terminated; this call was cancelled");
            outcome.status = Some(ToolStatus::Cancelled);
            outcome
        } else {
            crate::service::prompt::tools::execute_nested_tool(&ctx.core, ctx, &call, true)
                .await
                .unwrap_or_else(|err| ToolOutcome::failure("E_STATE_WRITE", err.to_string()))
        };
        let observation = if ctx.config.limits.loop_detection && cancelled.is_none() {
            observe_tool(ctx, &call, &outcome).await.ok()
        } else {
            None
        };
        let goal_signal;
        let (content, display) = match crate::tools::output::prepare_outcome_with_meta(
            &outcome,
            &ctx.config.tools.output,
            &ctx.artifact_store(),
        )
        .await
        {
            Ok(prepared) => {
                goal_signal = ToolSignal::capture(ctx, &call, &outcome, &prepared, observation);
                (prepared.content, prepared.display)
            }
            Err(err) => {
                goal_signal = ToolSignal::Incomplete;
                outcome.is_error = true;
                outcome.error_code = Some("E_ARTIFACT".into());
                (format!("[E_ARTIFACT] {err}"), None)
            }
        };
        let duration_ms = Some(started.elapsed().as_millis() as u64);
        let status = status(&outcome);
        let result = script_result(ctx, &outcome).await.and_then(|result| {
            serde_json::to_value(result).map_err(|err| error("E_SERIALIZE", err))
        });
        let review = if let Ok(value) = &result
            && !outcome.is_error
            && status == ToolStatus::Completed
        {
            match super::review::snapshot(ctx, &call, value).await {
                Ok(review) => review,
                Err(_) => {
                    return replay_fault(
                        id,
                        error("E_REPLAY_WRITE", "Cannot commit the revision snapshot."),
                    );
                }
            }
        } else {
            None
        };
        let audit = ctx
            .sessions
            .append(
                &ctx.session_id,
                EntryPayload::ChildTool {
                    review,
                    evidence: outcome.evidence.take(),
                    call: TranscriptChildCall {
                        id: call_id.clone(),
                        parent_tool_call_id: ctx.tool_call_id.clone(),
                        name: name.clone(),
                        arguments: call.arguments.clone(),
                        result: content.clone(),
                        status,
                        duration_ms,
                        diff: outcome.diff.clone(),
                        display: display.clone(),
                    },
                },
            )
            .await;
        if audit.is_ok() && cancelled.is_none() {
            goal_signal.commit(ctx);
        }
        // PTC 子调用绕过了外层批次循环，在这里按实际执行结果逐条计入 todo 停滞计数；
        // 取消、挂起（待重放）与 todo 自身不递增，清单变更时由会话状态重置计数。
        if cancelled.is_none()
            && name != "todo"
            && !matches!(outcome.control, ToolControl::SuspendTurn { .. })
        {
            ctx.state.lock().await.count_tool_call_for_todo();
        }
        ctx.op.emit(SessionUpdate::ToolFinished {
            approval: ctx.op.approval.summary.lock().clone(),
            prompt_id: ctx.prompt_id.clone(),
            tool_call_id: call_id.clone(),
            name,
            parent_tool_call_id: Some(ctx.tool_call_id.clone()),
            arguments: call.arguments,
            status,
            result: moc_llm::ToolResult {
                tool_call_id: call_id,
                content,
                is_error: outcome.is_error,
                images: outcome.images.clone(),
            },
            display,
            duration_ms,
            diff: outcome.diff.clone(),
        });
        let result = match audit {
            Err(err) => Err(error("E_STATE_WRITE", err)),
            Ok(_) => result,
        };
        (id, result, Some(outcome), observation.map(|o| o.cycle))
    } else {
        let result = if cancelled.is_some() {
            Err(error("E_CANCELLED", "code execution terminated"))
        } else {
            let caps = ctx
                .core
                .effective_session_capabilities(&ctx.session_id, &ctx.op.capabilities)
                .await;
            let ask = ctx
                .core
                .ask_available_for_caps(&caps, ctx.state.lock().await.session.autonomy);
            match request.operation {
                Operation::Servers => {
                    Ok(ctx.catalog.servers(ctx.engine, ctx.mode, ask, &ctx.config))
                }
                Operation::Search {
                    query,
                    server,
                    offset,
                    limit,
                } => ctx
                    .catalog
                    .search(
                        ctx.engine,
                        ctx.mode,
                        ask,
                        &ctx.config,
                        query.as_deref().unwrap_or(""),
                        server.as_deref(),
                        offset.unwrap_or(0),
                        limit.unwrap_or(20),
                    )
                    .map_err(|err| error(err.code, err.message)),
                Operation::Describe { name } => ctx
                    .catalog
                    .describe(ctx.engine, ctx.mode, ask, &ctx.config, &name)
                    .map_err(|err| error(err.code, err.message)),
                operation => super::state::execute(ctx, operation).await,
            }
        };
        let result = result.and_then(|value| {
            if serde_json::to_vec(&value).expect("JSON 可序列化").len()
                > ctx.config.tools.ptc.max_result_bytes
            {
                Err(error(
                    "E_RESULT_LIMIT",
                    "result exceeds the code-read limit",
                ))
            } else {
                Ok(value)
            }
        });
        (id, result, None, None)
    }
}

/// 收尾时发现的未知结果不能被稍后的普通取消、休眠或日志错误覆盖。
fn retain_interruption(current: &mut ToolOutcome, candidate: ToolOutcome) {
    fn priority(outcome: &ToolOutcome) -> u8 {
        match outcome.error_code.as_deref() {
            Some("E_OUTCOME_UNKNOWN") => 3,
            Some(code) if is_replay_fault(code) => 2,
            _ if matches!(outcome.control, ToolControl::SuspendTurn { .. }) => 1,
            _ => 0,
        }
    }
    if priority(&candidate) > priority(current) {
        *current = candidate;
    }
}

pub(super) async fn run(
    ctx: &ToolCtx,
    mut guest: Guest,
    deadline: tokio::time::Instant,
    arguments: &Value,
) -> ToolOutcome {
    let journal = match Journal::open(ctx, arguments).await {
        Ok(journal) => Arc::new(journal),
        Err(err) => {
            guest.cancel("E_CANCELLED");
            guest.shutdown().await;
            return ToolOutcome::failure(&err.code, err.message);
        }
    };
    let first_entry = ctx.state.lock().await.entries.len();
    let mut child = ctx.clone();
    child.cancel = ctx.cancel.child_token();
    let (interactions, events) = tokio::sync::mpsc::unbounded_channel();
    child.op = ctx
        .op
        .with_cancel(child.cancel.clone())
        .with_interaction_observer(interactions);
    let mut clock = ExecutionClock {
        deadline,
        waiting: 0,
        paused_at: None,
        events,
    };
    let config = &ctx.config.tools.ptc;
    let mut queue = VecDeque::<HostRequest>::new();
    // 每个活动宿主调用在独立 Tokio 任务中推进：主循环等待 guest.step 或收尾排空 queue 时，
    // 不会让未轮询的 future 占住 tokio FIFO Mutex（如 record.state）许可导致自锁。
    let mut active = tokio::task::JoinSet::<Completion>::new();
    // 未完成调用的 ID 是稀疏的，数量受 max_pending_calls 限制；结果交付后立即删除。
    let mut pending = BTreeMap::<u32, usize>::new();
    let mut pending_bytes = 0usize;
    let mut next_id = 0u64;
    let mut input = Vec::new();
    let mut images = Vec::new();
    let mut recorded_tools = false;
    let mut turbo = None;
    let mut cycles = ToolCycles::default();
    let mut outcome;
    'drive: loop {
        let step = match clock
            .wait(guest.step(std::mem::take(&mut input)), &ctx.cancel)
            .await
        {
            Ok(Ok(step)) => step,
            Ok(Err(error)) => {
                outcome = error.into_outcome();
                break;
            }
            Err(error) => {
                outcome = *error;
                break;
            }
        };
        if turbo.is_some() && (next_id != 1 || !step.requests.is_empty()) {
            outcome = ToolOutcome::failure("E_TURBO", "Submit a Turbo action alone in execute");
            break;
        }
        for request in step.requests {
            if u64::from(request.id) != next_id {
                outcome = ToolOutcome::failure(
                    "E_PTC_PROTOCOL",
                    "request IDs must increase and be unique",
                );
                break 'drive;
            }
            if next_id >= config.max_total_calls as u64 {
                outcome = ToolOutcome::failure("E_CALL_LIMIT", "total host call limit exceeded");
                break 'drive;
            }
            next_id += 1;
            let size = serde_json::to_vec(&request).expect("请求可序列化").len();
            if pending.len() >= config.max_pending_calls
                || size > config.max_output_bytes.saturating_sub(pending_bytes)
            {
                let task_ctx = child.clone();
                let task_journal = Arc::clone(&journal);
                active.spawn(async move {
                    perform_recorded(&task_ctx, task_journal, request, true).await
                });
            } else {
                pending.insert(request.id, size);
                pending_bytes += size;
                queue.push_back(request);
            }
        }
        debug_assert!(pending.len() <= config.max_pending_calls);
        match step.state {
            GuestState::Done { value } => {
                outcome = if !pending.is_empty() || !active.is_empty() {
                    ToolOutcome::failure(
                        "E_UNAWAITED_CALLS",
                        "await all host calls before returning",
                    )
                } else {
                    ToolOutcome::success(match value {
                        Value::String(text) => text,
                        value => value.to_string(),
                    })
                };
                break;
            }
            GuestState::Failed { error } => {
                outcome = ToolOutcome::failure(&error.code, error.message);
                break;
            }
            GuestState::Pending => {}
        }
        while active.len() < config.max_concurrent_calls {
            let Some(front) = queue.front() else {
                break;
            };
            let safe = parallel(&child, &front.operation);
            if !safe && !active.is_empty() {
                break;
            }
            let request = queue.pop_front().expect("队列非空");
            let task_ctx = child.clone();
            let task_journal = Arc::clone(&journal);
            active.spawn(
                async move { perform_recorded(&task_ctx, task_journal, request, false).await },
            );
            if !safe {
                break;
            }
        }
        if active.is_empty() {
            outcome = ToolOutcome::failure("E_PTC_PENDING", "the script has no completable event");
            break;
        }
        let completed = clock.wait(async {
            tokio::select! {
                biased;
                step = guest.receive() => Err(match step {
                    Ok(GuestStep { state: GuestState::Failed { error }, .. }) => ToolOutcome::failure(&error.code, error.message),
                    Ok(_) => ToolOutcome::failure("E_PTC_PROTOCOL", "unexpected execution step while waiting for host calls"),
                    Err(error) => error.into_outcome(),
                }),
                completed = active.join_next() => match completed.expect("活动队列非空") {
                    Ok(completion) => Ok(completion),
                    Err(error) => Err(ToolOutcome::failure(
                        "E_OUTCOME_UNKNOWN",
                        format!("A nested host call stopped unexpectedly: {error}. Verify its external state before retrying."),
                    )),
                },
            }
        }, &ctx.cancel).await;
        let completed = match completed {
            Ok(Ok(completed)) => completed,
            Ok(Err(error)) => {
                outcome = error;
                break;
            }
            Err(error) => {
                outcome = *error;
                break;
            }
        };
        let (id, result, tool, observation) = completed;
        if let Some(size) = pending.remove(&id) {
            pending_bytes -= size;
        }
        if let Some(mut tool) = tool {
            recorded_tools = true;
            images.append(&mut tool.images);
            if let ToolControl::Turbo(decision) = tool.control {
                tool.control = ToolControl::Continue;
                if result.is_ok() && !tool.is_error {
                    turbo = Some(decision);
                }
            }
            if tool.control != ToolControl::Continue
                || tool
                    .error_code
                    .as_deref()
                    .is_some_and(|code| code == "E_READ_BUDGET" || is_replay_fault(code))
            {
                outcome = tool;
                break;
            }
        }
        if let Some(observation) = observation
            && let Some(period) = cycles.repeated_period(&[observation])
        {
            outcome = ToolOutcome::failure(
                "E_TOOL_LOOP",
                format!(
                    "Stopped execute: nested tool calls and results repeated a {period}-call cycle 5 times without progress. Change the approach before retrying."
                ),
            );
            break;
        }
        input.push(HostCompletion { id, result });
    }
    // 取消还在执行的只读和进程类子工具；写入事务照常完整提交。
    child.cancel.cancel();
    let code = if outcome.error_code.as_deref() == Some("E_TURN_ENDED") {
        "E_TURN_ENDED"
    } else if outcome.error_code.as_deref() == Some("E_TIMEOUT") {
        "E_TIMEOUT"
    } else {
        "E_CANCELLED"
    };
    guest.cancel(code);
    while let Some(request) = queue.pop_front() {
        let fault = match journal.load(&request).await {
            Ok(Replay::New) => journal.not_dispatched(&request).await.err(),
            Ok(Replay::NotDispatched) => None,
            Ok(Replay::Unknown) => Some(error(
                "E_OUTCOME_UNKNOWN",
                format!(
                    "Host call {} ({}) may have run. Verify its effects before retrying.",
                    request.id,
                    operation_label(&request.operation)
                ),
            )),
            Ok(Replay::Completed(..) | Replay::Wait { .. }) => continue,
            Err(err) => Some(err),
        };
        if let Some(err) = fault {
            retain_interruption(&mut outcome, ToolOutcome::failure(&err.code, err.message));
            continue;
        }
        let (_, _, tool, _) = perform(&child, request, Some(code)).await;
        if let Some(mut tool) = tool {
            recorded_tools = true;
            images.append(&mut tool.images);
        }
    }
    while let Some(joined) = active.join_next().await {
        match joined {
            Ok((_, _, Some(mut tool), _)) => {
                recorded_tools = true;
                images.append(&mut tool.images);
                retain_interruption(&mut outcome, tool);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "等待 PTC 活动子调用收尾失败");
                if outcome.error_code.as_deref() != Some("E_OUTCOME_UNKNOWN") {
                    outcome = crate::service::prompt::tools::unknown_outcome(&ctx.tool_call_id);
                }
            }
        }
    }
    guest.shutdown().await;
    // JS 已成功退出并归还并发槽，助手与终验改由根操作负责，不受脚本超时或子令牌回收影响。
    if let Some(decision) = turbo
        && !outcome.is_error
    {
        return decision
            .submit(ctx)
            .await
            .unwrap_or_else(ToolError::into_outcome);
    }
    let cancelled =
        ctx.cancel.is_cancelled() && outcome.error_code.as_deref() == Some("E_CANCELLED");
    let replay_fault = outcome.error_code.as_deref().is_some_and(is_replay_fault);
    if !replay_fault && (matches!(outcome.control, ToolControl::SuspendTurn { .. }) || cancelled) {
        // 只有排空所有宿主调用且未发现未知结果，才能保存脚本边界。人工终止仍由外层记作 Cancelled。
        outcome = ToolOutcome::suspend_wait(
            Some(ToolWait::Execute {
                next_id: Some(journal.boundary(next_id)),
                arguments: None,
            }),
            "Script interrupted. Retry will check each recorded host call before continuing.",
        );
    } else if !recorded_tools && !ctx.cancel.is_cancelled() && !replay_fault {
        // 纯脚本执行（未调用任何子工具）按一次工具调用计入 todo 停滞计数。
        ctx.state.lock().await.count_tool_call_for_todo();
    }
    if recorded_tools
        && !replay_fault
        && outcome.is_error
        && !matches!(
            outcome.error_code.as_deref(),
            Some("E_CANCELLED" | "E_TURN_ENDED" | "E_SUSPENDED")
        )
    {
        super::result::recover_children(ctx, first_entry, &mut outcome).await;
    }
    if !replay_fault && !matches!(outcome.control, ToolControl::SuspendTurn { .. }) {
        outcome.images.extend(images);
    }
    outcome
}

#[cfg(test)]
mod clock_tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn only_interaction_union_extends_deadline_and_cancel_still_wins() {
        let now = tokio::time::Instant::now();
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        let mut clock = ExecutionClock {
            deadline: now - Duration::from_secs(5),
            waiting: 0,
            paused_at: None,
            events,
        };
        for (started, seconds) in [(true, 10), (true, 8), (false, 6), (false, 1)] {
            tx.send((started, now - Duration::from_secs(seconds)))
                .unwrap();
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        assert_eq!(clock.wait(std::future::ready(7), &cancel).await.unwrap(), 7);
        assert_eq!(clock.deadline, now + Duration::from_secs(4));
        clock.deadline = now - Duration::from_secs(1);
        let error = clock
            .wait(std::future::pending::<()>(), &cancel)
            .await
            .unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("E_TIMEOUT"));
        tx.send((true, now)).unwrap();
        cancel.cancel();
        let error = clock
            .wait(std::future::pending::<()>(), &cancel)
            .await
            .unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("E_CANCELLED"));
    }
}
