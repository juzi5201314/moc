use super::CommittedTool;
use super::ToolBatchResult;
use super::budget::{BatchBudget, BatchUsage};
use super::commit_outcome;
use super::note_protocol_fault;
use super::run_step;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::flush_plugin_notices;
use crate::service::to_rpc;
use crate::tools::ToolCtx;
use crate::tools::ToolOutcome;
use moc_llm::ContentPart;
use moc_llm::Message;
use moc_llm::Role;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::SessionUpdate;
use moc_protocol::methods::ToolStatus;
use std::sync::Arc;
use std::time::Instant;

fn unpack_joined(
    joined: Result<(usize, Result<CommittedTool, CoreError>), tokio::task::JoinError>,
) -> Result<(usize, CommittedTool), RpcError> {
    let (done, committed) = joined.map_err(|error| {
        RpcError::new(
            RpcErrorCode::InternalError.code(),
            format!("Tool task failed: {error}"),
        )
    })?;
    Ok((done, committed.map_err(to_rpc)?))
}

async fn finish_committed_tool(
    inner: &CoreInner,
    tool_ctx: &ToolCtx,
    session_id: &str,
    prompt_id: &str,
    call: &moc_llm::ToolCall,
    committed: CommittedTool,
    observations: &mut Vec<(u128, bool, bool)>,
    end_prompt: &mut bool,
) -> Result<(), RpcError> {
    if tool_ctx.subagent {
        crate::agents::note_activity_finished(inner, session_id, &call.id).await;
    }
    if let Some(observation) = committed.observation {
        observations.push(observation);
    }
    let CommittedTool {
        status,
        duration_ms,
        diff,
        display,
        end_turn,
        result: tool_result,
        ..
    } = committed;
    if tool_ctx.engine == moc_protocol::methods::SessionEngine::ClmExperimental {
        let message = Message {
            role: Role::Tool,
            content: vec![ContentPart::ToolResult(tool_result.clone())].into(),
        };
        crate::tools::clm::append_message(&inner.sessions, &tool_ctx.state, session_id, &message)
            .await
            .map_err(to_rpc)?;
    }
    // todo 停滞提醒的计数：除 todo 与 execute 外，每次工具调用都加一；
    // execute 内部子调用在 PTC 调度器中逐条记账，避免吞掉多步调用或覆盖脚本内的 todo 清零。
    if !matches!(call.name.as_str(), "todo" | "execute") {
        tool_ctx.state.lock().await.count_tool_call_for_todo();
    }
    tool_ctx.op.emit(SessionUpdate::ToolFinished {
        prompt_id: prompt_id.to_owned(),
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        parent_tool_call_id: None,
        arguments: call.arguments.clone(),
        status,
        result: tool_result,
        display,
        duration_ms: Some(duration_ms),
        diff,
    });
    *end_prompt |= end_turn;
    Ok(())
}

pub(in super::super) fn execute_tool_batch<'a>(
    inner: &'a CoreInner,
    tool_ctx: &'a ToolCtx,
    record: &'a Arc<crate::session::SessionRecord>,
    calls: &'a [super::super::ReplayCall],
    budget: Option<BatchBudget>,
) -> futures_util::future::BoxFuture<'a, Result<ToolBatchResult, RpcError>> {
    Box::pin(async move {
        let config = &tool_ctx.config;
        let parallel_limit = config.tools.max_concurrent_calls;
        debug_assert!(parallel_limit > 0);
        debug_assert!(std::ptr::eq(inner, Arc::as_ptr(&tool_ctx.core)));
        let session_id = tool_ctx.session_id.as_str();
        let prompt_id = tool_ctx.prompt_id.as_str();
        let mut observations = Vec::with_capacity(calls.len());
        let mut usage = BatchUsage::default();
        let observed = budget.filter(|_| tracing::enabled!(tracing::Level::DEBUG));
        let progress_before = tool_ctx.guard.progress();
        if calls.len() > 1 {
            tool_ctx.op.emit(SessionUpdate::ToolBatchStarted {
                prompt_id: prompt_id.to_owned(),
                batch_id: crate::ids::entry_id(),
                calls: calls
                    .iter()
                    .map(|item| moc_protocol::methods::ToolBatchCall {
                        tool_call_id: item.call.id.clone(),
                        name: item.call.name.clone(),
                    })
                    .collect(),
            });
        }
        // 每一步在自身完成时就提交到磁盘并立即推送 ToolFinished，
        // 批次里先完成的工具不再等待后续慢工具结束。
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Step {
            Pending,
            Scheduled,
            Committed,
        }
        let mut steps = vec![Step::Pending; calls.len()];
        // 每个并行工具在独立 Tokio 任务中推进：主循环等待 `finish_committed_tool` 等锁时，
        // 其他并发工具仍会继续被调度，不会把 tokio FIFO Mutex 许可卡死在未轮询的 future 上。
        let mut pending = tokio::task::JoinSet::new();
        let batch_cancel = tool_ctx.cancel.child_token();
        let mut parallel_ctx = tool_ctx.clone();
        parallel_ctx.cancel = batch_cancel.clone();
        parallel_ctx.op = tool_ctx.op.with_cancel(batch_cancel.clone());
        let mut stop_reason = None;
        let mut end_prompt = false;
        let mut suspend_prompt = false;

        macro_rules! finish {
            ($index:expr, $committed:expr) => {{
                let committed = $committed;
                if let Some(batch) = observed {
                    usage.record(batch, $index, &calls[$index].call.name, &committed);
                }
                note_protocol_fault(&mut stop_reason, &committed);
                suspend_prompt |= committed.suspend_turn;
                steps[$index] = Step::Committed;
                finish_committed_tool(
                    inner,
                    tool_ctx,
                    session_id,
                    prompt_id,
                    &calls[$index].call,
                    committed,
                    &mut observations,
                    &mut end_prompt,
                )
                .await
            }};
        }
        macro_rules! finish_joined {
            ($joined:expr) => {{
                match unpack_joined($joined) {
                    Ok((index, committed)) => finish!(index, committed),
                    Err(error) => Err(error),
                }
            }};
        }
        'calls: for (index, item) in calls.iter().enumerate() {
            let call = &item.call;
            // 调度只查询并行性；工具解析、入口限制与执行许可统一由 execute_tool 判定。
            let parallel = item.wait.is_none()
                && tool_ctx
                    .catalog
                    .get(&call.name)
                    .is_some_and(|tool| tool.parallel_safe());

            while !pending.is_empty() && (!parallel || pending.len() >= parallel_limit) {
                let joined = pending.join_next().await.expect("活动批次非空");
                if let Err(error) = finish_joined!(joined) {
                    stop_reason.get_or_insert(error);
                }
                if stop_reason.is_some() || suspend_prompt || end_prompt {
                    break 'calls;
                }
            }
            if tool_ctx.guard.fusion_interrupted() {
                suspend_prompt = true;
                break 'calls;
            }
            steps[index] = Step::Scheduled;
            if tool_ctx.subagent {
                crate::agents::note_activity(inner, session_id, call).await;
            }
            tool_ctx.op.emit(SessionUpdate::ToolStarted {
                prompt_id: prompt_id.to_owned(),
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                parent_tool_call_id: None,
                arguments: call.arguments.clone(),
            });
            let start = Instant::now();
            let share = budget.map(|batch| batch.share(index));
            if parallel {
                let ctx = parallel_ctx.clone();
                let item = item.clone();
                pending.spawn(async move {
                    let committed = run_step(&ctx.core, &ctx, &item, start, share).await;
                    (index, committed)
                });
            } else {
                match run_step(inner, tool_ctx, item, start, share).await {
                    Ok(committed) => {
                        if let Err(error) = finish!(index, committed) {
                            stop_reason.get_or_insert(error);
                        }
                    }
                    Err(error) => {
                        stop_reason.get_or_insert(to_rpc(error));
                    }
                }
                if stop_reason.is_some() || end_prompt || suspend_prompt {
                    break 'calls;
                }
            }
        }

        if stop_reason.is_some() {
            batch_cancel.cancel();
        }
        // 已派发的并行任务可能已在持久化结果，必须等待其完整收尾，不能丢弃后由下方循环重复补写。
        while let Some(joined) = pending.join_next().await {
            if let Err(error) = finish_joined!(joined) {
                stop_reason.get_or_insert(error);
            }
            if stop_reason.is_some() {
                batch_cancel.cancel();
            }
        }

        for (index, item) in calls.iter().enumerate() {
            if steps[index] == Step::Committed {
                continue;
            }
            let call = &item.call;
            if steps[index] == Step::Pending && stop_reason.is_none() {
                tool_ctx.op.emit(SessionUpdate::ToolStarted {
                    prompt_id: prompt_id.to_owned(),
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    parent_tool_call_id: None,
                    arguments: call.arguments.clone(),
                });
            }
            use crate::session::entries::ToolRecovery;
            // 已启动但未提交的调用不能再作为未派发；未接续的等待保留原恢复对象。
            let (outcome, recovery) = if steps[index] == Step::Scheduled {
                (
                    super::unknown_outcome(&call.id),
                    ToolRecovery::OutcomeUnknown,
                )
            } else {
                let outcome = if suspend_prompt {
                    ToolOutcome::suspend_wait(
                        item.wait.clone(),
                        "Turn suspended before this call could continue.",
                    )
                } else {
                    let (code, message) = if stop_reason.is_some() {
                        ("E_CANCELLED", "Prompt aborted; this call was not executed.")
                    } else {
                        ("E_TURN_ENDED", "Turn ended; later calls were not executed.")
                    };
                    let mut outcome = ToolOutcome::failure(code, message);
                    outcome.status = Some(ToolStatus::Cancelled);
                    outcome
                };
                let recovery = item
                    .wait
                    .clone()
                    .map_or(ToolRecovery::NotDispatched, |wait| {
                        ToolRecovery::Suspended { wait }
                    });
                (outcome, recovery)
            };
            let committed =
                match commit_outcome(inner, tool_ctx, call, outcome, 0, Some(recovery)).await {
                    Ok(committed) => committed,
                    Err(error) => {
                        stop_reason.get_or_insert(to_rpc(error));
                        continue;
                    }
                };
            if let Some(batch) = observed {
                usage.record(batch, index, &call.name, &committed);
            }
            if let Err(error) = finish_committed_tool(
                inner,
                tool_ctx,
                session_id,
                prompt_id,
                call,
                committed,
                &mut observations,
                &mut end_prompt,
            )
            .await
            {
                stop_reason.get_or_insert(error);
            }
        }

        if let Some(batch) = observed {
            usage.report(batch, session_id);
        }
        // 批次里刚被停用的插件要立刻让模型与前端看到，不能等到下一次提示。
        flush_plugin_notices(&tool_ctx.plugins, &record.state, inner, session_id).await;
        if let Some(error) = stop_reason {
            return Err(error);
        }
        if tool_ctx.guard.progress() != progress_before {
            for (_, changed, _) in &mut observations {
                *changed = true;
            }
        }
        // 全是只读调用的批次不必在意完成顺序；含写入屏障的批次必须按顺序执行。
        if calls.iter().all(|item| {
            item.wait.is_none()
                && inner
                    .tools
                    .get(&item.call.name)
                    .or_else(|| {
                        tool_ctx
                            .catalog
                            .get(&item.call.name)
                            .filter(|tool| tool.origin() == crate::tools::ToolOrigin::Plugin)
                    })
                    .is_some_and(|tool| tool.parallel_safe())
        }) {
            observations.sort_unstable_by_key(|(fingerprint, _, _)| *fingerprint);
        }
        Ok(ToolBatchResult {
            control_end: end_prompt,
            suspend_turn: suspend_prompt,
            observations,
        })
    })
}
