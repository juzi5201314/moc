//! 主请求恢复只处理尚未接受的响应。建流后的增量都是预览，首 token 不是提交点。
use super::MAX_THINKING_REDIRECTS;
use super::attempt::Attempts;
use crate::session::entries::FailurePhase;
use moc_llm::retry::RetryWait;
use moc_llm::{ApiErrorKind, LlmError, LoopChannel, LoopViolation, RetryPolicy};
use moc_llm::{ImageLimits, LlmConfig};

/// 仅记住本会话最后一次成功降档的模型；切换供应商、端点或协议不能复用。
#[derive(Default)]
pub(crate) struct LearnedLimits(parking_lot::Mutex<Option<ModelLimits>>);

struct ModelLimits {
    provider: String,
    endpoint: String,
    model: String,
    protocol: moc_llm::Protocol,
    limits: ImageLimits,
}

impl LearnedLimits {
    pub(crate) fn get(&self, cfg: &LlmConfig) -> ImageLimits {
        self.0
            .lock()
            .as_ref()
            .filter(|saved| {
                saved.provider == cfg.provider_id
                    && saved.endpoint == cfg.base_url
                    && saved.model == cfg.model
                    && saved.protocol == cfg.protocol
            })
            .map(|saved| saved.limits)
            .unwrap_or_default()
    }

    pub(super) fn remember(&self, cfg: &LlmConfig, limits: ImageLimits) {
        *self.0.lock() = Some(ModelLimits {
            provider: cfg.provider_id.clone(),
            endpoint: cfg.base_url.clone(),
            model: cfg.model.clone(),
            protocol: cfg.protocol,
            limits: limits.reusable(),
        });
    }
}

pub(super) enum Action {
    Cancel,
    Stop(LoopViolation),
    Fail(LlmError),
    Backoff { wait: RetryWait, reason: String },
    Compact(LlmError),
    ReduceImages(ImageLimits),
    StripReasoning(LlmError),
    Redirect(LoopViolation),
}

/// 恢复预算按轮计数。只有 Responses 从 WS 切到 HTTP 时重置流重试计数。
pub(super) struct Recovery {
    pub compactions_left: u8,
    pub can_strip: bool,
    pub image_retries: u8,
    pub image_limits: ImageLimits,
}

impl Recovery {
    pub(super) fn new(compaction_enabled: bool, image_limits: ImageLimits) -> Self {
        Self {
            compactions_left: if compaction_enabled { 2 } else { 0 },
            can_strip: true,
            image_retries: 0,
            image_limits,
        }
    }

    pub(super) fn decide(
        &self,
        phase: FailurePhase,
        error: LlmError,
        attempts: &mut Attempts,
        policy: &RetryPolicy,
        thinking_redirects: usize,
        cancelled: bool,
    ) -> Action {
        if cancelled {
            return Action::Cancel;
        }
        // 只有准备、建流和可撤回预览三个阶段可重发；已接受的响应和工具批次不进入恢复循环。
        if !matches!(
            phase,
            FailurePhase::Preparation | FailurePhase::Request | FailurePhase::Stream
        ) {
            return Action::Fail(error);
        }
        if let LlmError::Guard(violation) = error {
            return if phase == FailurePhase::Stream
                && violation.kind == LoopChannel::Reasoning
                && thinking_redirects < MAX_THINKING_REDIRECTS
            {
                Action::Redirect(violation)
            } else {
                Action::Stop(violation)
            };
        }
        if phase != FailurePhase::Preparation
            && self.image_retries < 3
            && let Some(limits) = self.image_limits.reduced(&error, attempts.images)
        {
            return Action::ReduceImages(limits);
        }
        if error.is_image_limit() {
            return Action::Fail(error);
        }
        if error.is_capacity_error() {
            return if self.compactions_left > 0 {
                Action::Compact(error)
            } else {
                Action::Fail(error)
            };
        }
        // 准备失败没有发出请求，不能用尚未扣减的请求预算原样重试。
        if phase == FailurePhase::Preparation {
            return Action::Fail(error);
        }
        if error
            .api_error()
            .is_some_and(|api| api.kind == ApiErrorKind::ThinkingSignatureInvalid)
        {
            return if self.can_strip {
                Action::StripReasoning(error)
            } else {
                Action::Fail(error)
            };
        }
        let reason = error.retry_summary();
        match attempts.retry.next_retry(policy, error) {
            Ok(wait) => Action::Backoff { wait, reason },
            Err(error) => Action::Fail(error),
        }
    }
}
