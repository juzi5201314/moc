//! 供应商级自适应并发调度器：AIMD 并发控制、共享 429 冷却、单探针恢复、优先级防饥饿与软 TPM 节流。
//!
//! 解决数十个并发子代理撞击上游 429 时的惊群效应与重试风暴：
//! - 并发许可只在单次 HTTP 尝试期间持有，退避睡眠绝不占槽；
//! - 供应商总额与模型额度原子申请，冷却、探测与软 TPM 按选定范围隔离；
//! - 冷却结束后进入单探针模式，首个探针收到健康首字节后平滑放行其余队列，防止齐射；
//! - 队列按优先级（交互 > 收尾 > 后台子代理）加老化提升排序，按需精准唤醒单个等待者。

use std::collections::{HashMap, VecDeque};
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
        model_limited: bool,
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

/// 隔离按真实模型 ID 划分，同一模型的不同思考等级共用窗口。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum RateScope {
    #[default]
    Provider,
    Model(Arc<str>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RateKey {
    pub provider_id: String,
    pub scope: RateScope,
}

impl crate::ResolvedModel {
    pub(crate) fn rate_key(&self) -> RateKey {
        RateKey {
            provider_id: self.provider_id.clone(),
            scope: self.rate_scope.clone(),
        }
    }

    pub(crate) fn recovery_limit(&self) -> Option<usize> {
        recovery_limit(self.max_concurrency, self.model_max_concurrency)
    }
}

#[derive(Clone, Default)]
struct Limits {
    provider: usize,
    model: Arc<str>,
    model_limit: usize,
    scope: RateScope,
    scope_limit: usize,
    probe_deadline: Option<Instant>,
}

impl From<&crate::ResolvedModel> for Limits {
    fn from(model: &crate::ResolvedModel) -> Self {
        Self::for_model(
            &model.model_id,
            model.max_concurrency,
            model.model_max_concurrency,
            &model.rate_scope,
        )
    }
}

fn recovery_limit(provider: usize, model: usize) -> Option<usize> {
    [provider, model]
        .into_iter()
        .filter(|limit| *limit != 0)
        .min()
}

impl Limits {
    fn for_model(model_id: &str, provider: usize, model_limit: usize, scope: &RateScope) -> Self {
        let (id, limit) = match scope {
            RateScope::Provider => (Arc::from(model_id), provider),
            RateScope::Model(id) => (
                Arc::clone(id),
                recovery_limit(provider, model_limit).unwrap_or(0),
            ),
        };
        Self {
            provider,
            model: id,
            model_limit,
            scope: scope.clone(),
            scope_limit: limit,
            probe_deadline: None,
        }
    }
}

#[cfg(test)]
impl Limits {
    fn provider(limit: usize) -> Self {
        Self {
            provider: limit,
            scope_limit: limit,
            ..Self::default()
        }
    }
}

struct Waiter {
    limits: Limits,
    tokens: u64,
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
struct Window {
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
    health_notify: Arc<Notify>,
}

impl Window {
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

/// 同一把锁下检查各层名额，等待局部名额时不占用全局名额。
#[derive(Default)]
struct ProviderState {
    in_flight: usize,
    models: HashMap<Arc<str>, usize>,
    windows: HashMap<RateScope, Window>,
    waiters: Vec<Waiter>,
    next_waiter_id: u64,
}

impl ProviderState {
    fn blocked(&self, limits: &Limits, now: Instant) -> Option<GateWait> {
        let window = &self.windows[&limits.scope];
        if let Some(until) = window.cooldown_until.filter(|until| *until > now) {
            return Some(GateWait::Cooldown(until - now));
        }
        let probing = window.probing || window.cooldown_until.is_some();
        let limit = if probing {
            1
        } else {
            window.effective_limit(limits.scope_limit)
        };
        let model_count = self.models.get(&limits.model).copied().unwrap_or(0);
        for (in_flight, limit, probing, model_limited) in [
            (self.in_flight, limits.provider, false, false),
            (model_count, limits.model_limit, false, true),
            (
                window.in_flight,
                limit,
                probing,
                limits.scope != RateScope::Provider,
            ),
        ] {
            if limit > 0 && in_flight >= limit {
                return Some(GateWait::Concurrency {
                    in_flight,
                    limit,
                    probing,
                    model_limited,
                });
            }
        }
        None
    }

    /// 只在可派发的请求间按优先级、老化和 FIFO 排序。无人就绪时队首负责最早的定时唤醒。
    fn next(&mut self, now: Instant) -> Option<(usize, Instant)> {
        let mut best = None;
        for (idx, waiter) in self.waiters.iter().enumerate() {
            let limits = &waiter.limits;
            let ready = match self.blocked(limits, now) {
                Some(GateWait::Concurrency { .. }) => continue,
                Some(GateWait::Cooldown(delay)) => now + delay,
                None => {
                    let window = self.windows.get_mut(&limits.scope).unwrap();
                    if window.probing || window.cooldown_until.is_some() {
                        now
                    } else {
                        window
                            .pacing_until
                            .filter(|until| *until > now)
                            .or_else(|| window.soft_tpm_wait(now, waiter.tokens))
                            .unwrap_or(now)
                    }
                }
            };
            let rank = (
                ready,
                std::cmp::Reverse(waiter.effective_priority(now)),
                waiter.id,
                idx,
            );
            if best.is_none_or(|prev| rank < prev) {
                best = Some(rank);
            }
        }
        best.map(|(ready, _, _, idx)| (idx, ready))
    }

    fn wake_top_waiter(&mut self, now: Instant) {
        if let Some((idx, _)) = self.next(now) {
            self.waiters[idx].notify.notify_one();
        }
    }

    fn remove_waiter(&mut self, id: u64) {
        if let Some(pos) = self.waiters.iter().position(|w| w.id == id) {
            self.waiters.swap_remove(pos);
        }
    }

    fn start(&mut self, limits: &Limits, now: Instant, tokens: u64, pacing_cap: Duration) {
        self.in_flight += 1;
        *self.models.entry(limits.model.clone()).or_default() += 1;
        let window = self.windows.get_mut(&limits.scope).unwrap();
        window.probing |= window.cooldown_until.take().is_some();
        window.in_flight += 1;
        window.record_tokens(now, tokens);
        window.pacing_until = (!pacing_cap.is_zero()
            && !self.waiters.is_empty()
            && (window.adaptive_limit.is_some()
                || window.burst_pacing_until.is_some_and(|until| until > now)))
        .then(|| now + pacing_cap);
        self.wake_top_waiter(now);
    }
}

/// 单个供应商的共享自适应调度门禁。
#[derive(Default)]
pub(crate) struct ProviderGate {
    state: Mutex<ProviderState>,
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
    limits: Limits,
    pacing_cap: Duration,
    reported: bool,
}

impl ProviderGate {
    /// 非阻塞尝试申请槽位（主要用于并发单测与即时探测）。
    #[cfg(test)]
    pub(crate) fn try_acquire(self: &Arc<Self>, configured_limit: usize) -> Option<ProviderPermit> {
        let now = Instant::now();
        let mut state = self.state.lock();
        let limits = Limits::provider(configured_limit);
        state.windows.entry(RateScope::Provider).or_default();
        if state.blocked(&limits, now).is_some() {
            return None;
        }
        state.start(&limits, now, 0, Duration::ZERO);
        Some(ProviderPermit {
            gate: Arc::clone(self),
            limits,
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
            Limits::provider(configured_limit),
            priority,
            estimated_tokens,
            pacing_cap,
            cancel,
            |_| {},
        )
        .await
    }

    /// 申请一次供应商请求许可，并在因冷却或并发槽位阻塞时通过 `on_wait` 通知调用方（持锁外触发）。
    pub(crate) async fn acquire_model(
        self: &Arc<Self>,
        model: &crate::ResolvedModel,
        priority: RequestPriority,
        estimated_tokens: u64,
        cancel: &CancellationToken,
        probe_deadline: Option<Instant>,
        on_wait: impl FnMut(GateWait),
    ) -> Option<ProviderPermit> {
        let pacing_cap = Duration::from_millis(250).min(Duration::from_secs_f64(
            model.llm.retry.max_backoff_secs.max(0.001),
        ));
        self.acquire_with_notice(
            Limits {
                probe_deadline,
                ..model.into()
            },
            priority,
            estimated_tokens,
            pacing_cap,
            cancel,
            on_wait,
        )
        .await
    }

    /// 辅助请求只用空闲配额，恢复探针和共享健康统计留给常规请求。
    pub(crate) fn try_decision(
        self: &Arc<Self>,
        model: &crate::ResolvedDecisionModel,
    ) -> Option<ProviderPermit> {
        let limits = Limits::for_model(
            &model.config.model,
            model.max_concurrency,
            model.model_max_concurrency,
            &model.rate_scope,
        );
        let mut state = self.state.try_lock()?;
        let now = Instant::now();
        let window = state.windows.entry(limits.scope.clone()).or_default();
        if window.quota_blocked
            || window.probing
            || window.cooldown_until.is_some()
            || window.pacing_until.is_some_and(|until| until > now)
            // 近期已触发软 TPM 节流时，把恢复窗口全部留给正常请求。
            || (window.soft_tpm_limit.is_some() && window.last_rate_limit_at.is_some_and(|at| now.saturating_duration_since(at) < SOFT_TPM_ACTIVE_WINDOW))
            || !state.waiters.is_empty()
            || state.blocked(&limits, now).is_some()
        {
            return None;
        }
        state.start(&limits, now, 0, Duration::ZERO);
        Some(ProviderPermit {
            gate: Arc::clone(self),
            limits,
            pacing_cap: Duration::ZERO,
            reported: true,
        })
    }

    pub(crate) async fn acquire_decision(
        self: &Arc<Self>,
        model: &crate::ResolvedDecisionModel,
        cancel: &CancellationToken,
    ) -> Option<ProviderPermit> {
        let limits = Limits::for_model(
            &model.config.model,
            model.max_concurrency,
            model.model_max_concurrency,
            &model.rate_scope,
        );
        let pacing_cap =
            Duration::from_secs_f64(model.config.retry.max_backoff_secs.clamp(0.001, 0.25));
        self.acquire_with_notice(
            limits,
            RequestPriority::Interactive,
            0,
            pacing_cap,
            cancel,
            |_| {},
        )
        .await
    }

    async fn acquire_with_notice(
        self: &Arc<Self>,
        limits: Limits,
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
            state.windows.entry(limits.scope.clone()).or_default();
            state.waiters.push(Waiter {
                limits: limits.clone(),
                tokens: estimated_tokens,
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
                // 出队后可能出现新的冷却或配额熔断。所有唤醒都必须重过同一个发放点。
                if let Some(until) = limits.probe_deadline
                    && (now >= until
                        || state
                            .windows
                            .get(&limits.scope)
                            .is_some_and(|window| window.quota_blocked))
                {
                    return None;
                }
                let deadline = match state.next(now) {
                    Some((idx, ready)) if state.waiters[idx].id == id => {
                        if ready <= now {
                            state.waiters.swap_remove(idx);
                            state.start(&limits, now, estimated_tokens, pacing_cap);
                            guard.armed = false;
                            return Some(ProviderPermit {
                                gate: Arc::clone(self),
                                limits,
                                pacing_cap,
                                reported: false,
                            });
                        }
                        Some(ready)
                    }
                    Some((idx, _)) => {
                        // 优先级老化或局部限流导致队首易主时，把计时责任交给新队首。
                        state.waiters[idx].notify.notify_one();
                        None
                    }
                    None => None,
                };
                let event = state.blocked(&limits, now).filter(|wait| match wait {
                    GateWait::Cooldown(delay) => {
                        let until = now + *delay;
                        last_cooldown_until.replace(until) != Some(until)
                    }
                    GateWait::Concurrency { .. } => {
                        !std::mem::replace(&mut notified_concurrency, true)
                    }
                });
                let until = match limits.probe_deadline {
                    Some(limit) => Some(deadline.map_or(limit, |t| t.min(limit))),
                    None => deadline,
                };
                (until, event)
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
    pub(crate) fn enable_burst_pacing(&self, scope: &RateScope, window: Duration) {
        let until = Instant::now() + window;
        let mut scheduler = self.state.lock();
        let state = scheduler.windows.entry(scope.clone()).or_default();
        state.burst_pacing_until = Some(
            state
                .burst_pacing_until
                .map_or(until, |existing| existing.max(until)),
        );
    }

    /// 供 `AgentSupervisor` 订阅供应商恢复健康或配额熔断信号。
    pub(crate) fn health_notified(&self, scope: &RateScope) -> OwnedNotified {
        let mut state = self.state.lock();
        let window = state.windows.entry(scope.clone()).or_default();
        Arc::clone(&window.health_notify).notified_owned()
    }

    /// 最近是否观测到配额耗尽/鉴权失效（禁止继续自动探测）。
    pub(crate) fn is_quota_blocked(&self, scope: &RateScope) -> bool {
        self.state
            .lock()
            .windows
            .get(scope)
            .is_some_and(|window| window.quota_blocked)
    }

    /// 清除配额熔断与共享限流冷却（用户显式重试/恢复时调用），并立即唤醒队首等待者。
    pub(crate) fn clear_recovery_block(&self, scope: &RateScope) {
        let now = Instant::now();
        let mut scheduler = self.state.lock();
        let Some(state) = scheduler.windows.get_mut(scope) else {
            return;
        };
        state.quota_blocked = false;
        state.cooldown_until = None;
        state.probing = false;
        state.pacing_until = None;
        scheduler.wake_top_waiter(now);
    }

    /// 配置变更重载时重置退避与限流状态（保留在飞计数与等待队列），允许立即按新配置探活。
    pub(crate) fn reset_backoff(&self) {
        let now = Instant::now();
        let mut state = self.state.lock();
        for window in state.windows.values_mut() {
            *window = Window {
                in_flight: window.in_flight,
                health_notify: Arc::clone(&window.health_notify),
                ..Window::default()
            };
        }
        state.wake_top_waiter(now);
    }

    /// 当前剩余共享冷却时长。
    pub(crate) fn cooldown_remaining(&self, scope: &RateScope) -> Option<Duration> {
        let now = Instant::now();
        self.state
            .lock()
            .windows
            .get(scope)?
            .cooldown_until
            .and_then(|until| until.checked_duration_since(now))
    }

    /// 当前建议单波恢复并发数（受 AIMD 上限与配置上限共同约束）。
    pub(crate) fn recovery_batch_size(&self, scope: &RateScope, configured_limit: usize) -> usize {
        let mut state = self.state.lock();
        let eff = state
            .windows
            .entry(scope.clone())
            .or_default()
            .effective_limit(configured_limit);
        if eff == usize::MAX {
            4
        } else {
            eff.clamp(1, 8)
        }
    }

    /// 测试与诊断用：当前 AIMD 自适应并发上限。
    #[cfg(test)]
    pub(crate) fn adaptive_limit(&self) -> Option<usize> {
        self.state
            .lock()
            .windows
            .get(&RateScope::Provider)?
            .adaptive_limit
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
        let mut scheduler = self.gate.state.lock();
        let state = scheduler.windows.get_mut(&self.limits.scope).unwrap();
        state.quota_blocked = false;
        let was_probing = state.probing;
        state.probing = false;
        state.healthy_streak = state.healthy_streak.saturating_add(1);
        if let Some(limit) = state.adaptive_limit {
            let threshold = limit.max(2);
            if state.healthy_streak >= threshold {
                state.healthy_streak = 0;
                let next = limit.saturating_add(1);
                if self.limits.scope_limit > 0 && next >= self.limits.scope_limit {
                    state.adaptive_limit = None;
                } else {
                    state.adaptive_limit = Some(next);
                }
            }
        }
        if was_probing && !self.pacing_cap.is_zero() {
            state.pacing_until = Some(now + self.pacing_cap);
        }
        let health = Arc::clone(&state.health_notify);
        scheduler.wake_top_waiter(now);
        drop(scheduler);
        health.notify_waiters();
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
        let mut scheduler = self.gate.state.lock();
        let state = scheduler.windows.get_mut(&self.limits.scope).unwrap();
        let already_cooling = state.cooldown_until.is_some_and(|existing| existing > now);
        state.cooldown_until = Some(
            state
                .cooldown_until
                .map_or(until, |existing| existing.max(until)),
        );
        state.last_rate_limit_at = Some(now);
        state.healthy_streak = 0;
        if !already_cooling {
            let observed = match (state.adaptive_limit, self.limits.scope_limit) {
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
        scheduler.wake_top_waiter(now);
    }

    /// 按上游 LLM 错误类型自动归类并回报限流或配额/鉴权熔断。
    pub(crate) fn report_llm_error(
        &mut self,
        error: &moc_llm::LlmError,
        retry: &moc_llm::RetryPolicy,
    ) {
        if let Some(api) = error.api_error() {
            self.report_api_error(api, retry);
        }
    }

    pub(crate) fn report_api_error(
        &mut self,
        error: &moc_llm::ApiError,
        retry: &moc_llm::RetryPolicy,
    ) {
        if error.is_rate_limit() {
            let fallback = Duration::from_secs_f64(
                retry
                    .initial_backoff_secs
                    .min(retry.max_backoff_secs)
                    .max(0.05),
            );
            self.report_rate_limit(error.retry_after, fallback);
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
        let mut scheduler = self.gate.state.lock();
        let state = scheduler.windows.get_mut(&self.limits.scope).unwrap();
        state.quota_blocked = true;
        let health = Arc::clone(&state.health_notify);
        for waiter in &scheduler.waiters {
            if waiter.limits.probe_deadline.is_some() && waiter.limits.scope == self.limits.scope {
                waiter.notify.notify_one();
            }
        }
        drop(scheduler);
        health.notify_waiters();
    }
}

impl Drop for ProviderPermit {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock();
        debug_assert!(state.in_flight > 0, "供应商并发计数不能为负");
        state.in_flight -= 1;
        state.windows.get_mut(&self.limits.scope).unwrap().in_flight -= 1;
        let count = state.models.get_mut(&self.limits.model).unwrap();
        *count -= 1;
        if *count == 0 {
            state.models.remove(&self.limits.model);
        }
        state.wake_top_waiter(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn optional_decision_never_queues_or_takes_a_probe() {
        let gate = Arc::new(ProviderGate::default());
        let mut model = crate::ResolvedDecisionModel {
            id: "p/rank".into(),
            config: moc_llm::decision::DecisionConfig {
                model: "rank".into(),
                ..Default::default()
            },
            max_concurrency: 1,
            model_max_concurrency: 1,
            rate_scope: RateScope::Provider,
        };
        let holder = gate.try_decision(&model).unwrap();
        assert!(gate.try_decision(&model).is_none());
        let cancel = CancellationToken::new();
        let mut queued =
            Box::pin(gate.acquire(1, RequestPriority::Interactive, 0, Duration::ZERO, &cancel));
        assert!(futures_util::poll!(&mut queued).is_pending());
        drop(holder);
        assert!(gate.try_decision(&model).is_none());
        drop(queued);
        for scope in [RateScope::Provider, RateScope::Model(Arc::from("rank"))] {
            model.rate_scope = scope.clone();
            drop(gate.try_decision(&model).unwrap());
            for deadline in [Instant::now(), Instant::now() + Duration::from_secs(10)] {
                gate.state
                    .lock()
                    .windows
                    .get_mut(&scope)
                    .unwrap()
                    .cooldown_until = Some(deadline);
                assert!(gate.try_decision(&model).is_none());
                let state = gate.state.lock();
                assert_eq!(state.windows[&scope].cooldown_until, Some(deadline));
                assert!(!state.windows[&scope].probing && state.waiters.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn queued_probe_rechecks_quota_and_deadline_without_clearing_shared_gate() {
        for quota in [true, false] {
            let gate = Arc::new(ProviderGate::default());
            let cancel = CancellationToken::new();
            let mut holder = gate
                .acquire(1, RequestPriority::Interactive, 0, Duration::ZERO, &cancel)
                .await
                .unwrap();
            let limits = Limits {
                probe_deadline: Some(Instant::now() + Duration::from_millis(100)),
                ..Limits::provider(1)
            };
            let mut probe = Box::pin(gate.acquire_with_notice(
                limits,
                RequestPriority::Subagent,
                0,
                Duration::ZERO,
                &cancel,
                |_| {},
            ));
            assert!(futures_util::poll!(&mut probe).is_pending());
            if quota {
                holder.report_quota_or_auth();
            } else {
                holder.report_rate_limit(Some(Duration::from_secs(2)), Duration::from_secs(2));
            }
            drop(holder);
            assert!(
                tokio::time::timeout(Duration::from_secs(1), probe)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(gate.is_quota_blocked(&RateScope::Provider), quota);
            if !quota {
                assert!(gate.cooldown_remaining(&RateScope::Provider).is_some());
            }
            assert!(gate.state.lock().waiters.is_empty());
        }
    }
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

        let remaining = gate
            .cooldown_remaining(&RateScope::Provider)
            .expect("应进入有限共享冷却");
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
                Limits::provider(0),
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
        gate.clear_recovery_block(&RateScope::Provider);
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
            state
                .windows
                .get_mut(&RateScope::Provider)
                .unwrap()
                .cooldown_until = Some(Instant::now() + Duration::from_secs(12));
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
