use super::RequestWarning;
use crate::service::operation::OperationContext;
use moc_i18n::t;
use moc_protocol::methods::SessionUpdate;
use std::time::Duration;

pub(super) fn emit_request_retry(
    op: &OperationContext,
    prompt_id: &str,
    attempt: u32,
    max: u32,
    delay: Duration,
    reason: &str,
) {
    op.emit(SessionUpdate::GenerationRetry {
        prompt_id: prompt_id.to_owned(),
        message: t!(
            "core.err.request_retry_notice",
            secs = format!("{:.1}", delay.as_secs_f64()),
            attempt = attempt,
            max = max,
            message = reason,
        )
        .into_owned(),
        retry_in_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
        attempt: Some(attempt),
        max_attempts: Some(max),
        reason: Some(reason.to_owned()),
    });
}

pub(super) fn emit_fatal(op: &OperationContext, prompt_id: &str, message: &str) {
    op.emit(SessionUpdate::Error {
        prompt_id: prompt_id.to_owned(),
        message: message.to_owned(),
        retryable: false,
    });
}

impl RequestWarning {
    pub(super) fn spawn(op: &OperationContext, prompt_id: &str, warn_secs: u64) -> Self {
        let op = op.clone();
        let prompt_id = prompt_id.to_owned();
        Self(tokio::spawn(async move {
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
