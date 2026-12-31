//! Responses 的 Retry-After 从收到响应头或错误事件时起算，错误传播不重新计时。
use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;
use tokio::time::Instant;

use crate::codec::responses::event_headers;
use crate::{ApiError, ApiErrorKind};

pub(crate) struct RetryAfter {
    delay: Duration,
    deadline: Instant,
}

impl RetryAfter {
    fn after(delay: Duration) -> Option<Self> {
        Some(Self {
            delay,
            deadline: Instant::now().checked_add(delay)?,
        })
    }

    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let now = SystemTime::now();
        let received = Instant::now();
        let delay = if value.bytes().all(|b| b.is_ascii_digit()) {
            Duration::from_secs(value.parse().ok()?)
        } else {
            httpdate::parse_http_date(value)
                .ok()?
                .duration_since(now)
                .unwrap_or_default()
        };
        Some(Self {
            delay,
            deadline: received.checked_add(delay)?,
        })
    }

    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        Self::parse(headers.get(RETRY_AFTER)?.to_str().ok()?)
    }

    // 仅限流错误允许从正文提取 Codex 的 “try again in 1.5s / 250ms” 提示。
    fn from_rate_limit(message: &str) -> Option<Self> {
        let text = message.to_ascii_lowercase();
        let rest = text.split_once("try again in")?.1.trim_start();
        let (number, unit) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit() && c != '.')?);
        let value: f64 = number.parse().ok()?;
        let unit = unit.trim_start();
        if unit.starts_with("ms") {
            Self::after(Duration::from_millis(value as u64))
        } else if unit.starts_with('s') {
            Self::after(Duration::try_from_secs_f64(value).ok()?)
        } else {
            None
        }
    }
}

impl ApiError {
    /// 只识别 Codex 明确分类的错误；其余 `response.failed` 沿用协议解码结果。
    pub(crate) fn responses_kind(code: &str, status: Option<u16>) -> Option<ApiErrorKind> {
        use ApiErrorKind::*;
        Some(match (code, status) {
            ("server_is_overloaded" | "policy_capacity_unavailable", None | Some(503)) => {
                Overloaded
            }
            (
                "insufficient_quota"
                | "credit_balance_exhausted"
                | "usage_not_included"
                | "api_key_spend_limit_exceeded"
                | "project_spend_limit_exceeded"
                | "organization_spend_limit_exceeded",
                None | Some(429),
            )
            | ("organization_usage_limit_exceeded" | "spend_limit_reached", Some(429)) => {
                QuotaExceeded
            }
            (
                "invalid_prompt"
                | "invalid_access_program"
                | "unsupported_access_program"
                | "access_program_not_enabled"
                | "strong_session_required",
                None,
            )
            | (
                "budget_reached"
                | "audio_too_large"
                | "audio_too_short"
                | "invalid_audio"
                | "invalid_audio_data"
                | "invalid_audio_format"
                | "missing_audio_sample_rate",
                None | Some(400),
            )
            | ("flex_unavailable", None | Some(429)) => InvalidRequest,
            ("misalignment_policy_violation" | "cyber_policy" | "bio_policy", None)
            | ("content_policy_violation", None | Some(400)) => ContentFilter,
            ("inference_hook_denied", None | Some(403)) => Permission,
            ("context_length_exceeded", None | Some(400)) => ContextLength,
            ("model_not_found", None | Some(400 | 403 | 404)) => NotFound,
            _ => return None,
        })
    }

    pub(crate) fn set_responses_advice(&mut self, advice: Option<RetryAfter>) {
        if let Some(kind) = self
            .code
            .as_deref()
            .and_then(|code| Self::responses_kind(code, self.status))
        {
            self.kind = kind;
        }
        self.retry_after = advice.as_ref().map(|a| a.delay);
        self.retry_at = advice.map(|a| a.deadline);
    }

    pub(crate) fn set_responses_event_advice(&mut self, event: &Value) {
        let advice = RetryAfter::from_headers(&event_headers(&event["error"]))
            .or_else(|| RetryAfter::from_headers(&event_headers(event)))
            .or_else(|| match self.code.as_deref() {
                Some("rate_limit_exceeded" | "slow_down") if self.status.is_none() => {
                    RetryAfter::from_rate_limit(&self.message)
                }
                _ => None,
            });
        self.set_responses_advice(advice);
    }

    pub(super) fn server_directed(&self) -> bool {
        self.status == Some(429)
            || (matches!(self.status, None | Some(503))
                && matches!(
                    self.code.as_deref(),
                    Some("server_is_overloaded" | "policy_capacity_unavailable")
                ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LlmError, ResponsesTurn, retry::ResponsesRetry};

    #[tokio::test(start_paused = true)]
    async fn retry_advice_is_not_restarted_and_absent_advice_does_not_retry_429() {
        let mut state = ResponsesRetry {
            turn: ResponsesTurn::default(),
            retries: 0,
            max_retries: 5,
        };
        let mut error = ApiError::new(Some(429), ApiErrorKind::RateLimit, "繁忙", "");
        assert!(
            state
                .next(&LlmError::Api(Box::new(error.clone())))
                .is_none()
        );
        for (headers, expected) in [
            (serde_json::json!({"retry-after":"\n5\n"}), 90),
            (serde_json::json!({"retry-after":"\t5\t"}), 5),
            (
                serde_json::json!({"Retry-After":"5", "retry-after":"30"}),
                30,
            ),
        ] {
            error.set_responses_event_advice(
                &serde_json::json!({"headers":{"retry-after":90}, "error":{"headers":headers}}),
            );
            assert_eq!(error.retry_after, Some(Duration::from_secs(expected)));
        }
        error.set_responses_event_advice(&serde_json::json!({"headers":{"retry-after":90}, "error":{"headers":{"Retry-After":"12"}}}));
        tokio::time::advance(Duration::from_secs(3)).await;
        let wait = state.next(&LlmError::Api(Box::new(error))).unwrap();
        assert_eq!(wait.delay, Duration::from_secs(9));
        assert_eq!(
            RetryAfter::parse("Wed, 21 Oct 2015 07:28:00 GMT")
                .unwrap()
                .delay,
            Duration::ZERO
        );
        assert!(RetryAfter::parse("18446744073709551615").is_none());
        assert_eq!(
            RetryAfter::from_rate_limit("Please try again in 250ms.")
                .unwrap()
                .delay,
            Duration::from_millis(250)
        );
    }
}
