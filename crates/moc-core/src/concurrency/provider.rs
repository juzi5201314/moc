//! 供应商级自适应并发调度器：AIMD 并发控制、共享 429 冷却、单探针恢复、优先级防饥饿与软 TPM 节流。
//!
//! 解决数十个并发子代理撞击上游 429 时的惊群效应与重试风暴：
//! - 并发许可只在单次 HTTP 尝试期间持有，退避睡眠绝不占槽；
//! - 任一请求遇到 429/529 即设置供应商级共享冷却并将并发上限折半（同一冷却周期只折半一次）；
//! - 冷却结束后进入单探针模式，首个探针收到健康首字节后平滑放行其余队列，防止齐射；
//! - 队列按优先级（交互 > 收尾 > 后台子代理）加老化提升排序，按需精准唤醒单个等待者。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::sync::futures::OwnedNotified;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// 软 TPM 滑动窗口长度（60 秒）。
const SOFT_TPM_WINDOW: Duration = Duration::from_secs(60);
/// 触发限流后维持软 TPM 平滑节流的观察期。
const SOFT_TPM_ACTIVE_WINDOW: Duration = Duration::from_secs(120);
/// 软 TPM 最低保护下限（避免极小窗口把正常请求过度拖慢）。
const SOFT_TPM_FLOOR: u64 = 16_000;
/// 优先级老化步长：每等待 10 秒提升一档（最多 +2 档），防止子代理永久饥饿。
const AGING_STEP_SECS: u64 = 10;
/// 进程级共享冷却硬上限（15 秒）。
///
/// 共享冷却只用于短时抑制多会话/子代理惊群，到期后进入单探针模式只放行 1 个请求验证健康；
/// 单次请求自身仍按 `RetryPolicy` 遵循更长的 `Retry-After`。必须硬封顶以防止周级配额重置
/// 或异常响应头把整条供应商链路跨会话、跨模型长期锁死，同时避免 `Instant` 加法溢出。
const MAX_SHARED_COOLDOWN: Duration = Duration::from_secs(15);

/// 等待供应商调度门禁时的阻塞原因（供日志与前端提示展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateWait {
    /// 处于共享限流冷却期，距下次单探针放行的剩余时长。
    Cooldown(Duration),
    /// 并发槽位已满或单探针在飞，排队等待空位。
    Concurrency {
        in_flight: usize,
        limit: usize,
        probing: bool,
    },
}

/// 供应商请求调度优先级；数值越高越先出队。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RequestPriority {
    /// 后台子代理。
    Subagent = 0,
    /// 多轮收尾阶段的子代理或内部辅助请求（压缩、标题）。
    Finishing = 1,
    /// 用户主会话与旁路问答。
    Interactive = 2,
}

impl RequestPriority {
    fn rank(self) -> u8 {
        self as u8
    }
}

struct Waiter {
    id: u64,
    priority: RequestPriority,
    enqueued_at: Instant,
    notify: Arc<Notify>,
}

impl Waiter {
    fn effective_priority(&self, now: Instant) -> u8 {
        let waited_secs = now.saturating_duration_since(self.enqueued_at).as_secs();
        let boost = (waited_secs / AGING_STEP_SECS).min(2) as u8;
        self.priority.rank().saturating_add(boost)
    }
}

#[derive(Default)]
struct ProviderState {
    in_flight: usize,
    /// AIMD 自适应并发上限；`None` 表示尚未触发过限流，仅受配置的 `max_concurrency` 约束。
    adaptive_limit: Option<usize>,
    /// 连续健康完成次数；达到 `effective_limit.max(2)` 时允许并发上限 +1。
    healthy_streak: usize,
    /// 共享冷却截止时刻；未到期前所有同供应商请求暂停派发。
    cooldown_until: Option<Instant>,
    /// 冷却结束后只放行 1 个探针验证上游健康，成功后再放开其余等待者。
    probing: bool,
    /// 下一个请求允许派发的最早时刻（平滑错峰）。
    pacing_until: Option<Instant>,
    /// 恢复爆发期的错峰有效截止时刻（如 `/resume` 唤醒大批子代理时主动平滑）。
    burst_pacing_until: Option<Instant>,
    /// 最近一次收到 429/529 的时刻。
    last_rate_limit_at: Option<Instant>,
    /// 60 秒滑动窗口内已放行请求的 `(派发时刻, 估算输入 token)`。
    recent_tokens: VecDeque<(Instant, u64)>,
    window_tokens: u64,
    /// 限流时依据窗口吞吐推导的软 TPM 节流阈值。
    soft_tpm_limit: Option<u64>,
    /// 最近一次是否观察到账号级配额耗尽或鉴权错误（触发 Supervisor 立即熔断升级）。
    quota_blocked: bool,
    waiters: Vec<Waiter>,
    next_waiter_id: u64,
}

impl ProviderState {
    fn effective_limit(&self, configured_limit: usize) -> usize {
        match (configured_limit, self.adaptive_limit) {
            (0, None) => usize::MAX,
            (0, Some(adaptive)) => adaptive.max(1),
            (cfg, None) => cfg,
            (cfg, Some(adaptive)) => cfg.min(adaptive.max(1)),
        }
    }

    fn purge_expired_tokens(&mut self, now: Instant) {
        while let Some(&(at, tokens)) = self.recent_tokens.front() {
            if now.saturating_duration_since(at) >= SOFT_TPM_WINDOW {
                self.recent_tokens.pop_front();
                self.window_tokens = self.window_tokens.saturating_sub(tokens);
            } else {
                break;
            }
        }
    }

    fn record_tokens(&mut self, now: Instant, tokens: u64) {
        if tokens == 0 {
            return;
        }
        self.purge_expired_tokens(now);
        self.recent_tokens.push_back((now, tokens));
        self.window_tokens = self.window_tokens.saturating_add(tokens);
    }

    /// 找出当前有效优先级最高的等待者（同优先级按入队序号 FIFO）。
    fn top_waiter_index(&self, now: Instant) -> Option<usize> {
        self.waiters
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                a.effective_priority(now)
                    .cmp(&b.effective_priority(now))
                    .then_with(|| b.id.cmp(&a.id))
            })
            .map(|(idx, _)| idx)
    }

    fn wake_top_waiter(&self, now: Instant) {
        if let Some(idx) = self.top_waiter_index(now) {
            self.waiters[idx].notify.notify_one();
        }
    }

    fn remove_waiter(&mut self, id: u64) {
        if let Some(pos) = self.waiters.iter().position(|w| w.id == id) {
            self.waiters.swap_remove(pos);
        }
    }

    fn soft_tpm_wait(&mut self, now: Instant, estimated_tokens: u64) -> Option<Instant> {
        if estimated_tokens == 0 || self.in_flight == 0 {
            return None;
        }
        let recent_limit = self
            .last_rate_limit_at
            .is_some_and(|at| now.saturating_duration_since(at) < SOFT_TPM_ACTIVE_WINDOW);
        if !recent_limit {
            return None;
        }
        let limit = self.soft_tpm_limit?;
        self.purge_expired_tokens(now);
        if self.window_tokens.saturating_add(estimated_tokens) <= limit {
            return None;
        }
        let expiry = self
            .recent_tokens
            .front()
            .map(|(at, _)| *at + SOFT_TPM_WINDOW)
            .unwrap_or_else(|| now + Duration::from_secs(1));
        Some(
            expiry
                .min(now + Duration::from_secs(1))
                .max(now + Duration::from_millis(10)),
        )
    }
}

/// 单个供应商的共享自适应调度门禁。
#[derive(Default)]
pub(crate) struct ProviderGate {
    state: Mutex<ProviderState>,
    /// 供应商恢复健康或触发配额熔断时唤醒 `AgentSupervisor`。
    health_notify: Arc<Notify>,
}

/// 等待者清理守卫：确保 `acquire` future 在任意 await 点被取消/丢弃时都能移除队列项并唤醒下一位。
struct WaiterGuard {
    gate: Arc<ProviderGate>,
    id: u64,
    armed: bool,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self.gate.state.lock();
        state.remove_waiter(self.id);
        state.wake_top_waiter(Instant::now());
    }
}

/// 已获批的单次供应商请求许可；退出作用域时自动归还并发槽位并唤醒下一个等待者。
pub(crate) struct ProviderPermit {
    gate: Arc<ProviderGate>,
    configured_limit: usize,
    pacing_cap: Duration,
    reported: bool,
}

impl ProviderGate {
    /// 非阻塞尝试申请槽位（主要用于并发单测与即时探测）。
    #[cfg(test)]
    pub(crate) fn try_acquire(self: &Arc<Self>, configured_limit: usize) -> Option<ProviderPermit> {
        let now = Instant::now();
        let mut state = self.state.lock();
        if state.cooldown_until.is_some_and(|until| until > now) || state.probing {
            return None;
        }
        let eff = state.effective_limit(configured_limit);
        if state.in_flight >= eff {
            return None;
        }
        state.in_flight += 1;
        Some(ProviderPermit {
            gate: Arc::clone(self),
            configured_limit,
            pacing_cap: Duration::from_millis(250),
            reported: false,
        })
    }

    /// 申请一次供应商请求许可（无等待回调的测试便捷入口）。
    #[cfg(test)]
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        configured_limit: usize,
        priority: RequestPriority,
        estimated_tokens: u64,
        pacing_cap: Duration,
        cancel: &CancellationToken,
    ) -> Option<ProviderPermit> {
        self.acquire_with_notice(
            configured_limit,
            priority,
            estimated_tokens,
            pacing_cap,
            cancel,
            |_| {},
        )
        .await
    }

    /// 申请一次供应商请求许可，并在因冷却或并发槽位阻塞时通过 `on_wait` 通知调用方（持锁外触发）。
    pub(crate) async fn acquire_with_notice(
        self: &Arc<Self>,
        configured_limit: usize,
        priority: RequestPriority,
        estimated_tokens: u64,
        pacing_cap: Duration,
        cancel: &CancellationToken,
        mut on_wait: impl FnMut(GateWait),
    ) -> Option<ProviderPermit> {
        if cancel.is_cancelled() {
            return None;
        }
        let notify = Arc::new(Notify::new());
        let id = {
            let mut state = self.state.lock();
            state.next_waiter_id = state.next_waiter_id.wrapping_add(1);
            let id = state.next_waiter_id;
            state.waiters.push(Waiter {
                id,
                priority,
                enqueued_at: Instant::now(),
                notify: Arc::clone(&notify),
            });
            id
        };
        let mut guard = WaiterGuard {
            gate: Arc::clone(self),
            id,
            armed: true,
        };
        let mut last_cooldown_until: Option<Instant> = None;
        let mut notified_concurrency = false;

        loop {
            if cancel.is_cancelled() {
                return None;
            }
            let notified = Arc::clone(&notify).notified_owned();
            let (sleep_until, wait_event) = {
                let mut state = self.state.lock();
                let now = Instant::now();
                let is_top = state
                    .top_waiter_index(now)
                    .is_some_and(|idx| state.waiters[idx].id == id);
                let eff_limit = state.effective_limit(configured_limit);

                if let Some(until) = state.cooldown_until {
                    if until > now {
                        let event = (last_cooldown_until != Some(until)).then(|| {
                            last_cooldown_until = Some(until);
                            GateWait::Cooldown(until.saturating_duration_since(now))
                        });
                        if is_top {
                            (Some(until), event)
                        } else {
                            // 非队首（或因优先级老化失去队首）必须唤醒当前队首接管冷却计时器，防止丢唤醒死锁。
                            state.wake_top_waiter(now);
                            (None, event)
                        }
                    } else {
                        state.cooldown_until = None;
                        state.probing = true;
                        if state.in_flight == 0 {
                            if is_top {
                                state.in_flight += 1;
                                state.remove_waiter(id);
                                state.record_tokens(now, estimated_tokens);
                                guard.armed = false;
                                return Some(ProviderPermit {
                                    gate: Arc::clone(self),
                                    configured_limit,
                                    pacing_cap,
                                    reported: false,
                                });
                            }
                            // 冷却刚结束且无在飞请求但队首已易主，立刻唤醒新队首发起单探针。
                            state.wake_top_waiter(now);
                        }
                        (None, None)
                    }
                } else if state.probing {
                    if state.in_flight == 0 {
                        if is_top {
                            state.in_flight += 1;
                            state.remove_waiter(id);
                            state.record_tokens(now, estimated_tokens);
                            guard.armed = false;
                            return Some(ProviderPermit {
                                gate: Arc::clone(self),
                                configured_limit,
                                pacing_cap,
                                reported: false,
                            });
                        }
                        state.wake_top_waiter(now);
                        (None, None)
                    } else {
                        let event = (!notified_concurrency).then(|| {
                            notified_concurrency = true;
                            GateWait::Concurrency {
                                in_flight: state.in_flight,
                                limit: 1,
                                probing: true,
                            }
                        });
                        (None, event)
                    }
                } else if state.in_flight >= eff_limit {
                    let event = (!notified_concurrency).then(|| {
                        notified_concurrency = true;
                        GateWait::Concurrency {
                            in_flight: state.in_flight,
                            limit: eff_limit,
                            probing: false,
                        }
                    });
                    (None, event)
                } else if !is_top {
                    // 不是队首但仍有空位（或即将到期的错峰/软 TPM 窗口）：交给当前队首推进，避免队列死等。
                    state.wake_top_waiter(now);
                    (None, None)
                } else if let Some(until) = state.pacing_until.filter(|&until| until > now) {
                    (Some(until), None)
                } else {
                    state.pacing_until = None;
                    if let Some(tpm_wake) = state.soft_tpm_wait(now, estimated_tokens) {
                        (Some(tpm_wake), None)
                    } else {
                        state.in_flight += 1;
                        state.remove_waiter(id);
                        state.record_tokens(now, estimated_tokens);
                        if !state.waiters.is_empty() {
                            let should_pace = !pacing_cap.is_zero()
                                && (state.adaptive_limit.is_some()
                                    || state.burst_pacing_until.is_some_and(|until| until > now));
                            if should_pace {
                                state.pacing_until = Some(now + pacing_cap);
                            }
                            state.wake_top_waiter(now);
                        }
                        guard.armed = false;
                        return Some(ProviderPermit {
                            gate: Arc::clone(self),
                            configured_limit,
                            pacing_cap,
                            reported: false,
                        });
                    }
                }
            };

            if let Some(event) = wait_event {
                on_wait(event);
            }

            match sleep_until {
                Some(deadline) => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return None,
                        _ = notified => {}
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return None,
                        _ = notified => {}
                    }
                }
            }
        }
    }

    /// 开启短时爆发平滑期（供 `/resume` 一次唤醒大批子代理时错峰启动）。
    pub(crate) fn enable_burst_pacing(&self, window: Duration) {
        let until = Instant::now() + window;
        let mut state = self.state.lock();
        state.burst_pacing_until = Some(
            state
                .burst_pacing_until
                .map_or(until, |existing| existing.max(until)),
        );
    }

    /// 供 `AgentSupervisor` 订阅供应商恢复健康或配额熔断信号。
    pub(crate) fn health_notified(&self) -> OwnedNotified {
        Arc::clone(&self.health_notify).notified_owned()
    }

    /// 最近是否观测到配额耗尽/鉴权失效（禁止继续自动探测）。
    pub(crate) fn is_quota_blocked(&self) -> bool {
        self.state.lock().quota_blocked
    }

    /// 清除配额熔断与共享限流冷却（用户显式重试/恢复时调用），并立即唤醒队首等待者。
    pub(crate) fn clear_recovery_block(&self) {
        let now = Instant::now();
        let mut state = self.state.lock();
        state.quota_blocked = false;
        state.cooldown_until = None;
        state.probing = false;
        state.pacing_until = None;
        state.wake_top_waiter(now);
    }

    /// 配置变更重载时重置退避与限流状态（保留在飞计数与等待队列），允许立即按新配置探活。
    pub(crate) fn reset_backoff(&self) {
        let now = Instant::now();
        let mut state = self.state.lock();
        state.quota_blocked = false;
        state.cooldown_until = None;
        state.probing = false;
        state.pacing_until = None;
        state.adaptive_limit = None;
        state.healthy_streak = 0;
        state.soft_tpm_limit = None;
        state.last_rate_limit_at = None;
        state.wake_top_waiter(now);
    }

    /// 当前剩余共享冷却时长。
    pub(crate) fn cooldown_remaining(&self) -> Option<Duration> {
        let now = Instant::now();
        self.state
            .lock()
            .cooldown_until
            .and_then(|until| until.checked_duration_since(now))
    }

    /// 当前建议单波恢复并发数（受 AIMD 上限与配置上限共同约束）。
    pub(crate) fn recovery_batch_size(&self, configured_limit: usize) -> usize {
        let state = self.state.lock();
        let eff = state.effective_limit(configured_limit);
        if eff == usize::MAX { 4 } else { eff.clamp(1, 8) }
    }

    /// 测试与诊断用：当前 AIMD 自适应并发上限。
    #[cfg(test)]
    pub(crate) fn adaptive_limit(&self) -> Option<usize> {
        self.state.lock().adaptive_limit
    }
}

impl ProviderPermit {
    /// 上游健康响应（收到首字节或完成流）：退出单探针、推进 AIMD 加性增并通知 Supervisor。
    pub(crate) fn report_success(&mut self) {
        if self.reported {
            return;
        }
        self.reported = true;
        let now = Instant::now();
        let mut state = self.gate.state.lock();
        state.quota_blocked = false;
        let was_probing = state.probing;
        state.probing = false;
        state.healthy_streak = state.healthy_streak.saturating_add(1);
        if let Some(limit) = state.adaptive_limit {
            let threshold = limit.max(2);
            if state.healthy_streak >= threshold {
                state.healthy_streak = 0;
                let next = limit.saturating_add(1);
                if self.configured_limit > 0 && next >= self.configured_limit {
                    state.adaptive_limit = None;
                } else {
                    state.adaptive_limit = Some(next);
                }
            }
        }
        if was_probing && !state.waiters.is_empty() {
            if !self.pacing_cap.is_zero() {
                state.pacing_until = Some(now + self.pacing_cap);
            }
            state.wake_top_waiter(now);
        }
        drop(state);
        self.gate.health_notify.notify_waiters();
    }

    /// 上游返回 429/529 限流：触发有界共享冷却并执行 AIMD 乘性减（同冷却周期只折半一次）。
    pub(crate) fn report_rate_limit(
        &mut self,
        retry_after: Option<Duration>,
        suggested_backoff: Duration,
    ) {
        if self.reported {
            return;
        }
        self.reported = true;
        let now = Instant::now();
        let delay = retry_after
            .unwrap_or(suggested_backoff)
            .max(suggested_backoff)
            .min(MAX_SHARED_COOLDOWN);
        let until = now + delay;
        let mut state = self.gate.state.lock();
        let already_cooling = state.cooldown_until.is_some_and(|existing| existing > now);
        state.cooldown_until = Some(
            state
                .cooldown_until
                .map_or(until, |existing| existing.max(until)),
        );
        state.last_rate_limit_at = Some(now);
        state.healthy_streak = 0;
        if !already_cooling {
            let observed = match (state.adaptive_limit, self.configured_limit) {
                (Some(adaptive), _) => adaptive.min(state.in_flight.max(1)),
                (None, cfg) if cfg > 0 => cfg.min(state.in_flight.max(1)),
                (None, _) => state.in_flight.max(1),
            };
            state.adaptive_limit = Some((observed / 2).max(1));
        }
        state.purge_expired_tokens(now);
        if state.window_tokens > SOFT_TPM_FLOOR {
            let candidate = (state.window_tokens / 2).max(SOFT_TPM_FLOOR);
            state.soft_tpm_limit = Some(
                state
                    .soft_tpm_limit
                    .map_or(candidate, |prev| prev.min(candidate)),
            );
        }
        state.wake_top_waiter(now);
    }

    /// 按上游 LLM 错误类型自动归类并回报限流或配额/鉴权熔断。
    pub(crate) fn report_llm_error(&mut self, error: &moc_llm::LlmError, retry: &moc_llm::RetryPolicy) {
        if error.is_rate_limit() {
            let fallback = Duration::from_secs_f64(
                retry
                    .initial_backoff_secs
                    .min(retry.max_backoff_secs)
                    .max(0.05),
            );
            self.report_rate_limit(error.retry_after(), fallback);
        } else if error.is_quota_or_auth() {
            self.report_quota_or_auth();
        }
    }

    /// 上游返回账号级配额耗尽或鉴权错误：立即置熔断位并唤醒 Supervisor 升级人工介入。
    pub(crate) fn report_quota_or_auth(&mut self) {
        if self.reported {
            return;
        }
        self.reported = true;
        self.gate.state.lock().quota_blocked = true;
        self.gate.health_notify.notify_waiters();
    }
}

impl Drop for ProviderPermit {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock();
        debug_assert!(state.in_flight > 0, "供应商并发计数不能为负");
        state.in_flight = state.in_flight.saturating_sub(1);
        state.wake_top_waiter(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aimd_halves_once_per_cooldown_and_recovers_after_healthy_streak() {
        let gate = Arc::new(ProviderGate::default());
        let cancel = CancellationToken::new();
        let cap = Duration::from_millis(1);
        let mut p1 = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();
        let mut p2 = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();
        let p3 = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();
        let p4 = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();

        // 4 个在飞请求同时收到 429：同冷却周期只折半一次（4 -> 2），不连续雪崩到 1。
        p1.report_rate_limit(Some(Duration::from_millis(15)), Duration::from_millis(5));
        p2.report_rate_limit(Some(Duration::from_millis(15)), Duration::from_millis(5));
        assert_eq!(gate.adaptive_limit(), Some(2));
        drop((p1, p2, p3, p4));

        // 冷却期内不能立即拿到许可；冷却结束后进入单探针（同时只放行 1 个）。
        assert!(gate.try_acquire(0).is_none());
        let mut probe = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();
        assert!(
            gate.try_acquire(0).is_none(),
            "单探针未确认健康前不得放行第二个请求"
        );
        probe.report_success();
        drop(probe);

        // 探针成功后恢复至 adaptive_limit = 2，再连续健康成功一次达到阈值（2）后升至 3。
        let mut next = gate
            .acquire(0, RequestPriority::Subagent, 0, cap, &cancel)
            .await
            .unwrap();
        next.report_success();
        drop(next);
        assert_eq!(gate.adaptive_limit(), Some(3));
    }

    #[tokio::test]
    async fn interactive_priority_preempts_queued_subagent() {
        let gate = Arc::new(ProviderGate::default());
        let cancel = CancellationToken::new();
        let cap = Duration::ZERO;
        let holder = gate
            .acquire(1, RequestPriority::Interactive, 0, cap, &cancel)
            .await
            .unwrap();

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let g1 = Arc::clone(&gate);
        let c1 = cancel.clone();
        let o1 = Arc::clone(&order);
        let sub = tokio::spawn(async move {
            let _p = g1
                .acquire(1, RequestPriority::Subagent, 0, cap, &c1)
                .await
                .unwrap();
            o1.lock().push("subagent");
        });
        tokio::task::yield_now().await;

        let g2 = Arc::clone(&gate);
        let c2 = cancel.clone();
        let o2 = Arc::clone(&order);
        let main = tokio::spawn(async move {
            let _p = g2
                .acquire(1, RequestPriority::Interactive, 0, cap, &c2)
                .await
                .unwrap();
            o2.lock().push("interactive");
        });
        tokio::task::yield_now().await;

        drop(holder);
        let _ = tokio::join!(sub, main);
        assert_eq!(*order.lock(), vec!["interactive", "subagent"]);
    }

    #[tokio::test]
    async fn huge_retry_after_caps_shared_cooldown_and_clears_on_recovery() {
        let gate = Arc::new(ProviderGate::default());
        let cancel = CancellationToken::new();
        let mut p = gate
            .acquire(0, RequestPriority::Interactive, 0, Duration::ZERO, &cancel)
            .await
            .unwrap();
        // 超大（甚至 Duration::MAX）Retry-After 不得溢出 panic，且共享冷却必须封顶。
        p.report_rate_limit(Some(Duration::MAX), Duration::from_secs(1));
        drop(p);

        let remaining = gate.cooldown_remaining().expect("应进入有限共享冷却");
        assert!(
            remaining <= MAX_SHARED_COOLDOWN,
            "共享冷却必须受 MAX_SHARED_COOLDOWN 封顶，实际 {remaining:?}"
        );

        let waited = Arc::new(Mutex::new(Vec::<GateWait>::new()));
        let waited_ref = Arc::clone(&waited);
        let g = Arc::clone(&gate);
        let c = cancel.clone();
        let task = tokio::spawn(async move {
            g.acquire_with_notice(
                0,
                RequestPriority::Interactive,
                0,
                Duration::ZERO,
                &c,
                |event| waited_ref.lock().push(event),
            )
            .await
        });
        tokio::task::yield_now().await;
        assert!(
            waited
                .lock()
                .iter()
                .any(|ev| matches!(ev, GateWait::Cooldown(_))),
            "阻塞在共享冷却期时必须向上游报告可观测等待事件"
        );

        // 用户显式重试/恢复必须立即解除共享冷却并唤醒等待者。
        gate.clear_recovery_block();
        let permit = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("解除冷却后必须立即放行")
            .unwrap();
        assert!(permit.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn priority_aging_handoff_never_deadlocks_during_cooldown() {
        let gate = Arc::new(ProviderGate::default());
        let cancel = CancellationToken::new();

        // 先设一次 15s 冷却，并让 Subagent 在 t=0 入队。
        let mut trigger = gate
            .acquire(0, RequestPriority::Interactive, 0, Duration::ZERO, &cancel)
            .await
            .unwrap();
        trigger.report_rate_limit(Some(Duration::from_secs(15)), Duration::from_secs(1));
        drop(trigger);

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let g1 = Arc::clone(&gate);
        let c1 = cancel.clone();
        let o1 = Arc::clone(&order);
        let sub = tokio::spawn(async move {
            let mut p = g1
                .acquire(0, RequestPriority::Subagent, 0, Duration::ZERO, &c1)
                .await
                .unwrap();
            o1.lock().push("subagent");
            p.report_success();
        });
        tokio::task::yield_now().await;

        // t=10s 续期冷却至 t=22s，再推进到 t=16s 让 Interactive 入队：
        // - t=16s 时 Subagent 等待 16s（boost=1 -> 有效优先级 1）< Interactive（2），
        //   Interactive 接管冷却定时器，随后唤醒 Subagent 让其丢弃旧定时器、仅挂在 notified 上；
        // - t=22s 定时器到期时 Subagent 等待 22s（boost=2 -> 2），Interactive 等待 6s（boost=0 -> 2），
        //   Subagent 凭更小 id 反超队首，Interactive 必须唤醒交棒而非双双死等。
        tokio::time::advance(Duration::from_secs(10)).await;
        {
            let mut state = gate.state.lock();
            state.cooldown_until = Some(Instant::now() + Duration::from_secs(12));
        }
        tokio::time::advance(Duration::from_secs(6)).await;

        let g2 = Arc::clone(&gate);
        let c2 = cancel.clone();
        let o2 = Arc::clone(&order);
        let main = tokio::spawn(async move {
            let mut p = g2
                .acquire(0, RequestPriority::Interactive, 0, Duration::ZERO, &c2)
                .await
                .unwrap();
            o2.lock().push("interactive");
            p.report_success();
        });
        tokio::task::yield_now().await;
        // 触发一次普通唤醒让非队首的 Subagent 进入纯 notified 等待，确保 t=22s 只有 Interactive 持定时器。
        {
            let state = gate.state.lock();
            for waiter in &state.waiters {
                waiter.notify.notify_one();
            }
        }
        tokio::task::yield_now().await;

        tokio::time::timeout(Duration::from_secs(30), async {
            let (r1, r2) = tokio::join!(sub, main);
            r1.unwrap();
            r2.unwrap();
        })
        .await
        .expect("优先级老化易主后不得发生冷却丢唤醒死锁");
        assert_eq!(*order.lock(), vec!["subagent", "interactive"]);
    }
}
