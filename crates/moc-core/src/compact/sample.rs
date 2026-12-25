//! 压缩算法共用的同会话采样：缓存前缀、取消、供应商限流与用量记账。

use std::time::Instant;

use moc_llm::{Message, ToolDef};
use tokio_util::sync::CancellationToken;

use crate::ResolvedModel;
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::service::prompt::request::CacheAnchors;

/// 摘要请求复用的提示骨架：指令消息、缓存断点位置和工具定义。
#[derive(Clone, Copy)]
pub(crate) struct PromptSkeleton<'a> {
    pub system: &'a [Message],
    pub static_prefix: &'a [usize],
    pub tools: &'a [ToolDef],
}

/// 一次摘要采样的固定上下文；同一会话的各档输入和每次尝试共用一份。
pub(crate) struct Sampler<'a> {
    pub(super) inner: &'a CoreInner,
    pub(super) config: &'a ResolvedConfig,
    pub(super) session_id: &'a str,
    pub(super) model: &'a ResolvedModel,
    pub(super) skeleton: PromptSkeleton<'a>,
}

impl<'a> Sampler<'a> {
    pub(crate) fn new(
        inner: &'a CoreInner,
        config: &'a ResolvedConfig,
        session_id: &'a str,
        model: &'a ResolvedModel,
        skeleton: PromptSkeleton<'a>,
    ) -> Self {
        Self {
            inner,
            config,
            session_id,
            model,
            skeleton,
        }
    }

    pub(crate) fn model_selector(&self) -> &str {
        &self.model.selector
    }

    /// 发一次摘要请求，返回模型未经清洗的原始输出。
    pub(crate) async fn sample(
        &self,
        cancel: &CancellationToken,
        messages: &[Message],
        prompt: &str,
        max_output_tokens: Option<u32>,
        phase: crate::service::CallPhase,
    ) -> Result<String, CoreError> {
        let PromptSkeleton {
            system,
            static_prefix,
            tools,
        } = self.skeleton;
        // 只有未收齐结果的末组不能合法编码。它完整留在会话里，绝不发送孤立结果或伪造回执。
        let messages = complete_groups(messages);
        let mut request_messages = Vec::with_capacity(system.len() + messages.len() + 1);
        request_messages.extend_from_slice(system);
        request_messages.extend_from_slice(messages);
        // 末尾追加宿主指令，不伪装成新的用户轮次，也不让协议把它合并到系统前缀。
        request_messages.push(Message::custom(prompt));
        let mut request = crate::service::prompt::request::build_request(
            self.model,
            self.config,
            request_messages,
            tools.to_vec(),
            self.session_id,
            CacheAnchors {
                instruction_static: static_prefix,
                // 摘要是本次请求特有的最后一条消息，不能放缓存断点。
                trailing_reminders: 1,
            },
        );
        if let Some(limit) = max_output_tokens {
            request.max_output_tokens = Some(limit);
        }
        let mut permit = self.inner.provider_permit(self.model, cancel).await?;
        // 换档和质量修复统一由摘要层计数，避免与供应商重试相乘。
        let mut llm = self.model.llm.clone();
        llm.retry.max_attempts = 1;
        let request_started = Instant::now();
        let mut observation = self.inner.observe_call(
            self.session_id,
            phase,
            request.max_output_tokens,
            request_started,
        );
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(permit);
                drop(observation);
                crate::service::record_model_usage(
                    self.inner, self.session_id, self.model.actual_selector(), moc_llm::Usage::default(),
                    request_started.elapsed().as_millis() as u64, None, crate::service::CallOutcome::Cancelled,
                ).await?;
                return Err(CoreError::Cancelled);
            },
            result = self.inner.client.complete(&llm, &request) => match result {
                Ok(response) => {
                    permit.report_success();
                    response
                }
                Err(error) => {
                    permit.report_llm_error(&error, &self.model.llm.retry);
                    if let Some(observation) = &mut observation {
                        observation.failed(&error);
                    }
                    drop(observation);
                    drop(permit);
                    crate::service::record_model_usage(
                        self.inner, self.session_id, self.model.actual_selector(), moc_llm::Usage::default(),
                        request_started.elapsed().as_millis() as u64, None, crate::service::CallOutcome::Failed,
                    ).await?;
                    if let moc_llm::LlmError::Guard(violation) = &error
                        && let Some(guard) =
                            self.inner.runtime(self.session_id).await.guard.lock().clone()
                    {
                        guard.stop(violation.clone());
                    }
                    return Err(error.into());
                }
            },
        };
        drop(permit);
        if let Some(observation) = &mut observation {
            observation.finished(&response);
        }
        drop(observation);
        let active_ms = u64::try_from(request_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::info!(session = self.session_id, model = %self.model.selector,
            input = response.usage.input_tokens, cached = response.usage.cached_input_tokens,
            output = response.usage.output_tokens, active_ms, "摘要请求实际用量");
        crate::service::record_model_usage(
            self.inner,
            self.session_id,
            self.model.actual_selector(),
            response.usage,
            active_ms,
            // 摘要用非流式 complete，没有可观测的首 token。
            None,
            crate::service::CallOutcome::Finished(response.finish_reason.clone()),
        )
        .await?;
        // 有界交接不能把输出上限截断或工具调用当成完整状态；Grok 原采样语义不变。
        if max_output_tokens.is_some()
            && !matches!(
                response.finish_reason,
                moc_llm::FinishReason::Stop | moc_llm::FinishReason::StopSequence
            )
        {
            return Err(CoreError::ContextOverflow(format!(
                "有界交接未正常结束（{:?}），未替换历史",
                response.finish_reason
            )));
        }
        Ok(response.message.text())
    }
}

fn complete_groups(messages: &[Message]) -> &[Message] {
    let Some(owner) = messages
        .iter()
        .rposition(|m| !matches!(m.role, moc_llm::Role::Tool | moc_llm::Role::Custom))
    else {
        return messages;
    };
    if messages[owner].role == moc_llm::Role::Assistant
        && messages[owner].content.tool_call_ids().count()
            > messages[owner + 1..]
                .iter()
                .take_while(|m| m.role == moc_llm::Role::Tool)
                .count()
    {
        return &messages[..owner];
    }
    messages
}
