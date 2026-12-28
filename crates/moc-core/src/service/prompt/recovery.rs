//! 主请求恢复只处理尚未接受的响应。建流后的增量都是预览，首 token 不是提交点。
use super::MAX_THINKING_REDIRECTS;
use crate::session::entries::FailurePhase;
use moc_llm::retry::RetryBudget;
use moc_llm::{ApiErrorKind, LlmError, LoopChannel, LoopViolation, RetryPolicy};
use std::time::Duration;

pub(super) enum Action {
    Cancel,
    Stop(LoopViolation),
    Fail(LlmError),
    Backoff { delay: Duration, reason: String },
    Compact(LlmError),
    StripReasoning(LlmError),
    Redirect(LoopViolation),
}

/// 这两项按轮计数，不随 HTTP / 流错误切换或输入重建重置。思考纠偏仍按整次提示计数。
pub(super) struct Recovery {
    pub compactions_left: u8,
    pub can_strip: bool,
}

impl Recovery {
    pub(super) fn new(compaction_enabled: bool) -> Self {
        Self {
            compactions_left: if compaction_enabled { 2 } else { 0 },
            can_strip: true,
        }
    }

    pub(super) fn decide(
        &self,
        phase: FailurePhase,
        error: LlmError,
        retry: &RetryBudget,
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
        match retry.next_delay(policy, error) {
            Ok(delay) => Action::Backoff { delay, reason },
            Err(error) => Action::Fail(error),
        }
    }
}
