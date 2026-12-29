//! 子代理自动恢复监督器：在 `moc-core` 运行时内部消化上游 429 与瞬态故障，严格隔离父模型上下文。
//!
//! 当子代理在单次请求预算耗尽后因瞬态上游错误进入 `Suspended` 且未处于休眠/取消流程时，
//! 监督器按限流范围的 FIFO 队列托管恢复：
//! - 每次退避窗口仅放行 1 个探针子代理验证上游是否恢复，避免惊群重试；
//! - 同范围请求成功触发 [`ProviderGate::health_notified`] 后，立即按当前有效并发额度分批放行队列；
//! - 超过自动恢复窗口（默认 15 分钟）或收到配额耗尽/鉴权失效信号时，立即熔断并升级为人工可介入挂起。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use moc_protocol::methods::{AgentStatus, SessionUpdate, SuspendReasonKind};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::concurrency::RateKey;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::entries::EntryPayload;
use crate::session::store::now_ms;

/// 生产默认探测退避阶梯（秒）：15s → 30s → 60s → 120s → 300s。
const PROBE_BACKOFF_SECS: [u64; 5] = [15, 30, 60, 120, 300];

/// 将一个瞬态挂起的子代理交由监督器托管所需的上下文。
#[derive(Debug, Clone)]
pub(crate) struct EnqueueRecovery {
    pub operation_id: String,
    pub agent_id: String,
    pub parent_id: String,
    pub rate_key: RateKey,
    pub capabilities: ClientCapabilitySnapshot,
    pub suspend_reason: SuspendReasonKind,
    pub detail: Option<String>,
    pub retry_after: Option<Duration>,
    pub max_backoff_secs: f64,
    pub max_concurrency: Option<usize>,
    pub auto_resume_window_secs: u64,
}

#[derive(Debug, Clone)]
struct QueuedRecovery {
    operation_id: String,
    not_before: Instant,
    agent_id: String,
    parent_id: String,
    capabilities: ClientCapabilitySnapshot,
    suspend_reason: SuspendReasonKind,
    detail: Option<String>,
    deadline: Instant,
    max_backoff_secs: f64,
    max_concurrency: Option<usize>,
}

#[derive(Default)]
struct ProviderRecoveryQueue {
    /// 新任务可能带来更早的安全阀。唤醒只重新估算，不能当成供应商健康信号。
    changed: Arc<tokio::sync::Notify>,
    items: VecDeque<QueuedRecovery>,
    worker_active: bool,
    next_probe_at: Option<Instant>,
    backoff_step: u32,
}

#[derive(Default)]
struct SupervisorState {
    queues: HashMap<RateKey, ProviderRecoveryQueue>,
    /// 每个子代理当前恢复周期的统一截止时间：探针失败重新入队时保持原截止点，不无限续期。
    episodes: HashMap<String, Instant>,
    owners: HashMap<String, String>,
}

/// 进程级子代理自动恢复监督器，挂载在 [`CoreInner`] 上。
#[derive(Default)]
pub(crate) struct AgentSupervisor {
    state: Mutex<SupervisorState>,
}

impl AgentSupervisor {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 尝试把挂起子代理加入对应供应商的自动恢复队列。
    ///
    /// 返回 `Some(retry_at_ms)` 表示已被监督器托管（父模型不应感知 `Suspended`）；
    /// 返回 `None` 表示已触发安全阀（超过恢复窗口、配置禁用或供应商配额/鉴权熔断），调用方应立即升级为人工挂起。
    pub(crate) fn maybe_enqueue(
        self: &Arc<Self>,
        inner: &Arc<CoreInner>,
        request: EnqueueRecovery,
    ) -> Option<u64> {
        if request.auto_resume_window_secs == 0
            || inner.shutdown.is_cancelled()
            || inner.is_hibernating(&request.agent_id)
        {
            return None;
        }
        let gate = inner.provider_gate(&request.rate_key.provider_id);
        if gate.is_quota_blocked(&request.rate_key.scope) {
            self.clear_episode(&request.agent_id);
            return None;
        }

        let now = Instant::now();
        let cooldown = gate
            .cooldown_remaining(&request.rate_key.scope)
            .unwrap_or(Duration::ZERO);
        let mut spawn_worker = None;
        let retry_at_ms = {
            let mut state = self.state.lock();
            let deadline = match state.episodes.get(&request.agent_id).copied() {
                Some(existing) if now >= existing => {
                    state.episodes.remove(&request.agent_id);
                    return None;
                }
                Some(existing) => existing,
                None => {
                    let created = now + Duration::from_secs(request.auto_resume_window_secs);
                    state.episodes.insert(request.agent_id.clone(), created);
                    created
                }
            };
            let remaining_window = deadline.saturating_duration_since(now);
            // 上游明确要求的等待时长已不小于整个剩余恢复窗口时，静默等待无意义，立即升级人工介入。
            if request.retry_after.is_some_and(|ra| ra >= remaining_window) {
                state.episodes.remove(&request.agent_id);
                return None;
            }
            state
                .owners
                .insert(request.agent_id.clone(), request.operation_id.clone());
            let queue = state.queues.entry(request.rate_key.clone()).or_default();
            // 去重：同一子代理不会在队列里重复占位。
            queue
                .items
                .retain(|existing| existing.agent_id != request.agent_id);
            let delay = probe_delay(
                queue.backoff_step,
                request.max_backoff_secs,
                request.retry_after,
                cooldown,
            );
            let candidate_probe = now
                .checked_add(delay)
                .map_or(deadline, |at| at.min(deadline));
            let floor = now
                .checked_add(request.retry_after.unwrap_or(Duration::ZERO).max(cooldown))
                .map_or(deadline, |at| at.min(deadline));
            let next_probe = match queue.next_probe_at {
                Some(existing) if existing > now => existing.max(floor),
                _ => candidate_probe,
            }
            .min(deadline);
            queue.next_probe_at = Some(next_probe);
            queue.items.push_back(QueuedRecovery {
                operation_id: request.operation_id,
                not_before: now,
                agent_id: request.agent_id,
                parent_id: request.parent_id,
                capabilities: request.capabilities,
                suspend_reason: request.suspend_reason,
                detail: request.detail,
                deadline,
                max_backoff_secs: request.max_backoff_secs,
                max_concurrency: request.max_concurrency,
            });
            if !queue.worker_active {
                queue.worker_active = true;
                spawn_worker = Some(request.rate_key);
            } else {
                queue.changed.notify_one();
            }
            let delta_ms = next_probe
                .saturating_duration_since(now)
                .as_millis()
                .min(u64::MAX as u128) as u64;
            now_ms().saturating_add(delta_ms)
        };

        if let Some(key) = spawn_worker {
            let supervisor = Arc::clone(self);
            let task_inner = Arc::clone(inner);
            moc_shared::task::spawn(async move {
                supervisor.run_provider_worker(task_inner, key).await;
            });
        }
        Some(retry_at_ms)
    }

    /// 清除单个子代理的恢复周期截止点（在完成、停止、失败或手动重试时调用）。
    pub(crate) fn clear_episode(&self, agent_id: &str) {
        self.remove(agent_id);
    }

    pub(crate) fn owns(&self, id: &str, operation: &str) -> bool {
        self.state
            .lock()
            .owners
            .get(id)
            .is_some_and(|owner| owner == operation)
    }

    /// 从自动恢复队列移除指定子代理并清空其恢复周期；返回是否原本在队列中。
    pub(crate) fn remove(&self, agent_id: &str) -> bool {
        let mut state = self.state.lock();
        state.episodes.remove(agent_id);
        state.owners.remove(agent_id);
        let mut removed = false;
        for queue in state.queues.values_mut() {
            let before = queue.items.len();
            queue.items.retain(|item| item.agent_id != agent_id);
            if queue.items.len() != before {
                removed = true;
                queue.changed.notify_one();
            }
        }
        removed
    }

    /// 进程停机休眠时清空全部自动恢复队列。
    pub(crate) fn clear_all(&self) {
        let mut state = self.state.lock();
        state.episodes.clear();
        state.owners.clear();
        for queue in state.queues.values_mut() {
            queue.items.clear();
            queue.changed.notify_one();
        }
    }

    async fn run_provider_worker(self: Arc<Self>, inner: Arc<CoreInner>, key: RateKey) {
        let gate = inner.provider_gate(&key.provider_id);
        loop {
            if inner.shutdown.is_cancelled() || inner.hibernating.load(Ordering::Acquire) {
                self.finish_worker(&key);
                return;
            }

            let health = gate.health_notified(&key.scope);
            let now = Instant::now();
            let quota_blocked = gate.is_quota_blocked(&key.scope);
            let cooldown = gate
                .cooldown_remaining(&key.scope)
                .unwrap_or(Duration::ZERO);

            let (to_escalate, sleep_until, changed) = {
                let mut state = self.state.lock();
                let Some(queue) = state.queues.get_mut(&key) else {
                    return;
                };
                if queue.items.is_empty() {
                    queue.worker_active = false;
                    queue.next_probe_at = None;
                    queue.backoff_step = 0;
                    return;
                }
                let mut escalated = Vec::new();
                let mut remaining = VecDeque::with_capacity(queue.items.len());
                while let Some(item) = queue.items.pop_front() {
                    if (quota_blocked || now >= item.deadline) && now >= item.not_before {
                        escalated.push(item);
                    } else {
                        remaining.push_back(item);
                    }
                }
                queue.items = remaining;
                let sleep_until = if queue.items.is_empty() {
                    queue.next_probe_at = None;
                    queue.backoff_step = 0;
                    None
                } else {
                    let earliest_deadline = queue
                        .items
                        .iter()
                        .map(|item| item.deadline.max(item.not_before))
                        .min()
                        .unwrap_or(now);
                    let cooldown_at = now
                        .checked_add(cooldown)
                        .map_or(earliest_deadline, |at| at.min(earliest_deadline));
                    let available = queue
                        .items
                        .iter()
                        .map(|item| item.not_before)
                        .min()
                        .unwrap_or(now);
                    let target = if quota_blocked {
                        available
                    } else {
                        queue
                            .next_probe_at
                            .unwrap_or(now)
                            .max(cooldown_at)
                            .max(available)
                            .min(earliest_deadline)
                    };
                    queue.next_probe_at = Some(target);
                    Some(target)
                };
                (escalated, sleep_until, Arc::clone(&queue.changed))
            };

            if !to_escalate.is_empty() {
                for item in to_escalate {
                    self.attempt(&inner, &key, item, true).await;
                }
                continue;
            }
            let Some(sleep_until) = sleep_until else {
                continue;
            };

            let woke_by_health = tokio::select! {
                biased;
                _ = inner.shutdown.cancelled() => {
                    self.finish_worker(&key);
                    return;
                }
                _ = changed.notified() => continue,
                _ = health => true,
                _ = tokio::time::sleep_until(sleep_until) => false,
            };

            if inner.shutdown.is_cancelled() || inner.hibernating.load(Ordering::Acquire) {
                self.finish_worker(&key);
                return;
            }

            if gate.is_quota_blocked(&key.scope) {
                continue;
            }

            // 选取本轮要唤醒的子代理：健康信号按有效并发放行一批，定时器仅放行 1 个探针。
            let (batch, remaining_updates) = {
                let mut state = self.state.lock();
                let Some(queue) = state.queues.get_mut(&key) else {
                    return;
                };
                if queue.items.is_empty() {
                    queue.worker_active = false;
                    queue.next_probe_at = None;
                    queue.backoff_step = 0;
                    return;
                }
                let now = Instant::now();
                let batch_size = if woke_by_health {
                    queue.backoff_step = 0;
                    let configured = queue
                        .items
                        .front()
                        .and_then(|item| item.max_concurrency)
                        .unwrap_or(0);
                    gate.recovery_batch_size(&key.scope, configured)
                } else {
                    queue.backoff_step = queue.backoff_step.saturating_add(1);
                    1
                };
                let mut batch = Vec::with_capacity(batch_size.min(queue.items.len()));
                for _ in 0..queue.items.len() {
                    if batch.len() >= batch_size {
                        break;
                    }
                    let Some(item) = queue.items.pop_front() else {
                        break;
                    };
                    if item.not_before > now {
                        queue.items.push_back(item);
                        continue;
                    }
                    if now >= item.deadline {
                        // 留待下轮顶部统一升级，避免在锁内异步写入。
                        queue.items.push_front(item);
                        break;
                    }
                    batch.push(item);
                }
                let updates = if let Some(front) = queue.items.front() {
                    let next_delay = if woke_by_health {
                        // 放行一批后若还有剩余，短节拍再跟进下一批。
                        let cap = Duration::from_secs_f64(front.max_backoff_secs.max(0.01));
                        Duration::from_millis(400).min(cap)
                    } else {
                        probe_delay(
                            queue.backoff_step,
                            front.max_backoff_secs,
                            None,
                            gate.cooldown_remaining(&key.scope)
                                .unwrap_or(Duration::ZERO),
                        )
                    };
                    let earliest = queue
                        .items
                        .iter()
                        .map(|item| item.deadline.max(item.not_before))
                        .min()
                        .unwrap_or(now);
                    let next_at = now
                        .checked_add(next_delay)
                        .map_or(earliest, |at| at.min(earliest));
                    queue.next_probe_at = Some(next_at);
                    let retry_at_ms = now_ms().saturating_add(
                        next_at
                            .saturating_duration_since(now)
                            .as_millis()
                            .min(u64::MAX as u128) as u64,
                    );
                    queue
                        .items
                        .iter()
                        .map(|item| {
                            (
                                item.agent_id.clone(),
                                item.operation_id.clone(),
                                item.parent_id.clone(),
                                item.suspend_reason,
                                retry_at_ms,
                            )
                        })
                        .collect::<Vec<_>>()
                } else {
                    queue.next_probe_at = None;
                    Vec::new()
                };
                (batch, updates)
            };

            if batch.len() > 1 {
                gate.enable_burst_pacing(&key.scope, Duration::from_secs(5));
            }
            for item in batch {
                self.attempt(&inner, &key, item, false).await;
            }
            // 向前端刷新队列中剩余子代理的最新倒计时，不惊动父模型。
            for (agent_id, operation_id, parent_id, suspend_reason, retry_at_ms) in
                remaining_updates
            {
                let last_message = {
                    let mut registry = inner.agents.lock().await;
                    let Some(runtime) = registry.items.get_mut(&agent_id) else {
                        continue;
                    };
                    if runtime.operation_id != operation_id
                        || runtime.info.status != AgentStatus::Suspended
                        || !runtime.info.auto_recovering
                    {
                        continue;
                    }
                    runtime.info.retry_at_ms = Some(retry_at_ms);
                    runtime.info.last_message.clone()
                };
                inner.publish_session_update(
                    &parent_id,
                    None,
                    SessionUpdate::AgentStatusChanged {
                        agent_id,
                        status: AgentStatus::Suspended,
                        last_message,
                        suspend_reason: Some(suspend_reason),
                        auto_recovering: true,
                        retry_at_ms: Some(retry_at_ms),
                    },
                );
            }
        }
    }

    /// 出队只转移尝试权。旧操作失效后绝不能写回新一轮的状态或移走它的恢复周期。
    async fn attempt(
        &self,
        inner: &Arc<CoreInner>,
        key: &RateKey,
        mut item: QueuedRecovery,
        expired: bool,
    ) {
        let outcome = wake_recovered_agent(inner, &item, expired).await;
        let outcome = match outcome {
            WakeOutcome::Escalate => {
                escalate_agent(
                    inner,
                    &item,
                    inner
                        .provider_gate(&key.provider_id)
                        .is_quota_blocked(&key.scope),
                )
                .await
            }
            other => other,
        };
        if outcome == WakeOutcome::Started {
            return;
        }
        let mut registry = inner.agents.lock().await;
        let mut state = self.state.lock();
        if state.owners.get(&item.agent_id) != Some(&item.operation_id) {
            return;
        }
        let mut runtime = registry
            .items
            .get_mut(&item.agent_id)
            .filter(|r| r.operation_id == item.operation_id);
        if outcome == WakeOutcome::Busy
            && let Some(runtime) = runtime.as_deref_mut()
            && (runtime.info.auto_recovering || super::live(runtime.info.status))
        {
            let delay = Duration::from_millis(100);
            item.not_before = Instant::now() + delay;
            let queue = state.queues.get_mut(key).expect("尝试期间保留供应商队列");
            queue.items.retain(|other| other.agent_id != item.agent_id);
            let next = queue
                .next_probe_at
                .map_or(item.not_before, |at| at.min(item.not_before));
            queue.next_probe_at = Some(next);
            let retry_at_ms = now_ms().saturating_add(delay.as_millis() as u64);
            runtime.info.retry_at_ms = Some(retry_at_ms);
            inner.publish_session_update(
                &item.parent_id,
                None,
                SessionUpdate::AgentStatusChanged {
                    agent_id: item.agent_id.clone(),
                    status: AgentStatus::Suspended,
                    last_message: runtime.info.last_message.clone(),
                    suspend_reason: Some(item.suspend_reason),
                    auto_recovering: true,
                    retry_at_ms: Some(retry_at_ms),
                },
            );
            queue.items.push_back(item);
        } else {
            state.owners.remove(&item.agent_id);
            state.episodes.remove(&item.agent_id);
            if let Some(runtime) = runtime
                && runtime.info.auto_recovering
            {
                runtime.info.auto_recovering = false;
                runtime.info.retry_at_ms = None;
                runtime.notify.notify_waiters();
            }
        }
    }
    fn finish_worker(&self, key: &RateKey) {
        let mut state = self.state.lock();
        if let Some(queue) = state.queues.get_mut(key) {
            queue.worker_active = false;
            queue.next_probe_at = None;
        }
    }
}

fn probe_delay(
    step: u32,
    max_backoff_secs: f64,
    retry_after: Option<Duration>,
    cooldown: Duration,
) -> Duration {
    let idx = (step as usize).min(PROBE_BACKOFF_SECS.len() - 1);
    let base = if max_backoff_secs >= PROBE_BACKOFF_SECS[0] as f64 {
        Duration::from_secs(PROBE_BACKOFF_SECS[idx])
    } else {
        // 测试或低退避配置下按 max_backoff_secs 等比缩放，保持可测且快速。
        let mult = (1u64 << idx) as f64;
        Duration::from_secs_f64((max_backoff_secs.max(0.01) * mult).clamp(0.02, 15.0))
    };
    base.max(retry_after.unwrap_or(Duration::ZERO))
        .max(cooldown)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeOutcome {
    Started,
    Busy,
    Stale,
    Escalate,
}

async fn still_owned(inner: &CoreInner, item: &QueuedRecovery) -> bool {
    let registry = inner.agents.lock().await;
    inner.supervisor.owns(&item.agent_id, &item.operation_id)
        && registry.items.get(&item.agent_id).is_some_and(|runtime| {
            runtime.operation_id == item.operation_id
                && runtime.info.status == AgentStatus::Suspended
                && runtime.info.auto_recovering
                && !runtime.retired
                && !runtime.user_cancelled
        })
}

pub(crate) fn classify_launch(error: crate::CoreError) -> WakeOutcome {
    match error {
        crate::CoreError::SessionBusy => WakeOutcome::Busy,
        crate::CoreError::Cancelled | crate::CoreError::ArchivedActor => WakeOutcome::Stale,
        error => {
            tracing::warn!(%error, "子代理自动唤醒失败");
            WakeOutcome::Escalate
        }
    }
}

async fn wake_recovered_agent(
    inner: &Arc<CoreInner>,
    item: &QueuedRecovery,
    expired: bool,
) -> WakeOutcome {
    use WakeOutcome::*;
    if inner.shutdown.is_cancelled() || !inner.supervisor.owns(&item.agent_id, &item.operation_id) {
        return Stale;
    }
    if inner.is_hibernating(&item.agent_id)
        || inner
            .runtime(&item.agent_id)
            .await
            .agent_finishing
            .load(Ordering::Acquire)
    {
        return Busy;
    }
    if !still_owned(inner, item).await {
        return Stale;
    }
    if expired || Instant::now() >= item.deadline {
        return Escalate;
    }
    let Ok(record) = inner.sessions.get(&item.agent_id).await else {
        return Escalate;
    };
    if record.retired_actor()
        || inner
            .sessions
            .orphan_marks(&item.parent_id)
            .await
            .contains(&item.agent_id)
    {
        return Stale;
    }
    let recovery = crate::service::operation::Recovery::Probe {
        owner: item.operation_id.clone(),
        deadline: item.deadline,
    };
    if record.state.lock().await.swarm_member().is_some() {
        return crate::swarm::supervisor_wake(inner, &item.parent_id, &item.agent_id, recovery)
            .await
            .unwrap_or_else(classify_launch);
    }
    let Ok(lock) = record.try_prompt_lock() else {
        return Busy;
    };
    if !still_owned(inner, item).await {
        return Stale;
    }
    let session = record.state.lock().await.session_info();
    match super::lifecycle::retry_wakeup(
        inner.clone(),
        item.capabilities.clone(),
        item.parent_id.clone(),
        &session,
        lock,
        false,
        recovery,
    )
    .await
    {
        Ok(()) => Started,
        Err(error) => classify_launch(error),
    }
}

async fn escalate_agent(
    inner: &Arc<CoreInner>,
    item: &QueuedRecovery,
    quota_blocked: bool,
) -> WakeOutcome {
    let Ok(record) = inner.sessions.get(&item.agent_id).await else {
        return WakeOutcome::Stale;
    };
    let Ok(_lock) = record.try_prompt_lock() else {
        return WakeOutcome::Busy;
    };
    if inner.is_hibernating(&item.agent_id) {
        return WakeOutcome::Busy;
    }
    if !still_owned(inner, item).await {
        return WakeOutcome::Stale;
    }
    let detail = if quota_blocked {
        Some(
            item.detail
                .clone()
                .unwrap_or_else(|| "upstream quota or authentication error".to_owned()),
        )
    } else {
        Some(
            item.detail
                .clone()
                .unwrap_or_else(|| "automatic recovery window exceeded".to_owned()),
        )
    };
    if let Err(error) = inner
        .sessions
        .append(
            &item.agent_id,
            EntryPayload::SessionSuspend {
                reason: SuspendReasonKind::Escalated,
                detail: detail.clone(),
                terminated_jobs: Vec::new(),
            },
        )
        .await
    {
        tracing::warn!(agent_id = %item.agent_id, %error, "持久化自动恢复升级状态失败");
    }

    let (notify, last_message) = {
        let mut registry = inner.agents.lock().await;
        let Some(runtime) = registry.items.get_mut(&item.agent_id) else {
            return WakeOutcome::Stale;
        };
        if runtime.operation_id != item.operation_id
            || runtime.info.status != AgentStatus::Suspended
            || !runtime.info.auto_recovering
        {
            return WakeOutcome::Stale;
        }
        runtime.info.auto_recovering = false;
        runtime.info.retry_at_ms = None;
        runtime.info.suspend_reason = Some(SuspendReasonKind::Escalated);
        runtime.info.updated_at_ms = now_ms();
        (
            Arc::clone(&runtime.notify),
            runtime.info.last_message.clone(),
        )
    };
    notify.notify_waiters();
    inner.publish_session_update(
        &item.parent_id,
        None,
        SessionUpdate::AgentStatusChanged {
            agent_id: item.agent_id.clone(),
            status: AgentStatus::Suspended,
            last_message,
            suspend_reason: Some(SuspendReasonKind::Escalated),
            auto_recovering: false,
            retry_at_ms: None,
        },
    );
    let is_swarm = match inner.sessions.get(&item.agent_id).await {
        Ok(record) => record.state.lock().await.swarm_member().is_some(),
        Err(_) => false,
    };
    if is_swarm
        && let Err(error) = crate::swarm::supervisor_escalate(
            inner,
            &item.parent_id,
            &item.agent_id,
            detail.as_deref(),
        )
        .await
    {
        tracing::warn!(agent_id = %item.agent_id, %error, "同步蜂群自动恢复升级状态失败");
    }
    WakeOutcome::Stale
}
