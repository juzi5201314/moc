//! 重试策略与退避计算。

use std::time::Duration;

use serde::{Deserialize, Serialize};

mod responses;
pub(crate) use responses::RetryAfter;

/// 退避下限：抖动可能把时长压到接近 0，最低保留 1ms，避免紧凑重试风暴。
const MIN_DELAY_SECS: f64 = 0.001;
/// 上游 `Retry-After` 自动等待的最低容忍上限（覆盖常规 1 分钟 RPM/TPM 窗口）。
const MIN_RETRY_AFTER_CEILING: Duration = Duration::from_secs(60);
/// 上游 `Retry-After` 自动等待的绝对硬上限（10 分钟；防止周级配额重置或异常头把请求挂死）。
const MAX_RETRY_AFTER_CEILING: Duration = Duration::from_secs(600);

/// 重试策略。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    /// 总尝试次数（含首次）。
    pub max_attempts: u32,
    /// 首次退避时长（秒）。
    pub initial_backoff_secs: f64,
    /// 单次退避上限（秒）。
    pub max_backoff_secs: f64,
    /// 是否对退避时长做全抖动（`[0, base]` 均匀取值）。
    pub jitter: bool,
}

impl Default for RetryPolicy {
    /// 默认三次尝试、0.5s 起步、20s 封顶、开启抖动。
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff_secs: 0.5,
            max_backoff_secs: 20.0,
            jitter: true,
        }
    }
}

impl RetryPolicy {
    /// 允许自动等待的上游 `Retry-After` 最大时长。
    ///
    /// 以 `max_backoff_secs` 为基准，向下不低于 60 秒（覆盖常规分钟级 RPM/TPM 限流），
    /// 向上封顶 600 秒，避免长周期配额重置或畸形响应头导致长时间卡死或时钟溢出。
    pub fn max_retry_after(&self) -> Duration {
        let configured = if self.max_backoff_secs.is_finite() && self.max_backoff_secs > 0.0 {
            Duration::try_from_secs_f64(self.max_backoff_secs).unwrap_or(MAX_RETRY_AFTER_CEILING)
        } else {
            Duration::ZERO
        };
        configured.clamp(MIN_RETRY_AFTER_CEILING, MAX_RETRY_AFTER_CEILING)
    }

    /// 第 `attempt` 次（1 基）尝试失败后的等待时长；已无重试机会或上游要求等待超过上限时返回 `None`。
    ///
    /// 退避为 `initial * 2^(attempt-1)` 并以 `max_backoff_secs` 封顶；上游给出合理
    /// `retry_after` 时取两者较大值（上游指令优先），超出 [`Self::max_retry_after`] 则快速失败。
    pub fn delay(&self, attempt: u32, retry_after: Option<Duration>) -> Option<Duration> {
        if attempt >= self.max_attempts {
            return None;
        }
        if retry_after.is_some_and(|wait| wait > self.max_retry_after()) {
            return None;
        }
        let exponent = attempt.saturating_sub(1).min(30);
        // exponent 已 clamp 到 30，`as i32` 不可能截断或溢出
        let base =
            (self.initial_backoff_secs * 2f64.powi(exponent as i32)).min(self.max_backoff_secs);
        let backoff = if self.jitter {
            base * jitter_fraction()
        } else {
            base
        };
        let backoff =
            Duration::try_from_secs_f64(backoff.max(MIN_DELAY_SECS)).unwrap_or(Duration::MAX);
        Some(backoff.max(retry_after.unwrap_or_default()))
    }
}

/// 一次逻辑生成的总尝试数。Responses 切换传输时只重置流重试计数。
#[derive(Debug, Default)]
pub struct RetryBudget {
    attempts: u32,
    responses: Option<ResponsesRetry>,
}

#[derive(Debug)]
struct ResponsesRetry {
    turn: crate::ResponsesTurn,
    retries: u32,
    max_retries: u32,
}

/// 重试计时与通知分开：静默重连同样需要撤销已经交付的预览。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryNotice {
    Countdown { attempt: u32, max: u32 },
    Silent,
    Reconnect { retry: u32, max: u32 },
    Fallback,
}

#[derive(Clone, Copy, Debug)]
pub struct RetryWait {
    pub delay: Duration,
    pub notice: RetryNotice,
}

impl RetryBudget {
    /// 记录一次新的尝试开始（供外部调度循环复用共享重试预算）。
    pub fn begin_attempt(&mut self) {
        self.attempts += 1;
    }

    /// 已发出的总请求数，含首次。
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// 主请求和独立流客户端共用这一份路由与预算，流中撤销后继续使用。
    pub fn configure_stream(&mut self, cfg: &crate::LlmConfig, turn: &crate::ResponsesTurn) {
        if !cfg.uses_websocket() {
            self.responses = None;
            return;
        }
        self.responses.get_or_insert_with(|| {
            turn.start_request();
            ResponsesRetry {
                turn: turn.clone(),
                retries: 0,
                max_retries: cfg.stream_max_retries.unwrap_or(5).min(100),
            }
        });
    }

    pub(crate) fn turn(&self) -> crate::ResponsesTurn {
        self.responses
            .as_ref()
            .map(|state| state.turn.clone())
            .unwrap_or_default()
    }

    pub fn next_delay(
        &mut self,
        policy: &RetryPolicy,
        error: crate::LlmError,
    ) -> Result<Duration, crate::LlmError> {
        self.next_retry(policy, error).map(|wait| wait.delay)
    }

    /// 只有可重试的流错误才可能切换协议；本地编码、权限和预算拒绝直接返回。
    pub fn next_retry(
        &mut self,
        policy: &RetryPolicy,
        error: crate::LlmError,
    ) -> Result<RetryWait, crate::LlmError> {
        if !error.is_retryable() {
            return Err(error);
        }
        let wait = if let Some(state) = &mut self.responses {
            state.next(&error)
        } else {
            policy
                .delay(self.attempts, error.retry_after())
                .map(|delay| RetryWait {
                    delay,
                    notice: RetryNotice::Countdown {
                        attempt: self.attempts + 1,
                        max: policy.max_attempts,
                    },
                })
        };
        wait.ok_or_else(|| {
            if self.attempts > 1 {
                crate::LlmError::RetriesExhausted {
                    attempts: self.attempts,
                    last: Box::new(error),
                }
            } else {
                error
            }
        })
    }
}

impl ResponsesRetry {
    fn next(&mut self, error: &crate::LlmError) -> Option<RetryWait> {
        let api = error.api_error();
        let advice = api.and_then(|api| {
            api.retry_at
                .map(|at| at.saturating_duration_since(tokio::time::Instant::now()))
                .or(api.retry_after)
        });
        // 没有上游给出的等待期限时，429 和明确要求服务端调度的过载不能自行重发。
        if advice.is_none() && api.is_some_and(crate::ApiError::server_directed) {
            return None;
        }
        let over_limit = matches!(error, crate::LlmError::WebsocketMessageTooLarge);
        if over_limit || self.retries >= self.max_retries {
            let delay = advice.unwrap_or_default();
            let switched = self.turn.fallback(delay);
            if !switched && !over_limit {
                return None;
            }
            self.retries = 0;
            // 并发请求可能已切换传输；超限请求仍须重发，但只通知一次。
            if switched {
                tracing::warn!(status = error.status(), "Responses WebSocket 改用 HTTP 流");
                return Some(RetryWait {
                    delay,
                    notice: RetryNotice::Fallback,
                });
            }
            return Some(RetryWait {
                delay: Duration::ZERO,
                notice: RetryNotice::Silent,
            });
        }
        self.retries += 1;
        let delay = advice.unwrap_or_else(|| {
            let base_ms = (200.0 * 2f64.powi(self.retries as i32 - 1)) as u64;
            Duration::from_millis((base_ms as f64 * (0.9 + 0.2 * jitter_fraction())) as u64)
        });
        let first_ws_retry = self.retries == 1 && self.turn.websocket_active();
        let notice =
            if first_ws_retry && !report_first_ws_retry(error, advice, cfg!(debug_assertions)) {
                RetryNotice::Silent
            } else {
                RetryNotice::Reconnect {
                    retry: self.retries,
                    max: self.max_retries,
                }
            };
        tracing::warn!(
            retry = self.retries,
            max = self.max_retries,
            ?delay,
            status = error.status(),
            error = %error.retry_summary(),
            "重连 Responses 流"
        );
        Some(RetryWait { delay, notice })
    }
}

fn report_first_ws_retry(error: &crate::LlmError, advice: Option<Duration>, debug: bool) -> bool {
    debug
        || (advice.is_some_and(|wait| wait >= Duration::from_secs(10))
            && error.api_error().is_some_and(|api| {
                api.status == Some(429) || api.code.as_deref() == Some("server_is_overloaded")
            }))
}

/// 全抖动比例，取自系统时钟的亚秒部分：这里只需把重试风暴打散，
/// 不需要密码学随机数，也就不引入随机数依赖。
fn jitter_fraction() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    f64::from(nanos) / 1e9
}

/// 解析 `retry-after` 头：仅接受整数秒，其余取值（HTTP 日期、小数）返回 `None`。
pub(crate) fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let seconds = value?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds))
}

/// 从限流响应头提取回退等待时长，覆盖 `retry-after-ms`、小数 `retry-after`、
/// OpenAI 风格 `x-ratelimit-reset-*` 时长与 Anthropic RFC3339 时间戳。
pub(crate) fn parse_ratelimit_reset(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };
    if let Some(ms) = header("retry-after-ms").and_then(|v| v.parse::<u64>().ok()) {
        return Some(Duration::from_millis(ms));
    }
    if let Some(secs) = header("retry-after").and_then(parse_positive_secs_f64) {
        return Some(secs);
    }
    let mut best: Option<Duration> = None;
    for name in ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"] {
        if let Some(delay) = header(name).and_then(parse_duration_expr) {
            best = Some(best.map_or(delay, |prev| prev.max(delay)));
        }
    }
    for name in [
        "anthropic-ratelimit-requests-reset",
        "anthropic-ratelimit-tokens-reset",
        "anthropic-ratelimit-input-tokens-reset",
        "anthropic-ratelimit-output-tokens-reset",
    ] {
        if let Some(delay) = header(name).and_then(parse_rfc3339_remaining) {
            best = Some(best.map_or(delay, |prev| prev.max(delay)));
        }
    }
    best
}

fn parse_positive_secs_f64(raw: &str) -> Option<Duration> {
    let secs: f64 = raw.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 || secs > 86_400.0 * 7.0 {
        return None;
    }
    Duration::try_from_secs_f64(secs).ok()
}

/// 解析 Go/OpenAI 时长表达式，例如 `500ms`、`12s`、`1m30s`、`2m5.5s`、`1h2m`。
fn parse_duration_expr(raw: &str) -> Option<Duration> {
    if raw.is_empty() {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut index = 0;
    let mut total_secs = 0.0f64;
    let mut matched = false;
    while index < bytes.len() {
        let num_start = index;
        while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
            index += 1;
        }
        if index == num_start {
            return None;
        }
        let value: f64 = raw[num_start..index].parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let factor = match &raw[unit_start..index] {
            "ms" => 0.001,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        total_secs += value * factor;
        matched = true;
    }
    if !matched || !total_secs.is_finite() || total_secs > 86_400.0 * 7.0 {
        return None;
    }
    Duration::try_from_secs_f64(total_secs).ok()
}

/// 解析简化 RFC3339 UTC 时间戳（`YYYY-MM-DDTHH:MM:SS[.fff]Z`）距当前的剩余时长。
fn parse_rfc3339_remaining(raw: &str) -> Option<Duration> {
    let s = raw.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_whole = time.split('.').next()?;
    let mut tp = time_whole.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let min: u64 = tp.next()?.parse().ok()?;
    let sec: u64 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || hour >= 24 || min >= 60 || sec >= 60 {
        return None;
    }
    // Howard Hinnant 公历转 UNIX 天数（零外部依赖）。
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let target_secs = u64::try_from(days.checked_mul(86_400)?).ok()? + hour * 3600 + min * 60 + sec;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let diff = target_secs.saturating_sub(now_secs);
    (diff <= 86_400 * 7).then(|| Duration::from_secs(diff))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_ws_retry_only_reports_debug_or_long_server_directed_overload() {
        use crate::{ApiError, ApiErrorKind, LlmError};
        let disconnect = LlmError::Stream("断流".into());
        assert!(!report_first_ws_retry(&disconnect, None, false));
        assert!(report_first_ws_retry(&disconnect, None, true));
        for (status, code, visible) in [
            (Some(429), None, true),
            (None, Some("server_is_overloaded"), true),
            (None, Some("rate_limit_exceeded"), false),
            (Some(500), None, false),
        ] {
            for secs in [9, 10] {
                let mut api = ApiError::new(status, ApiErrorKind::Unknown, "繁忙", "");
                api.code = code.map(str::to_owned);
                assert_eq!(
                    report_first_ws_retry(
                        &LlmError::Api(Box::new(api)),
                        Some(Duration::from_secs(secs)),
                        false
                    ),
                    secs == 10 && visible
                );
            }
        }
    }

    fn policy(initial: f64, max: f64, attempts: u32) -> RetryPolicy {
        RetryPolicy {
            max_attempts: attempts,
            initial_backoff_secs: initial,
            max_backoff_secs: max,
            jitter: false,
        }
    }

    /// `delay(attempt, retry_after)`：指数退避并在 max 封顶；`retry_after` 更大时优先；
    /// 0 退避钳制到 1ms；越过 max_attempts 后不再等待。
    #[test]
    fn delay_table() {
        let exp = policy(0.5, 20.0, 8);
        let expected_ms = [500u64, 1000, 2000, 4000, 8000, 16000, 20000];
        for (index, expected) in expected_ms.iter().enumerate() {
            let attempt = index as u32 + 1;
            assert_eq!(
                exp.delay(attempt, None),
                Some(Duration::from_millis(*expected)),
                "attempt {attempt} 应指数翻倍并在 max 封顶"
            );
        }
        assert_eq!(exp.delay(8, None), None);
        assert_eq!(exp.delay(9, None), None);

        // retry_after 更大时优先；更小时按退避（第 2 次尝试为 0.5s 翻倍后的 1s）。
        let retry = policy(0.5, 20.0, 3);
        assert_eq!(
            retry.delay(1, Some(Duration::from_secs(7))),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            retry.delay(2, Some(Duration::from_secs(0))),
            Some(Duration::from_secs(1))
        );

        let zero = policy(0.0, 20.0, 3);
        assert_eq!(zero.delay(1, None), Some(Duration::from_millis(1)));
        assert_eq!(
            zero.delay(1, Some(Duration::from_secs(0))),
            Some(Duration::from_millis(1))
        );
    }

    #[test]
    fn jitter_stays_within_zero_to_base_and_respects_retry_after() {
        let policy = RetryPolicy {
            jitter: true,
            ..policy(0.5, 20.0, 3)
        };
        for _ in 0..64 {
            let delay = policy.delay(1, None).unwrap();
            assert!(delay >= Duration::from_millis(1), "{delay:?}");
            assert!(delay <= Duration::from_millis(500), "{delay:?}");
        }
        for _ in 0..64 {
            let delay = policy.delay(2, Some(Duration::from_secs(5))).unwrap();
            assert!(delay >= Duration::from_secs(5), "{delay:?}");
        }
    }

    #[test]
    fn excessive_retry_after_fails_fast_without_panicking() {
        let huge = parse_retry_after(Some("18446744073709551615")).unwrap();
        assert_eq!(policy(0.5, 20.0, 3).delay(1, Some(huge)), None);
        assert_eq!(
            policy(0.5, 300.0, 10).delay(1, Some(Duration::from_secs(383_794))),
            None,
            "超过退避上限的周级 Retry-After 应立即停止重试"
        );
        // 常规分钟级 RPM 限流在最小 60s 保底上限内仍受尊重，超过上限则快速失败。
        assert_eq!(
            policy(0.5, 10.0, 3).delay(1, Some(Duration::from_secs(45))),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            policy(0.5, 10.0, 3).delay(1, Some(Duration::from_secs(61))),
            None
        );
        // 即使配置超大 max_backoff_secs，Retry-After 仍受绝对硬上限约束。
        assert_eq!(
            policy(0.5, 9999.0, 3).delay(1, Some(Duration::from_secs(601))),
            None
        );
    }

    #[test]
    fn retry_after_parses_integer_seconds_only() {
        assert_eq!(parse_retry_after(Some("0")), Some(Duration::from_secs(0)));
        assert_eq!(
            parse_retry_after(Some(" 12 ")),
            Some(Duration::from_secs(12))
        );
        assert_eq!(parse_retry_after(Some("1.5")), None);
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(parse_retry_after(Some("-1")), None);
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn default_policy_matches_documented_values() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_attempts, 3);
        assert_eq!(policy.initial_backoff_secs, 0.5);
        assert_eq!(policy.max_backoff_secs, 20.0);
        assert!(policy.jitter);
    }
}
