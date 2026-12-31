use super::RequestWarning;
use crate::service::operation::OperationContext;
use moc_i18n::t;
use moc_llm::retry::{RetryNotice, RetryWait};
use moc_protocol::methods::SessionUpdate;
use std::time::Duration;

pub(super) async fn wait_for_retry(
    op: &OperationContext,
    prompt_id: &str,
    wait: RetryWait,
    reason: String,
    streaming: bool,
) {
    let sleep = tokio::time::sleep(wait.delay);
    if let RetryNotice::Countdown { attempt, max } = wait.notice {
        emit_request_retry(op, prompt_id, attempt, max, wait.delay, reason, streaming);
        return sleep.await;
    }
    if streaming || wait.notice == RetryNotice::Fallback {
        op.emit(SessionUpdate::GenerationDiscarded {
            prompt_id: prompt_id.to_owned(),
        });
    }
    let warn = |message: String, transient| {
        op.emit(SessionUpdate::GuardNotice {
            prompt_id: prompt_id.to_owned(),
            message,
            terminal: false,
            transient,
        })
    };
    if let RetryNotice::Reconnect { retry, max } = wait.notice {
        warn(
            t!(
                "core.err.responses_reconnect",
                retry = retry,
                max = max,
                reason = reason
            )
            .into_owned(),
            true,
        );
    }
    sleep.await;
    // 降级不跳过服务端的 Retry-After；等待时取消则不会报告已切换。
    if wait.notice == RetryNotice::Fallback {
        warn(
            t!("core.err.responses_fallback", reason = reason).into_owned(),
            false,
        );
    }
}

fn emit_request_retry(
    op: &OperationContext,
    prompt_id: &str,
    attempt: u32,
    max: u32,
    delay: Duration,
    reason: String,
    discard_preview: bool,
) {
    // TUI 按本地化锚点定位秒数并替换成倒数。
    let secs = format!("{:.1}", delay.as_secs_f64());
    let message = if discard_preview {
        t!(
            "core.err.retry_notice",
            secs = secs,
            attempt = attempt,
            max = max,
            message = reason,
        )
    } else {
        t!(
            "core.err.request_retry_notice",
            secs = secs,
            attempt = attempt,
            max = max,
            message = reason,
        )
    };
    op.emit(SessionUpdate::GenerationRetry {
        prompt_id: prompt_id.to_owned(),
        message: message.into_owned(),
        retry_in_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
        attempt: Some(attempt),
        max_attempts: Some(max),
        reason: Some(reason),
    });
}

/// 恢复要先改写输入，没有倒计时，也还不能承诺会再发请求。
pub(super) fn discard_preview(op: &OperationContext, prompt_id: &str, message: String) {
    op.emit(SessionUpdate::GenerationRetry {
        prompt_id: prompt_id.to_owned(),
        message,
        retry_in_ms: 0,
        attempt: None,
        max_attempts: None,
        reason: None,
    });
}

pub(super) fn emit_fatal(op: &OperationContext, prompt_id: &str, message: &str) {
    const MAX_FATAL_BYTES: usize = 8 * 1024;
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return;
    }
    let bounded = if trimmed.len() <= MAX_FATAL_BYTES {
        trimmed.to_owned()
    } else {
        let mut end = MAX_FATAL_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        let mut out = String::with_capacity(end + '…'.len_utf8());
        out.push_str(trimmed[..end].trim_end());
        out.push('…');
        out
    };
    op.emit(SessionUpdate::Error {
        prompt_id: prompt_id.to_owned(),
        message: bounded,
        retryable: false,
    });
}

impl RequestWarning {
    pub(super) fn spawn(op: &OperationContext, prompt_id: &str, warn_secs: u64) -> Self {
        let op = op.clone();
        let prompt_id = prompt_id.to_owned();
        Self(moc_shared::task::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(warn_secs)).await;
            op.emit(SessionUpdate::GuardNotice {
                prompt_id,
                message: t!("core.err.slow_request_warn", secs = warn_secs).into_owned(),
                terminal: false,
                transient: true,
            });
        }))
    }
}

impl Drop for RequestWarning {
    fn drop(&mut self) {
        self.0.abort();
    }
}
