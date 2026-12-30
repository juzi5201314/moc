//! 一次主请求的传输边界：建流、投影可撤销预览、归还供应商名额和记账。这里不重试。
use super::execution::{count_request_images, empty_response_error};
use super::guard::PromptGuard;
use super::persistent::CodexTurn;
use super::preview::Previews;
use super::stream::{DeltaBatcher, ReasoningTiming, TextSpans};
use crate::concurrency::{ProviderPermit, RequestPriority};
use crate::service::operation::OperationContext;
use crate::service::{CallOutcome, CallPhase, CoreInner, plugin_events, record_model_usage};
use crate::session::entries::FailurePhase;
use crate::session::store::now_ms;
use crate::{CoreError, ResolvedModel};
use moc_i18n::t;
use moc_llm::retry::RetryBudget;
use moc_llm::{ChatRequest, ChatResponse, ChatStream, FinishReason, LlmError, StreamEvent, Usage};
use moc_protocol::methods::SessionUpdate;
use std::time::Instant;

pub(super) struct Transport<'a> {
    pub inner: &'a CoreInner,
    pub op: &'a OperationContext,
    pub prompt_id: &'a str,
    pub model: &'a ResolvedModel,
    pub project_config: &'a std::sync::Arc<crate::ResolvedConfig>,
    pub priority: RequestPriority,
    pub guard: &'a PromptGuard,
    pub plugins: &'a moc_plugin::PluginHost,
    pub plugin_context: &'a moc_plugin::CallContext,
    pub responses_turn: &'a moc_llm::ResponsesTurn,
    pub codex: Option<CodexTurn>,
    pub parallel: bool,
}

#[derive(Default)]
pub(super) struct Attempts {
    /// 插件按轮内真实请求编号，输入重建也不回退。
    pub number: u32,
    pub retry: RetryBudget,
    /// 原始传输开关与对应的请求体。WS 降级复用同一份 Codex 请求，手动切换才重编码。
    pub prepared: Option<(bool, moc_llm::PreparedStream)>,
    pub images: moc_llm::RequestDiagnostics,
}

/// 只有返回的响应可以提交；失败路径已释放流并撤销全部工具预览。
#[derive(Default)]
pub(super) struct Generation {
    pub response_id: String,
    pub interrupted: bool,
    pub previews: Previews,
    pub preview_identities: Vec<(usize, String)>,
    pub text_spans: TextSpans,
    pub reasoning_timing: ReasoningTiming,
    pub first_token_ms: Option<u64>,
    pub active_ms: u64,
}

pub(super) enum AttemptError {
    Cancelled,
    ProbeBlocked,
    Local(CoreError),
    Rejected(FailurePhase, LlmError),
}

impl From<CoreError> for AttemptError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Cancelled => Self::Cancelled,
            other => Self::Local(other),
        }
    }
}

impl Transport<'_> {
    pub(super) async fn send(
        &self,
        request: &mut ChatRequest,
        context_tokens: u64,
        attempts: &mut Attempts,
        persistent_deadline: &mut Option<String>,
        usage: &mut Usage,
    ) -> Result<(ChatResponse, Generation), AttemptError> {
        let Self {
            inner,
            op,
            model,
            prompt_id,
            ..
        } = *self;
        let prepare = async |llm: &moc_llm::LlmConfig| {
            tokio::select! {
                biased;
                _ = op.cancel.cancelled() => Err(AttemptError::Cancelled),
                result = inner.client.prepare_stream(llm, request) => {
                    result.map(|prepared| (llm.websocket, prepared))
                        .map_err(|error| AttemptError::Rejected(FailurePhase::Preparation, error))
                }
            }
        };
        if attempts.prepared.is_none() {
            attempts.prepared = Some(prepare(&model.llm).await?);
        }
        // 排队和本地编码不占请求预算，也不产生只有开始、没有结束的插件回调。
        let mut permit = match self.permit(context_tokens).await {
            Err(_) if op.recovery.deadline().is_some() && !op.cancel.is_cancelled() => {
                return Err(AttemptError::ProbeBlocked);
            }
            other => other?,
        };
        if self.codex.is_some_and(|turn| turn.expired()) {
            return Err(AttemptError::Rejected(
                FailurePhase::Preparation,
                LlmError::Persistent(t!("llm.err.persistent_expired").into_owned()),
            ));
        }
        // 入场后才读取传输开关。提示中途保存配置时不更换本轮的模型、鉴权或请求内容。
        let mut llm = std::borrow::Cow::Borrowed(&model.llm);
        if llm.protocol == moc_llm::Protocol::OpenAiResponses {
            let current = inner.config_for_key(&self.project_config.cwd, true).await?;
            if !std::sync::Arc::ptr_eq(&current, self.project_config) {
                let enabled = current
                    .resolve_model(model.actual_selector())
                    .is_ok_and(|next| next.llm.websocket && next.llm.base_url == llm.base_url);
                if enabled != llm.websocket {
                    llm.to_mut().websocket = enabled;
                }
            }
        }
        attempts.retry.configure_stream(&llm, self.responses_turn);
        let cached = attempts.prepared.as_mut().expect("请求体已准备");
        if cached.0 != llm.websocket {
            *cached = prepare(&llm).await?;
        }
        let prepared = &cached.1;
        if attempts.number == 0 && llm.websocket {
            // 预热沿用正式请求的权限、配置和并发许可，取消时立即丢弃在途连接。
            tokio::select! {
                biased;
                _ = op.cancel.cancelled() => return Err(AttemptError::Cancelled),
                _ = inner.client.prewarm_websocket(&llm, request, prepared, self.responses_turn) => {}
            }
        }
        attempts.number += 1;
        plugin_events::before_model_call(
            self.plugins,
            self.plugin_context,
            prompt_id,
            attempts.number,
            &model.provider_id,
            &model.selector,
            Some(model.thinking_level.as_str()),
            request.messages.len(),
            request.tools.len(),
            context_tokens,
            model.max_output_tokens,
        )
        .await;
        let started = Instant::now();
        attempts.retry.begin_attempt();
        let mut observation = inner.observe_call(
            &op.session_id,
            CallPhase::Prompt,
            request.max_output_tokens,
            started,
        );
        attempts.images = prepared.diagnostics();
        if let Some(review) = &op.review {
            review.requesting();
        }
        let streamed = tokio::select! {
            biased;
            _ = op.cancel.cancelled() => None,
            result = inner.client.stream_once_in_turn(&llm, request, prepared, self.responses_turn) => Some(result),
        };
        let mut generation = Generation::default();
        let mut failed_usage = None;
        let failure = match streamed {
            None => None,
            Some(Err(error)) => Some((FailurePhase::Request, error)),
            Some(Ok(stream)) => {
                // prime 后不再持有序列化请求体与整份历史。流内失败时由本轮驱动重新投影。
                attempts.prepared = None;
                let images = count_request_images(&request.messages);
                request.messages = Vec::new();
                op.emit(SessionUpdate::GenerationStarted {
                    prompt_id: prompt_id.to_owned(),
                });
                generation.response_id = crate::ids::entry_id();
                let response = self
                    .receive(
                        stream,
                        &mut permit,
                        started,
                        images,
                        persistent_deadline,
                        &mut generation,
                    )
                    .await;
                if let Some(review) = &op.review {
                    review.confirm(match &response {
                        Ok(response) => response.usage,
                        Err((_, spent)) => *spent,
                    });
                }
                if let Some(observation) = &mut observation {
                    observation.call.ttft_ms = generation.first_token_ms;
                }
                if response.is_err() || generation.interrupted || self.guard.violation().is_some() {
                    generation.previews.resolve(op, prompt_id, &[]);
                }
                match response {
                    Ok(response) => {
                        generation.active_ms = started.elapsed().as_millis() as u64;
                        if let Some(observation) = &mut observation {
                            if generation.interrupted {
                                observation.call.usage = Some(response.usage);
                            } else {
                                observation.finished(&response);
                            }
                        }
                        // 完整响应沿用先落库再记账的顺序，避免辅助步骤失败吞掉已收到的结果。
                        return Ok((response, generation));
                    }
                    Err((error, spent)) => {
                        failed_usage = Some(spent);
                        crate::session::state::add_usage(usage, spent);
                        Some((FailurePhase::Stream, error))
                    }
                }
            }
        };
        let outcome = match &failure {
            None | Some((_, LlmError::Guard(_))) => CallOutcome::Cancelled,
            Some((_, error)) => {
                permit.report_llm_error(error, &model.llm.retry);
                if error.is_capacity_error() {
                    CallOutcome::CapacityRejected
                } else {
                    CallOutcome::Failed
                }
            }
        };
        drop(permit);
        let active_ms = started.elapsed().as_millis() as u64;
        if let Some(observation) = &mut observation {
            observation.call.usage = failed_usage;
            observation.call.outcome = outcome.clone();
        }
        drop(observation);
        let reason = match &failure {
            None => Some(FinishReason::Cancelled),
            Some((_, LlmError::Guard(_))) => Some(FinishReason::LoopDetected),
            _ => None,
        };
        plugin_events::after_model_call(
            self.plugins,
            self.plugin_context,
            prompt_id,
            attempts.number,
            reason.as_ref(),
            failed_usage,
            generation.first_token_ms,
            active_ms,
            &[],
            failure
                .as_ref()
                .map(|(_, error)| error.to_string())
                .as_deref(),
        )
        .await;
        record_model_usage(
            inner,
            &op.session_id,
            model.actual_selector(),
            failed_usage.unwrap_or_default(),
            active_ms,
            generation.first_token_ms,
            outcome,
        )
        .await?;
        Err(match failure {
            Some((phase, error)) => AttemptError::Rejected(phase, error),
            None => AttemptError::Cancelled,
        })
    }

    async fn receive(
        &self,
        mut stream: ChatStream,
        permit: &mut ProviderPermit,
        started: Instant,
        images: usize,
        persistent_deadline: &mut Option<String>,
        generation: &mut Generation,
    ) -> Result<ChatResponse, (LlmError, Usage)> {
        let Self {
            op,
            prompt_id,
            guard,
            model,
            ..
        } = *self;
        let response_id = &generation.response_id;
        let previews = &mut generation.previews;
        let mut deltas = DeltaBatcher::default();
        loop {
            let event = tokio::select! {
                biased;
                _ = op.cancel.cancelled() => {
                    deltas.flush(op, prompt_id, response_id);
                    generation.interrupted = true;
                    return Ok(if guard.violation().is_some() {
                        stream.discard(guard.reason())
                    } else {
                        stream.interrupt()
                    });
                }
                _ = wait_until(deltas.deadline()) => {
                    deltas.flush(op, prompt_id, response_id);
                    continue;
                }
                _ = wait_until(previews.deadline()) => {
                    deltas.flush(op, prompt_id, response_id);
                    previews.flush_due(op, prompt_id);
                    continue;
                }
                event = stream.next_event() => event,
            };
            if guard.violation().is_some() {
                deltas.flush(op, prompt_id, response_id);
                generation.interrupted = true;
                return Ok(stream.discard(guard.reason()));
            }
            let event = match event {
                Some(Ok(event)) => event,
                Some(Err(error)) => {
                    deltas.clear();
                    return Err((error, stream.usage()));
                }
                None => {
                    deltas.flush(op, prompt_id, response_id);
                    let spent = stream.usage();
                    generation.preview_identities = stream.tool_call_identities();
                    let response = stream.finish().await.map_err(|error| (error, spent))?;
                    if let Some(error) = empty_response_error(&response, &model.selector, images) {
                        return Err((error, response.usage));
                    }
                    permit.report_success();
                    return Ok(response);
                }
            };
            if generation.first_token_ms.is_none() && event.starts_output() {
                generation.first_token_ms = Some(started.elapsed().as_millis() as u64);
                permit.report_success();
            }
            let now = now_ms();
            generation.text_spans.observe(&event, now);
            generation.reasoning_timing.observe(&event, now);
            if previews.apply(&event) && previews.has_dirty() {
                deltas.flush(op, prompt_id, response_id);
                previews.flush(op, prompt_id);
            }
            if model.thinking_level == crate::ThinkingLevel::Persistent
                && self.codex.is_none()
                && let StreamEvent::ReasoningItem { item, .. } = &event
                && let Some(deadline) = moc_llm::ReasoningItem::deadline(item)
                && persistent_deadline.as_deref() != Some(deadline)
            {
                deltas.flush(op, prompt_id, response_id);
                *persistent_deadline = Some(deadline.to_owned());
                op.emit(SessionUpdate::PersistentDeadline {
                    prompt_id: prompt_id.to_owned(),
                    deadline: deadline.to_owned(),
                    local: false,
                });
            }
            // Fusion 并行时，直到整轮结束才能区分工具调用与抢先给出的最终答复。
            if !self.parallel || matches!(event, StreamEvent::Usage(_)) {
                deltas.push(op, prompt_id, response_id, event);
            }
        }
    }

    async fn permit(&self, context_tokens: u64) -> Result<ProviderPermit, CoreError> {
        let Self {
            inner,
            op,
            prompt_id,
            model,
            priority,
            ..
        } = *self;
        let mut notified_provider_wait = false;
        op.recovery.authorize(inner, &model.rate_key(), false);
        let permit_res = inner
            .provider_permit_with_notice(
                model,
                priority,
                context_tokens,
                &op.cancel,
                op.recovery.deadline(),
                |wait| {
                    let scope = if model.rate_scope == crate::concurrency::RateScope::Provider {
                        &model.provider_id
                    } else {
                        &model.id
                    };
                    let live_wait = match wait {
                        crate::concurrency::GateWait::Cooldown(remaining)
                            if remaining >= std::time::Duration::from_millis(200) =>
                        {
                            let wait_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
                            Some(moc_protocol::methods::LiveProviderWait {
                                provider: model.provider_id.clone(),
                                kind: moc_protocol::methods::ProviderWaitKind::Cooldown,
                                wait_ms: Some(wait_ms),
                                in_flight: None,
                                limit: None,
                                message: t!(
                                    "core.err.provider_cooldown_wait",
                                    secs = format!("{:.1}", remaining.as_secs_f64()),
                                    provider = scope
                                )
                                .into_owned(),
                                at_ms: now_ms(),
                            })
                        }
                        crate::concurrency::GateWait::Cooldown(_) => None,
                        crate::concurrency::GateWait::Concurrency {
                            in_flight,
                            limit,
                            probing,
                            model_limited,
                        } => {
                            let in_flight_u32 = u32::try_from(in_flight).unwrap_or(u32::MAX);
                            let limit_u32 = u32::try_from(limit).unwrap_or(u32::MAX);
                            let message = if probing {
                                t!("core.err.provider_probing_wait", provider = scope).into_owned()
                            } else {
                                t!(
                                    "core.err.provider_concurrency_wait",
                                    provider = if model_limited {
                                        &model.id
                                    } else {
                                        &model.provider_id
                                    },
                                    in_flight = in_flight_u32,
                                    limit = limit_u32
                                )
                                .into_owned()
                            };
                            Some(moc_protocol::methods::LiveProviderWait {
                                provider: model.provider_id.clone(),
                                kind: if probing {
                                    moc_protocol::methods::ProviderWaitKind::Probing
                                } else {
                                    moc_protocol::methods::ProviderWaitKind::Concurrency
                                },
                                wait_ms: None,
                                in_flight: Some(in_flight_u32),
                                limit: Some(limit_u32),
                                message,
                                at_ms: now_ms(),
                            })
                        }
                    };
                    if let Some(wait) = live_wait {
                        notified_provider_wait = true;
                        op.emit(SessionUpdate::ProviderWaiting {
                            prompt_id: prompt_id.to_owned(),
                            wait: Some(wait),
                        });
                    }
                },
            )
            .await;
        if notified_provider_wait {
            op.emit(SessionUpdate::ProviderWaiting {
                prompt_id: prompt_id.to_owned(),
                wait: None,
            });
        }
        permit_res
    }
}

async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
