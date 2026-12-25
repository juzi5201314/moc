//! 只读旁路问答：复制当前模型视图，单次生成，不进入主会话的工具与持久化流程。

use std::path::PathBuf;
use std::sync::Arc;

use super::operation::{OperationContext, OperationGuard};
use super::prompt::execution::{
    blocked_response_notice, count_request_images, empty_response_error,
};
use super::prompt::request::{CacheAnchors, build_request};
use super::{CoreInner, invalid_params, to_rpc};
use crate::compact::{self, replay::model_messages};
use moc_i18n::t;
use moc_llm::{ContentPart, FinishReason, Message, Role, StreamEvent, Usage};
use moc_protocol::methods::{
    BtwExchange, BtwParams, BtwResult, BtwUpdate, MAX_BTW_HISTORY_TURNS, SessionUpdate,
};
use moc_protocol::{RpcError, RpcErrorCode};

pub(crate) async fn run(
    inner: Arc<CoreInner>,
    op: OperationContext,
    _guard: OperationGuard,
    params: BtwParams,
) -> Result<BtwResult, RpcError> {
    let request_id = params.request_id;
    let question = params.question.clone();
    op.emit(SessionUpdate::BtwEvent {
        operation_id: op.operation_id.clone(),
        request_id,
        question: Some(question.clone()),
        update: BtwUpdate::Started,
    });
    let outcome = run_inner(inner, &op, params).await;
    match &outcome {
        Ok(result) => {
            op.emit(SessionUpdate::BtwEvent {
                operation_id: op.operation_id.clone(),
                request_id,
                question: Some(question),
                update: BtwUpdate::Finished {
                    result: Box::new(result.clone()),
                },
            });
        }
        Err(error) => {
            op.emit(SessionUpdate::BtwEvent {
                operation_id: op.operation_id.clone(),
                request_id,
                question: Some(question),
                update: BtwUpdate::Failed {
                    message: error.message.clone(),
                },
            });
        }
    }
    outcome
}

async fn run_inner(
    inner: Arc<CoreInner>,
    op: &OperationContext,
    params: BtwParams,
) -> Result<BtwResult, RpcError> {
    if params.question.trim().is_empty() {
        return Err(invalid_params(t!("core.err.btw_empty").into_owned()));
    }
    if params.history.len() > MAX_BTW_HISTORY_TURNS {
        return Err(invalid_params(
            t!("core.err.btw_max_turns", max = MAX_BTW_HISTORY_TURNS).into_owned(),
        ));
    }
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    // 不抢主提示锁、不申请写租约；锁内只复制当前模型视图，不复制整份日志或等待 I/O。
    let (cwd, selector, fast_mode, messages) = {
        let state = record.state.lock().await;
        (
            PathBuf::from(&state.session.cwd),
            state.model.clone(),
            state.session.fast_mode,
            model_messages(&state, None, None),
        )
    };
    let project = inner
        .prompt_project(&params.session_id, &cwd)
        .await
        .map_err(to_rpc)?;
    let config = &project.config;
    let model = config
        .resolve_model(&selector)
        .map_err(to_rpc)?
        .with_fast_mode(fast_mode);
    if !model.capabilities.text {
        return Err(RpcError::new(
            RpcErrorCode::NotSupported.code(),
            t!("core.err.btw_no_text").into_owned(),
        ));
    }
    let context = project.context_files().await.map_err(to_rpc)?;
    let system = crate::system_prompt::build_btw(
        config,
        &model,
        &cwd,
        &context.files,
        &op.capabilities.frontend,
    );
    let mut base = system.messages;
    base.extend(messages.into_iter().map(|message| {
        compact::replay::repair_tool_history(textualize_tools(message), Some(&model))
    }));
    base.push(Message::user_text(
        "The main-session reference ends here. The following messages form a separate side conversation.",
    ));
    let (messages, history_turns_used) =
        fit_history(base, &params.history, &params.question, &model)?;
    let mut request = build_request(
        &model,
        config,
        messages,
        Vec::new(),
        &params.session_id,
        CacheAnchors {
            instruction_static: &system.static_prefix,
            trailing_reminders: 0,
        },
    );
    // 不发送 `tool_choice`：部分供应商在没有 `tools` 时拒绝该字段。旁路本来就不
    // 提供工具，模型若仍返回调用会被显式拒绝。
    request.parallel_tool_calls = None;
    let mut llm = model.llm.clone();
    // extra_body 会直接进入线上请求；旁路不能借配置重新获得工具或服务端动作。
    for key in [
        "tools",
        "tool_choice",
        "functions",
        "function_call",
        "parallel_tool_calls",
        "context_management",
        "mcp_servers",
    ] {
        llm.extra_body.remove(key);
    }
    let cancel = op.cancel.clone();
    let mut result = BtwResult {
        session_id: params.session_id.clone(),
        request_id: params.request_id,
        model: model.selector.clone(),
        text: String::new(),
        finish_reason: FinishReason::Cancelled,
        usage: Usage::default(),
        history_turns_used,
    };
    let request_images = count_request_images(&request.messages);
    let mut budget = moc_llm::retry::RetryBudget::default();
    let emit_btw = |question: Option<String>, update: BtwUpdate| {
        op.emit(SessionUpdate::BtwEvent {
            operation_id: op.operation_id.clone(),
            request_id: params.request_id,
            question,
            update,
        });
    };
    let mut question_once = Some(params.question.clone());
    let response = 'attempts: loop {
        emit_btw(question_once.take(), BtwUpdate::Waiting);
        let mut permit = match inner.provider_permit(&model, &cancel).await {
            Ok(permit) => permit,
            Err(crate::CoreError::Cancelled) => return Ok(result),
            Err(error) => return Err(to_rpc(error)),
        };
        let streamed = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(result),
            response = inner.client.stream_with_budget(&llm, &request, &mut budget) => response,
        };
        let mut stream = match streamed {
            Ok(stream) => stream,
            Err(moc_llm::LlmError::Guard(_)) => {
                result.finish_reason = FinishReason::LoopDetected;
                return Ok(result);
            }
            Err(error) => {
                permit.report_llm_error(&error, &llm.retry);
                return Err(llm_error(error));
            }
        };
        emit_btw(None, BtwUpdate::Generating);
        let response = loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let mut response = stream.interrupt();
                    response.finish_reason = FinishReason::Cancelled;
                    break Ok(response);
                }
                event = stream.next_event() => match event {
                    Some(Ok(event)) => {
                        if event.starts_output() {
                            permit.report_success();
                        }
                        let update = match event {
                            StreamEvent::TextDelta { text, .. } => Some(BtwUpdate::TextDelta { text }),
                            StreamEvent::ReasoningDelta { text, .. } => Some(BtwUpdate::ReasoningDelta { text }),
                            StreamEvent::ToolCallStart { .. }
                            | StreamEvent::ToolCallArgumentsDelta { .. }
                            | StreamEvent::ToolCallSnapshot { .. }
                            | StreamEvent::Done { finish_reason: FinishReason::ToolCalls } => {
                                return Err(tools_unavailable());
                            }
                            _ => None,
                        };
                        if let Some(update) = update {
                            emit_btw(None, update);
                        }
                    }
                    Some(Err(moc_llm::LlmError::Guard(_))) => {
                        break Ok(stream.discard(FinishReason::LoopDetected));
                    }
                    Some(Err(error)) => break Err(error),
                    None => match stream.finish().await {
                        Ok(response) => {
                            if let Some(error) =
                                empty_response_error(&response, &model.selector, request_images)
                            {
                                break Err(error);
                            }
                            permit.report_success();
                            break Ok(response);
                        }
                        Err(error) => break Err(error),
                    },
                }
            }
        };
        if let Err(error) = &response {
            permit.report_llm_error(error, &llm.retry);
        }
        drop(permit);
        match response {
            Ok(response) => break 'attempts response,
            Err(error) => {
                let delay = budget.next_delay(&llm.retry, error).map_err(llm_error)?;
                emit_btw(None, BtwUpdate::Waiting);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(result),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    };
    if response.finish_reason != FinishReason::Cancelled
        && (response.message.tool_calls().next().is_some()
            || response.finish_reason == FinishReason::ToolCalls)
    {
        return Err(tools_unavailable());
    }
    if response.finish_reason != FinishReason::Cancelled
        && let Some(notice) = blocked_response_notice(&response)
    {
        return Err(RpcError::new(RpcErrorCode::InternalError.code(), notice));
    }
    // 累加器是权威结果；块顺序可能不同于增量到达顺序，不能在 core 再拼一份文本。
    result.text = response.message.text();
    result.finish_reason = response.finish_reason;
    result.usage = response.usage;
    Ok(result)
}

fn tools_unavailable() -> RpcError {
    RpcError::new(
        RpcErrorCode::NotSupported.code(),
        t!("core.err.btw_no_tools").into_owned(),
    )
}

fn llm_error(error: moc_llm::LlmError) -> RpcError {
    if error
        .api_error()
        .is_some_and(|api| api.kind == moc_llm::ApiErrorKind::ContextLength)
    {
        return to_rpc(crate::CoreError::ContextOverflow(
            t!("core.err.btw_overflow").into_owned(),
        ));
    }
    to_rpc(error.into())
}

/// 只把历史工具变成参考文本，避免快照恰好位于工具执行中间时形成孤立调用。
fn textualize_tools(mut message: Message) -> Message {
    if message.role == Role::Tool {
        message.role = Role::User;
    }
    for part in &mut message.content {
        let text = match part {
            ContentPart::ToolCall(call) => format!(
                "<historical-tool-call name=\"{}\" id=\"{}\">\n{}\n</historical-tool-call>",
                call.name, call.id, call.arguments
            ),
            ContentPart::ToolResult(result) => format!(
                "<historical-tool-result id=\"{}\" error=\"{}\">\n{}\n[{} historical images]\n</historical-tool-result>",
                result.tool_call_id,
                result.is_error,
                result.content,
                result.images.len()
            ),
            _ => continue,
        };
        *part = ContentPart::Text(text);
    }
    message
}

/// 历史最多 20 轮，线性估算一次，再按完整问答从旧到新淘汰；主上下文始终不动。
fn fit_history(
    mut base: Vec<Message>,
    history: &[BtwExchange],
    question: &str,
    model: &crate::ResolvedModel,
) -> Result<(Vec<Message>, usize), RpcError> {
    debug_assert!(history.len() <= MAX_BTW_HISTORY_TURNS);
    let counter = compact::TokenCounter::for_model(model);
    let question = Message::user_text(question);
    let fixed = counter
        .messages_tokens(&base)
        .saturating_add(counter.message_tokens(&question))
        .saturating_add(u64::from(model.max_output_tokens));
    if fixed > model.context_window {
        return Err(to_rpc(crate::CoreError::ContextOverflow(
            t!(
                "core.err.btw_budget_exceeded",
                tokens = fixed,
                window = model.context_window
            )
            .into_owned(),
        )));
    }
    let turns: Vec<_> = history
        .iter()
        .map(|exchange| {
            let pair = [
                Message::user_text(&exchange.question),
                compact::replay::repair_tool_history(
                    Message::assistant_text(&exchange.answer),
                    Some(model),
                ),
            ];
            let tokens = counter.messages_tokens(&pair);
            (pair, tokens)
        })
        .collect();
    let mut total = turns
        .iter()
        .fold(fixed, |sum, (_, tokens)| sum.saturating_add(*tokens));
    let mut removed = 0;
    while total > model.context_window {
        total = total.saturating_sub(turns[removed].1);
        removed += 1;
    }
    let used = turns.len() - removed;
    base.reserve(used * 2 + 1);
    for (pair, _) in turns.into_iter().skip(removed) {
        base.extend(pair);
    }
    base.push(question);
    Ok((base, used))
}

#[cfg(test)]
mod tests;
