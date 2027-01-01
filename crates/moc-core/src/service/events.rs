//! 每会话有序事件发布、运行态投影、慢订阅有界队列与全局状态广播。
//!
//! 锁序约定：当与 [`crate::session::SessionRecord::state`] 同时持锁时，
//! 必须始终遵循 `SessionRecord.state -> SessionEventHub.state`，
//! 本模块内部严禁反向获取 `SessionRecord.state` 或执行阻塞 I/O。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use moc_llm::FinishReason;
use moc_protocol::UpdateSink;
use moc_protocol::methods::{
    AssistantDelta, BrowserControlMode, BtwTurnSnapshot, BtwTurnStatus, BtwUpdate,
    InteractionPayload, LiveAssistantBlock, LiveGuardNotice, LiveOperationSnapshot,
    LiveRetryNotice, LiveToolSnapshot, LiveToolStatus, MAX_BTW_HISTORY_TURNS, OperationKind,
    OperationOutcomeSummary, OperationPhase, PendingInteraction, PlanStatus, ProviderWaitKind,
    SessionActivityKind, SessionAttachMode, SessionOutcomeStatus, SessionRunState,
    SessionStatusSummary, SessionStatusUpdated, SessionSubscriptionLagged,
    SessionSubscriptionLaggedParams, SessionSwarmStatus, SessionUpdate, SessionUpdateParams,
    SessionWaitingKind, SkillsCompactSnapshot, SkillsProgress, SwarmPhase, SwarmSummary,
};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::session::store::now_ms;

/// 单条会话订阅的内存事件队列条数上限。
const SUBSCRIBER_MAX_EVENTS: usize = 512;
/// 单条会话订阅的内存事件队列估算字节上限（8 MiB）。
const SUBSCRIBER_MAX_BYTES: usize = 8 * 1024 * 1024;
/// 滞后通知发出超时；超时仍卡住底层通道时主动断开该慢连接。
const LAGGED_NOTIFY_TIMEOUT: Duration = Duration::from_secs(2);
/// `session/status_updated` 在出站通道瞬时满载时的异步补发超时。
const STATUS_NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// 返回 RPC 响应前等待发起连接排空已入队会话通知的上限，避免慢连接阻塞请求收尾。
const FLUSH_CONNECTION_TIMEOUT: Duration = Duration::from_secs(2);

/// 全局事件扇出器引用：由 `CoreInner` 提供给每个 `SessionEventHub` 推送 `session/status_updated`。
pub(crate) type StatusBroadcaster = Arc<dyn Fn(SessionStatusSummary) + Send + Sync>;

/// 订阅者有界队列（条数与估算字节双上限）。
struct SubscriberQueue {
    inner: Mutex<QueueInner>,
    notify: Notify,
    /// 排空任务每成功发出一条事件后通知等待本连接排空的 RPC。
    flushed: Notify,
    /// 队列溢出或关闭时立即取消，唤醒并中止正在等待 `sink.emit` 的排空任务。
    closed: CancellationToken,
}

struct QueueInner {
    items: VecDeque<(SessionUpdateParams, usize)>,
    bytes: usize,
    closed: bool,
    /// 排空任务已完成 `sink.emit().await`（写入连接 FIFO 队列）的最大序号。
    emitted_seq: u64,
}

impl SubscriberQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
                emitted_seq: 0,
            }),
            notify: Notify::new(),
            flushed: Notify::new(),
            closed: CancellationToken::new(),
        }
    }

    /// 尝试非阻塞入队；超上限或已关闭返回 `false`。
    fn try_push(&self, params: SessionUpdateParams, est_bytes: usize) -> bool {
        let mut guard = self.inner.lock();
        if guard.closed {
            return false;
        }
        // 第一条超大单事件（如完整大消息）允许独占空队列，避免必然滞后；队列非空则严格执行双上限。
        let count_over = guard.items.len() >= SUBSCRIBER_MAX_EVENTS;
        let bytes_over =
            !guard.items.is_empty() && guard.bytes.saturating_add(est_bytes) > SUBSCRIBER_MAX_BYTES;
        if count_over || bytes_over {
            guard.closed = true;
            guard.items.clear();
            guard.bytes = 0;
            drop(guard);
            self.closed.cancel();
            self.notify.notify_one();
            return false;
        }
        guard.bytes = guard.bytes.saturating_add(est_bytes);
        guard.items.push_back((params, est_bytes));
        drop(guard);
        self.notify.notify_one();
        true
    }

    fn close(&self) {
        let mut guard = self.inner.lock();
        guard.closed = true;
        guard.items.clear();
        guard.bytes = 0;
        drop(guard);
        self.closed.cancel();
        self.notify.notify_one();
    }

    /// 逐条出队：不在排空任务局部变量中囤积隐式缓冲，确保双上限严格生效。
    fn pop_one(&self) -> (Option<SessionUpdateParams>, bool) {
        let mut guard = self.inner.lock();
        if guard.closed {
            return (None, true);
        }
        let item = guard.items.pop_front().map(|(params, bytes)| {
            guard.bytes = guard.bytes.saturating_sub(bytes);
            params
        });
        (item, guard.closed)
    }

    fn mark_emitted(&self, seq: u64) {
        let mut guard = self.inner.lock();
        if seq > guard.emitted_seq {
            guard.emitted_seq = seq;
        }
        drop(guard);
        self.flushed.notify_waiters();
    }

    /// 等待排空任务将序号 `<= target_seq` 的已入队事件全部写入底层连接队列，或队列关闭。
    async fn wait_flushed(&self, target_seq: u64) {
        if target_seq == 0 {
            return;
        }
        loop {
            let notified = self.flushed.notified();
            tokio::pin!(notified);
            // 先注册 waiter 再加锁检查状态，消除释放锁与首次 poll 之间的丢唤醒窗口。
            notified.as_mut().enable();
            {
                let guard = self.inner.lock();
                if guard.closed || guard.emitted_seq >= target_seq {
                    return;
                }
            }
            tokio::select! {
                biased;
                () = self.closed.cancelled() => return,
                () = notified => {}
            }
        }
    }
}

struct SubscriberEntry {
    unified: bool,
    connection_id: u64,
    mode: SessionAttachMode,
    queue: Arc<SubscriberQueue>,
    sink: UpdateSink,
    /// 该订阅者最近一次成功入队的序号（用于计算滞后时的 `expected_seq`）。
    last_enqueued_seq: u64,
}

/// 快照冻结时从 `SessionEventHub` 锁内一次性取出的运行态视图。
pub(crate) struct FrozenHubSnapshot {
    pub subscription_id: String,
    pub epoch: u64,
    pub seq: u64,
    pub active_operation: Option<LiveOperationSnapshot>,
    pub last_outcome: Option<OperationOutcomeSummary>,
    pub live_review: Option<Box<moc_protocol::PlanReviewSummary>>,
    pub btw_turns: Vec<BtwTurnSnapshot>,
    pub pending_interactions: Vec<PendingInteraction>,
}

/// 内存事件中心的单会话状态及字段预热标记（供 `session/list` 在并发附着窗口补齐未预热字段）。
pub(crate) struct SessionStatusEntry {
    pub summary: SessionStatusSummary,
    pub metadata_synced: bool,
    pub outcome_synced: bool,
    pub swarm_synced: bool,
}

/// 侧栏摘要比较键：只有这些可见字段变化时才递增 `status_version` 并广播。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusFingerprint {
    state: SessionRunState,
    active_operation_id: Option<String>,
    active_operation_kind: Option<OperationKind>,
    pending_interactions: u32,
    pending_plans: u32,
    waiting_kind: Option<SessionWaitingKind>,
    browser_waiting: bool,
    activity_kind: Option<SessionActivityKind>,
    retry_attempt: Option<u32>,
    retry_max_attempts: Option<u32>,
    last_outcome: Option<SessionOutcomeStatus>,
    swarm: Option<SessionSwarmStatus>,
    title: Option<String>,
}

struct HubState {
    epoch: u64,
    seq: u64,
    /// 一份源事件序列用于快照内部排序；两种视图各自连续编号，不把有意隐藏的事件误报为掉包。
    raw_seq: u64,
    chat_seq: u64,
    display: crate::fusion_view::Display,
    active_operation: Option<LiveOperationSnapshot>,
    last_outcome: Option<OperationOutcomeSummary>,
    live_review: Option<Box<moc_protocol::PlanReviewSummary>>,
    btw_turns: VecDeque<BtwTurnSnapshot>,
    pending_interactions: Vec<PendingInteraction>,
    /// 当前会话待审（Submitted）计划数，随投影同步维护。
    pending_plans: u32,
    /// 浏览器当前是否处于人工暂停等待态（`BrowserControlMode::WaitingForUser`）。
    browser_waiting: bool,
    /// 磁盘回放得到的最近一次结束原因（内存尚未记录 `last_outcome` 时回退使用）。
    persisted_finish_reason: Option<FinishReason>,
    /// 磁盘回放得到的最近一次结束原因对应日志时间戳。
    persisted_finish_at_ms: Option<u64>,
    /// 仅面向统一视图的搭档临时重试提示；非统一快照与原始订阅者不暴露。
    relayed_guard_notice: Option<LiveGuardNotice>,
    /// 根会话关联蜂群的最近摘要（用于按 `(swarm_id, revision)` 去旧并投影给侧栏）。
    swarm: Option<SwarmSummary>,
    /// 尚未执行 `sync_swarm` / 收到根会话 `SwarmChanged` 前的冷恢复蜂群投影兜底。
    cold_swarm_fallback: Option<SessionSwarmStatus>,
    /// 标题/待审计划等会话元数据是否已从持久化状态预热。
    metadata_synced: bool,
    /// 终态投影是否已由附着/元数据同步或本进程主操作权威建立。
    outcome_synced: bool,
    /// 蜂群摘要是否已由 `sync_swarm` 或根会话 `SwarmChanged` 权威建立。
    swarm_synced: bool,
    title: Option<String>,
    updated_at_ms: Option<u64>,
    status_version: u64,
    last_status: Option<StatusFingerprint>,
    subscribers: HashMap<String, SubscriberEntry>,
    unloaded: bool,
}

/// 单会话事件中心：统一分配 `seq`、维护运行态投影、向订阅者扇出并推送简要状态。
pub(crate) struct SessionEventHub {
    session_id: String,
    /// 附着子会话时登记根会话，即使只读记录被淘汰，订阅仍能收到权限更新。
    pub(crate) permission_root: std::sync::OnceLock<String>,
    state: Mutex<HubState>,
    /// 进程内单调递增的状态版本号分配器，确保 hub 经 unload/空闲淘汰重建后版本号永不回退。
    next_status_version: Arc<AtomicU64>,
    broadcaster: StatusBroadcaster,
}

impl SessionEventHub {
    pub(crate) fn new(
        session_id: String,
        epoch: u64,
        next_status_version: Arc<AtomicU64>,
        broadcaster: StatusBroadcaster,
    ) -> Arc<Self> {
        let initial_version = next_status_version.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            session_id,
            permission_root: Default::default(),
            state: Mutex::new(HubState {
                epoch,
                seq: 0,
                raw_seq: 0,
                chat_seq: 0,
                display: Default::default(),
                active_operation: None,
                last_outcome: None,
                live_review: None,
                btw_turns: VecDeque::new(),
                pending_interactions: Vec::new(),
                pending_plans: 0,
                browser_waiting: false,
                persisted_finish_reason: None,
                persisted_finish_at_ms: None,
                relayed_guard_notice: None,
                swarm: None,
                cold_swarm_fallback: None,
                metadata_synced: false,
                outcome_synced: false,
                swarm_synced: false,
                title: None,
                updated_at_ms: None,
                status_version: initial_version,
                last_status: None,
                subscribers: HashMap::new(),
                unloaded: false,
            }),
            next_status_version,
            broadcaster,
        })
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn is_compacting(&self, operation_id: &str) -> bool {
        self.state
            .lock()
            .active_operation
            .as_ref()
            .is_some_and(|op| {
                op.operation_id == operation_id
                    && (op.compacting || op.kind == OperationKind::Compact)
            })
    }

    pub(crate) fn live_review(&self) -> Option<Box<moc_protocol::PlanReviewSummary>> {
        self.state.lock().live_review.clone()
    }
    /// 同步注册订阅并原子冻结当前运行态投影与 `(epoch, seq)`。
    /// 调用方须先持有 `SessionRecord.state` 锁，确保与历史引用冻结处于同一原子边界。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn attach_and_freeze(
        &self,
        connection_id: u64,
        mode: SessionAttachMode,
        sink: UpdateSink,
        unified: bool,
        agents: &[moc_protocol::methods::AgentInfo],
        title: Option<String>,
        updated_at_ms: Option<u64>,
        pending_plans: u32,
        last_finish_reason: Option<FinishReason>,
        last_finish_at_ms: Option<u64>,
        cold_swarm: Option<SessionSwarmStatus>,
    ) -> FrozenHubSnapshot {
        let subscription_id = format!("sub_{}", crate::ids::entry_id());
        let queue = Arc::new(SubscriberQueue::new());
        let mut guard = self.state.lock();
        if title.is_some() {
            guard.title = title;
        }
        if updated_at_ms.is_some() {
            guard.updated_at_ms = updated_at_ms;
        }
        guard.pending_plans = pending_plans;
        guard.metadata_synced = true;
        guard.outcome_synced = true;
        if guard.active_operation.is_none() && guard.last_outcome.is_none() {
            guard.persisted_finish_reason = last_finish_reason;
            guard.persisted_finish_at_ms = last_finish_at_ms;
        }
        if !guard.swarm_synced {
            guard.cold_swarm_fallback = cold_swarm;
        }
        let epoch = guard.epoch;
        for agent in agents {
            guard.display.roster.register(agent);
        }
        let seq = if unified {
            guard.chat_seq
        } else {
            guard.raw_seq
        };
        let mut active_operation = guard.active_operation.clone();
        if let Some(op) = &mut active_operation {
            guard.display.snapshot(op, unified);
            if unified && op.guard_notice.is_none() {
                op.guard_notice = guard.relayed_guard_notice.clone();
            }
        }
        guard.subscribers.insert(
            subscription_id.clone(),
            SubscriberEntry {
                unified,
                connection_id,
                mode,
                queue: Arc::clone(&queue),
                sink: sink.clone(),
                last_enqueued_seq: seq,
            },
        );
        let snapshot = FrozenHubSnapshot {
            subscription_id,
            epoch,
            seq,
            active_operation,
            last_outcome: guard.last_outcome.clone(),
            live_review: guard.live_review.clone(),
            btw_turns: guard.btw_turns.iter().cloned().collect(),
            pending_interactions: {
                let mut pending = guard.pending_interactions.clone();
                if unified {
                    for interaction in &mut pending {
                        guard.display.interaction(interaction);
                    }
                }
                pending
            },
        };
        drop(guard);

        spawn_subscriber_drain(queue, sink);
        snapshot
    }

    /// 注销指定订阅，不干扰正在执行的 Core 操作。
    pub(crate) fn detach(&self, connection_id: u64, subscription_id: &str) -> bool {
        let mut guard = self.state.lock();
        let owned = guard
            .subscribers
            .get(subscription_id)
            .is_some_and(|entry| entry.connection_id == connection_id);
        if !owned {
            return false;
        }
        if let Some(entry) = guard.subscribers.remove(subscription_id) {
            entry.queue.close();
        }
        true
    }

    /// 连接关闭时清理该连接在本会话下的全部订阅。
    pub(crate) fn remove_connection(&self, connection_id: u64) {
        let mut guard = self.state.lock();
        guard.subscribers.retain(|_, entry| {
            if entry.connection_id == connection_id {
                entry.queue.close();
                false
            } else {
                true
            }
        });
    }

    /// 返回当前该会话上所有在线 `control` 订阅的连接 ID（去重）。
    pub(crate) fn active_control_connections(&self) -> Vec<u64> {
        let guard = self.state.lock();
        let mut ids = Vec::new();
        for entry in guard.subscribers.values() {
            if entry.mode == SessionAttachMode::Control
                && !entry.sink.is_closed()
                && !ids.contains(&entry.connection_id)
            {
                ids.push(entry.connection_id);
            }
        }
        ids
    }

    pub(crate) fn has_connection(&self, connection: u64) -> bool {
        self.state
            .lock()
            .subscribers
            .values()
            .any(|entry| entry.connection_id == connection)
    }

    pub(crate) fn has_other_subscribers(&self, connection: u64) -> bool {
        self.state
            .lock()
            .subscribers
            .values()
            .any(|entry| entry.connection_id != connection && !entry.sink.is_closed())
    }

    pub(crate) fn cursor(&self, unified: bool) -> u64 {
        let state = self.state.lock();
        if unified {
            state.chat_seq
        } else {
            state.raw_seq
        }
    }
    /// 检查给定连接在本会话上是否处于纯只读观测模式（存在订阅且全为 `Observe`）。
    pub(crate) fn is_observe_only(&self, connection_id: u64) -> bool {
        let guard = self.state.lock();
        let mut saw_any = false;
        for entry in guard.subscribers.values() {
            if entry.connection_id == connection_id {
                saw_any = true;
                if entry.mode == SessionAttachMode::Control {
                    return false;
                }
            }
        }
        saw_any
    }

    /// 返回会话是否有未结束的 `btw` 或挂起交互（供 unload/delete 忙碌判定）。
    pub(crate) fn has_pending_interactions(&self) -> bool {
        !self.state.lock().pending_interactions.is_empty()
    }

    /// 返回会话当前是否仍有在线订阅者（任意连接未关闭）。
    pub(crate) fn has_subscribers(&self) -> bool {
        self.state
            .lock()
            .subscribers
            .values()
            .any(|entry| !entry.sink.is_closed())
    }

    /// 同步返回当前会话简要运行状态（用于 `session/list` 初始化状态列表）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn status_summary(&self) -> Option<SessionStatusSummary> {
        self.status_summary_entry().map(|entry| entry.summary)
    }

    /// 同步返回当前会话简要状态及各维度预热标记，供 `session/list` 合并冷扫描兜底字段。
    pub(crate) fn status_summary_entry(&self) -> Option<SessionStatusEntry> {
        let guard = self.state.lock();
        if guard.unloaded {
            return None;
        }
        Some(SessionStatusEntry {
            summary: build_status_summary(&self.session_id, &guard),
            metadata_synced: guard.metadata_synced,
            outcome_synced: guard.outcome_synced,
            swarm_synced: guard.swarm_synced,
        })
    }

    /// 同步发布一条会话事件：更新投影、分配严格递增 `seq`、非阻塞分发至全部订阅队列。
    ///
    /// 绝不阻塞或 await，适合在持有 `SessionRecord.state` 锁期间安全调用。
    pub(crate) fn publish(&self, operation_id: Option<String>, update: SessionUpdate) -> u64 {
        self.publish_inner(operation_id, update, None)
    }

    /// 工具镜像不建立第二个主提示；在主会话的同一临界区内绑定操作身份和发布事件。
    pub(crate) fn relay_tool(&self, source: &str, update: &SessionUpdate) {
        if matches!(
            update,
            SessionUpdate::ToolStarted { .. }
                | SessionUpdate::ToolFinished { .. }
                | SessionUpdate::GenerationStarted { .. }
                | SessionUpdate::GenerationRetry { .. }
                | SessionUpdate::PromptFinished { .. }
                | SessionUpdate::PermissionRequested { .. }
                | SessionUpdate::PermissionResolved { .. }
                | SessionUpdate::JobStarted { .. }
                | SessionUpdate::JobUpdated { .. }
                | SessionUpdate::JobOutput { .. }
                | SessionUpdate::JobFinished { .. }
                | SessionUpdate::JobNotified { .. }
        ) {
            self.publish_inner(None, update.clone(), Some(source));
        }
    }

    pub(crate) fn register_partner(&self, id: &str) {
        self.state
            .lock()
            .display
            .roster
            .partners
            .insert(id.to_owned());
    }

    fn publish_inner(
        &self,
        mut operation_id: Option<String>,
        mut update: SessionUpdate,
        source: Option<&str>,
    ) -> u64 {
        let est_bytes = estimate_update_bytes(&update);
        let (seq, lagged, status_to_broadcast) = {
            let mut guard = self.state.lock();
            if guard.unloaded {
                return guard.seq;
            }
            let visible = if let Some(source) = source {
                // 搭档开始新生成或工具说明重试已恢复，仅静默清理中继重试横幅。
                if matches!(
                    update,
                    SessionUpdate::GenerationStarted { .. } | SessionUpdate::PromptFinished { .. }
                ) {
                    guard.relayed_guard_notice = None;
                    return guard.seq;
                }
                if matches!(update, SessionUpdate::ToolStarted { .. }) {
                    guard.relayed_guard_notice = None;
                }
                let HubState {
                    active_operation,
                    display,
                    relayed_guard_notice,
                    ..
                } = &mut *guard;
                let prompt = active_operation
                    .as_ref()
                    .and_then(|op| op.prompt_id.as_deref());
                if !display.relay(source, prompt, &mut update) {
                    return guard.seq;
                }
                if let SessionUpdate::GuardNotice {
                    message,
                    terminal: false,
                    transient: true,
                    ..
                } = &update
                {
                    // 不覆盖主回合的非瞬态守卫提示。
                    if active_operation
                        .as_ref()
                        .and_then(|op| op.guard_notice.as_ref())
                        .is_some_and(|notice| !notice.transient)
                    {
                        return guard.seq;
                    }
                    *relayed_guard_notice = Some(LiveGuardNotice {
                        message: message.clone(),
                        terminal: false,
                        transient: true,
                    });
                }
                operation_id = active_operation.as_ref().map(|op| op.operation_id.clone());
                Some(std::borrow::Cow::Borrowed(&update))
            } else {
                guard.raw_seq = guard.raw_seq.saturating_add(1);
                if matches!(
                    update,
                    SessionUpdate::OperationStarted { .. }
                        | SessionUpdate::PromptStarted { .. }
                        | SessionUpdate::GenerationStarted { .. }
                        | SessionUpdate::AssistantDelta { .. }
                        | SessionUpdate::GuardNotice { .. }
                ) || matches!(
                    &update,
                    SessionUpdate::OperationFinished { outcome }
                        if guard
                            .active_operation
                            .as_ref()
                            .is_some_and(|op| op.operation_id == outcome.operation_id)
                ) {
                    guard.relayed_guard_notice = None;
                }
                guard.display.update(&update)
            };
            if visible.is_some() {
                guard.chat_seq = guard.chat_seq.saturating_add(1);
            }
            guard.seq = guard.seq.saturating_add(1);
            let (seq, raw_seq, chat_seq, epoch) =
                (guard.seq, guard.raw_seq, guard.chat_seq, guard.epoch);
            // 中继的 GuardNotice 仅存在于 relayed_guard_notice，避免泄漏到非统一快照。
            if !(source.is_some() && matches!(update, SessionUpdate::GuardNotice { .. })) {
                apply_update_to_projection(
                    &self.session_id,
                    &mut guard,
                    operation_id.as_deref(),
                    &update,
                );
            }

            let mut lagged_ids = Vec::new();
            let mut lagged_notices = Vec::new();
            for (sub_id, entry) in &mut guard.subscribers {
                if entry.sink.is_closed() {
                    entry.queue.close();
                    lagged_ids.push(sub_id.clone());
                    continue;
                }
                let (seq, update) = if entry.unified {
                    let Some(visible) = &visible else { continue };
                    (chat_seq, visible.as_ref())
                } else if source.is_none() {
                    (raw_seq, &update)
                } else {
                    continue;
                };
                let params = SessionUpdateParams {
                    session_id: self.session_id.clone(),
                    subscription_id: sub_id.clone(),
                    epoch,
                    seq,
                    operation_id: operation_id.clone(),
                    update: update.clone(),
                };
                if entry.queue.try_push(params, est_bytes) {
                    entry.last_enqueued_seq = seq;
                } else {
                    let expected_seq = entry.last_enqueued_seq.saturating_add(1);
                    lagged_ids.push(sub_id.clone());
                    lagged_notices.push((
                        entry.sink.clone(),
                        SessionSubscriptionLaggedParams {
                            session_id: self.session_id.clone(),
                            subscription_id: sub_id.clone(),
                            epoch,
                            expected_seq,
                            latest_seq: seq,
                        },
                    ));
                }
            }
            for sub_id in lagged_ids {
                guard.subscribers.remove(&sub_id);
            }
            let should_broadcast_status = guard.metadata_synced
                || guard.outcome_synced
                || guard.swarm_synced
                || guard.last_status.is_some()
                || affects_status_summary(&self.session_id, &update);
            let status_to_broadcast = if should_broadcast_status {
                maybe_bump_status(
                    &self.session_id,
                    &mut guard,
                    &self.next_status_version,
                    // 开工摘要可能早于首条消息落盘；提交后列表才看得见会话。
                    matches!(update, SessionUpdate::UserMessageCommitted { .. }),
                )
            } else {
                None
            };
            (seq, lagged_notices, status_to_broadcast)
        };

        for (sink, params) in lagged {
            send_lagged_or_close(sink, params);
        }
        if let Some(summary) = status_to_broadcast {
            (self.broadcaster)(summary);
        }
        seq
    }

    /// 在 `SessionState` 提交标题/待审计划/时间变更后刷新简要状态缓存（不生成重复事件）。
    pub(crate) fn sync_metadata(
        &self,
        title: Option<String>,
        updated_at_ms: Option<u64>,
        pending_plans: u32,
        last_finish_reason: Option<FinishReason>,
        last_finish_at_ms: Option<u64>,
        cold_swarm: Option<SessionSwarmStatus>,
    ) {
        let status = {
            let mut guard = self.state.lock();
            if guard.unloaded {
                return;
            }
            if title.is_some() {
                guard.title = title;
            }
            if updated_at_ms.is_some() {
                guard.updated_at_ms = updated_at_ms;
            }
            guard.pending_plans = pending_plans;
            guard.metadata_synced = true;
            guard.outcome_synced = true;
            if guard.active_operation.is_none() && guard.last_outcome.is_none() {
                guard.persisted_finish_reason = last_finish_reason;
                guard.persisted_finish_at_ms = last_finish_at_ms;
            }
            if !guard.swarm_synced {
                guard.cold_swarm_fallback = cold_swarm;
            }
            maybe_bump_status(
                &self.session_id,
                &mut guard,
                &self.next_status_version,
                false,
            )
        };
        if let Some(summary) = status {
            (self.broadcaster)(summary);
        }
    }

    /// 在会话附着获取最新蜂群摘要后同步侧栏投影（仅根会话生效，不生成重复事件）。
    pub(crate) fn sync_swarm(&self, summary: Option<&SwarmSummary>) {
        let status = {
            let mut guard = self.state.lock();
            if guard.unloaded {
                return;
            }
            guard.swarm_synced = true;
            guard.cold_swarm_fallback = None;
            match summary {
                Some(summary) => merge_swarm_summary(&self.session_id, &mut guard, summary),
                None => guard.swarm = None,
            }
            maybe_bump_status(
                &self.session_id,
                &mut guard,
                &self.next_status_version,
                false,
            )
        };
        if let Some(summary) = status {
            (self.broadcaster)(summary);
        }
    }

    /// 标记会话已卸载或删除：向在线订阅发出 `SessionUnloaded`，关闭全部订阅队列，
    /// 删除时广播 `SessionRunState::Deleted`。
    pub(crate) fn mark_unloaded(&self, deleted: bool) {
        let status = {
            let mut guard = self.state.lock();
            if guard.unloaded {
                return;
            }
            guard.seq = guard.seq.saturating_add(1);
            let raw_seq = guard.raw_seq.saturating_add(1);
            let chat_seq = guard.chat_seq.saturating_add(1);
            let epoch = guard.epoch;
            let subscribers = std::mem::take(&mut guard.subscribers);
            for (sub_id, entry) in subscribers {
                if !entry.sink.is_closed() {
                    let params = SessionUpdateParams {
                        session_id: self.session_id.clone(),
                        subscription_id: sub_id,
                        epoch,
                        seq: if entry.unified { chat_seq } else { raw_seq },
                        operation_id: None,
                        update: SessionUpdate::SessionUnloaded,
                    };
                    let _ = entry.queue.try_push(params, 128);
                }
                entry.queue.close();
            }
            guard.active_operation = None;
            guard.pending_interactions.clear();
            guard.browser_waiting = false;
            guard.unloaded = true;
            if deleted {
                guard.status_version = self.next_status_version.fetch_add(1, Ordering::Relaxed);
                Some(SessionStatusSummary {
                    session_id: self.session_id.clone(),
                    version: guard.status_version,
                    state: SessionRunState::Deleted,
                    active_operation_id: None,
                    active_operation_kind: None,
                    active_operation_started_at_ms: None,
                    pending_interactions: 0,
                    pending_plans: 0,
                    waiting_kind: None,
                    browser_waiting: false,
                    activity_kind: None,
                    retry_attempt: None,
                    retry_max_attempts: None,
                    last_outcome: None,
                    swarm: None,
                    title: guard.title.clone(),
                    updated_at_ms: Some(now_ms()),
                })
            } else if guard.metadata_synced
                || guard.outcome_synced
                || guard.swarm_synced
                || guard.last_status.is_some()
            {
                maybe_bump_status(
                    &self.session_id,
                    &mut guard,
                    &self.next_status_version,
                    true,
                )
            } else {
                None
            }
        };
        if let Some(summary) = status {
            (self.broadcaster)(summary);
        }
    }

    /// 等待发起连接对应的订阅者将当前已入队事件全部写入连接 FIFO 通道，
    /// 确保先发布的通知严格先于随后的 RPC 响应抵达客户端（带超时防慢连接阻塞）。
    pub(crate) async fn flush_connection(&self, connection_id: u64) {
        let targets: Vec<(Arc<SubscriberQueue>, u64)> = {
            let guard = self.state.lock();
            guard
                .subscribers
                .values()
                .filter(|entry| entry.connection_id == connection_id && entry.last_enqueued_seq > 0)
                .map(|entry| (Arc::clone(&entry.queue), entry.last_enqueued_seq))
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(FLUSH_CONNECTION_TIMEOUT, async move {
            for (queue, target_seq) in targets {
                queue.wait_flushed(target_seq).await;
            }
        })
        .await;
    }
}

fn spawn_subscriber_drain(queue: Arc<SubscriberQueue>, sink: UpdateSink) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    moc_shared::task::spawn(async move {
        loop {
            let notified = queue.notify.notified();
            match queue.pop_one() {
                (Some(params), _) => {
                    let seq = params.seq;
                    let sent = tokio::select! {
                        biased;
                        _ = queue.closed.cancelled() => return,
                        res = sink.emit(params) => res,
                    };
                    if sent.is_err() {
                        queue.close();
                        return;
                    }
                    queue.mark_emitted(seq);
                    continue;
                }
                (None, true) => return,
                (None, false) => {}
            }
            if sink.is_closed() {
                queue.close();
                return;
            }
            tokio::select! {
                biased;
                _ = queue.closed.cancelled() => return,
                _ = sink.closed() => {
                    queue.close();
                    return;
                }
                _ = notified => {}
            }
        }
    });
}

fn send_lagged_or_close(sink: UpdateSink, params: SessionSubscriptionLaggedParams) {
    if sink
        .try_notify::<SessionSubscriptionLagged>(params.clone())
        .is_ok()
    {
        return;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        sink.close();
        return;
    }
    moc_shared::task::spawn(async move {
        let sent = tokio::time::timeout(
            LAGGED_NOTIFY_TIMEOUT,
            sink.notify::<SessionSubscriptionLagged>(params),
        )
        .await;
        if !matches!(sent, Ok(Ok(()))) {
            sink.close();
        }
    });
}

fn waiting_kind_of(state: &HubState) -> Option<SessionWaitingKind> {
    let mut best: Option<SessionWaitingKind> = None;
    let rank = |kind: SessionWaitingKind| -> u8 {
        match kind {
            SessionWaitingKind::Permission => 5,
            SessionWaitingKind::Browser => 3,
            SessionWaitingKind::Ask => 2,
            SessionWaitingKind::Plan => 1,
        }
    };
    let mut consider = |kind: SessionWaitingKind| {
        if best.is_none_or(|current| rank(kind) > rank(current)) {
            best = Some(kind);
        }
    };
    for interaction in &state.pending_interactions {
        match &interaction.payload {
            InteractionPayload::Permission { .. } => consider(SessionWaitingKind::Permission),
            InteractionPayload::Ask { .. } => consider(SessionWaitingKind::Ask),
        }
    }
    if state.browser_waiting {
        consider(SessionWaitingKind::Browser);
    }
    if state.pending_plans > 0 {
        consider(SessionWaitingKind::Plan);
    }
    best
}

fn summarize_error_line(error: Option<&str>) -> Option<String> {
    let text = error?.lines().find(|line| !line.trim().is_empty())?.trim();
    if text.is_empty() {
        return None;
    }
    const MAX_CHARS: usize = 160;
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= MAX_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    Some(out)
}

/// 将磁盘持久化的 `FinishReason` 转换为侧栏异常终态；正常结束返回 `None`。
pub(crate) fn persisted_outcome_status(
    reason: &FinishReason,
    updated_at_ms: Option<u64>,
) -> Option<SessionOutcomeStatus> {
    let phase = match reason {
        FinishReason::Other(kind) if kind == "error" || kind == super::prompt::FINISH_SUSPENDED => {
            OperationPhase::Failed
        }
        FinishReason::Cancelled | FinishReason::Interrupted => OperationPhase::Cancelled,
        FinishReason::LoopDetected
        | FinishReason::MaxTurns
        | FinishReason::Length
        | FinishReason::ContentFilter
        | FinishReason::Refusal => OperationPhase::Completed,
        _ => return None,
    };
    Some(SessionOutcomeStatus {
        operation_id: None,
        phase,
        finish_reason: Some(reason.clone()),
        error: None,
        finished_at_ms: updated_at_ms,
    })
}

fn outcome_status_of(state: &HubState) -> Option<SessionOutcomeStatus> {
    if state.active_operation.is_some() {
        return None;
    }
    if let Some(outcome) = state.last_outcome.as_ref() {
        let is_abnormal = matches!(
            outcome.phase,
            OperationPhase::Failed | OperationPhase::Cancelled
        ) || matches!(
            outcome.finish_reason,
            Some(
                FinishReason::LoopDetected
                    | FinishReason::MaxTurns
                    | FinishReason::Length
                    | FinishReason::ContentFilter
                    | FinishReason::Refusal
                    | FinishReason::Cancelled
                    | FinishReason::Interrupted
            )
        ) || super::prompt::is_suspended_reason(outcome.finish_reason.as_ref());
        if !is_abnormal {
            return None;
        }
        return Some(SessionOutcomeStatus {
            operation_id: Some(outcome.operation_id.clone()),
            phase: outcome.phase,
            finish_reason: outcome.finish_reason.clone(),
            error: summarize_error_line(outcome.error.as_deref()),
            finished_at_ms: Some(outcome.finished_at_ms),
        });
    }
    state.persisted_finish_reason.as_ref().and_then(|reason| {
        persisted_outcome_status(reason, state.persisted_finish_at_ms.or(state.updated_at_ms))
    })
}

/// 归一化蜂群侧栏状态：已关闭或已完工且无在途/排队/中断成员时返回 `None`。
pub(crate) fn normalize_swarm_status(status: SessionSwarmStatus) -> Option<SessionSwarmStatus> {
    match status.phase {
        SwarmPhase::Off => None,
        SwarmPhase::Complete
            if status.pulse.working == 0
                && status.pulse.queued == 0
                && status.pulse.interrupted == 0 =>
        {
            None
        }
        _ => Some(status),
    }
}

pub(crate) fn swarm_status_of(summary: Option<&SwarmSummary>) -> Option<SessionSwarmStatus> {
    let summary = summary?;
    normalize_swarm_status(SessionSwarmStatus {
        phase: summary.phase,
        paused: summary.paused,
        pulse: summary.pulse.clone(),
    })
}

/// 冷列表（会话尚未加载进内存 `SessionEventHub`）的蜂群状态投影。
/// 无人持跨进程写锁时与 `swarm::recovery::Tx::project_recovery` 同口径，
/// 避免重启后未点开会话前仍显示过期运行态，或为空壳 Running 群误标暂停。
pub(crate) fn cold_swarm_status(
    raw: Option<SessionSwarmStatus>,
    externally_locked: bool,
) -> Option<SessionSwarmStatus> {
    let mut status = normalize_swarm_status(raw?)?;
    if externally_locked {
        return Some(status);
    }
    if !matches!(status.phase, SwarmPhase::Off | SwarmPhase::Pending) {
        let in_flight = status.pulse.working.saturating_add(status.pulse.queued);
        if in_flight > 0 {
            status.pulse.interrupted = status.pulse.interrupted.saturating_add(in_flight);
            status.pulse.working = 0;
            status.pulse.queued = 0;
            status.paused = true;
        }
        let has_active_workers = status
            .pulse
            .workers
            .map_or(status.pulse.members > 1, |workers| workers > 0);
        if (status.phase == SwarmPhase::Running && has_active_workers)
            || (status.phase != SwarmPhase::Complete && status.pulse.interrupted > 0)
        {
            status.paused = true;
        }
    }
    Some(status)
}

fn affects_status_summary(session_id: &str, update: &SessionUpdate) -> bool {
    match update {
        SessionUpdate::OperationStarted { .. }
        | SessionUpdate::OperationFinished { .. }
        | SessionUpdate::GenerationStarted { .. }
        | SessionUpdate::GenerationDiscarded { .. }
        | SessionUpdate::GenerationRetry { .. }
        | SessionUpdate::ProviderWaiting { .. }
        | SessionUpdate::AssistantDelta { .. }
        | SessionUpdate::AssistantResponseCommitted { .. }
        | SessionUpdate::ContextCompactionStarted
        | SessionUpdate::ContextCompacted { .. }
        | SessionUpdate::ContextCompactionFailed { .. }
        | SessionUpdate::InteractionRequested { .. }
        | SessionUpdate::InteractionResolved { .. }
        | SessionUpdate::BtwEvent { .. }
        | SessionUpdate::TitleChanged { .. }
        | SessionUpdate::PlanSubmitted { .. }
        | SessionUpdate::BrowserStateChanged { .. }
        | SessionUpdate::PromptFinished { .. } => true,
        SessionUpdate::SwarmChanged { summary } => summary.root_id == session_id,
        _ => false,
    }
}

fn merge_swarm_summary(session_id: &str, state: &mut HubState, summary: &SwarmSummary) {
    if summary.root_id != session_id {
        return;
    }
    state.swarm_synced = true;
    state.cold_swarm_fallback = None;
    if state
        .swarm
        .as_ref()
        .is_some_and(|cur| cur.swarm_id == summary.swarm_id && cur.revision > summary.revision)
    {
        return;
    }
    state.swarm = Some(summary.clone());
}

fn build_status_summary(session_id: &str, state: &HubState) -> SessionStatusSummary {
    let has_active_btw = state.btw_turns.iter().any(|turn| {
        matches!(
            turn.status,
            BtwTurnStatus::Waiting | BtwTurnStatus::Generating
        )
    });
    let blocking_waiting = !state.pending_interactions.is_empty() || state.browser_waiting;
    let is_running = state.active_operation.is_some() || has_active_btw;
    let run_state = if blocking_waiting {
        SessionRunState::WaitingInteraction
    } else if is_running {
        SessionRunState::Running
    } else {
        SessionRunState::Idle
    };

    let (activity_kind, retry_attempt, retry_max_attempts) =
        if let Some(op) = state.active_operation.as_ref() {
            if let Some(retry) = op.retry_notice.as_ref() {
                (
                    Some(SessionActivityKind::Retrying),
                    retry.attempt,
                    retry.max_attempts,
                )
            } else if let Some(wait) = op.provider_wait.as_ref() {
                let kind = match wait.kind {
                    ProviderWaitKind::Cooldown => SessionActivityKind::RateLimited,
                    ProviderWaitKind::Concurrency | ProviderWaitKind::Probing => {
                        SessionActivityKind::Queued
                    }
                };
                (Some(kind), None, None)
            } else if op.compacting || op.kind == OperationKind::Compact {
                (Some(SessionActivityKind::Compacting), None, None)
            } else {
                (Some(SessionActivityKind::Working), None, None)
            }
        } else if has_active_btw {
            (Some(SessionActivityKind::Working), None, None)
        } else {
            (None, None, None)
        };

    SessionStatusSummary {
        session_id: session_id.to_owned(),
        version: state.status_version,
        state: run_state,
        active_operation_id: state
            .active_operation
            .as_ref()
            .map(|op| op.operation_id.clone()),
        active_operation_kind: state.active_operation.as_ref().map(|op| op.kind),
        active_operation_started_at_ms: state.active_operation.as_ref().map(|op| op.started_at_ms),
        pending_interactions: u32::try_from(state.pending_interactions.len()).unwrap_or(u32::MAX),
        pending_plans: state.pending_plans,
        waiting_kind: waiting_kind_of(state),
        browser_waiting: state.browser_waiting,
        activity_kind,
        retry_attempt,
        retry_max_attempts,
        last_outcome: outcome_status_of(state),
        swarm: if state.swarm_synced {
            swarm_status_of(state.swarm.as_ref())
        } else {
            state.cold_swarm_fallback.clone()
        },
        title: state.title.clone(),
        updated_at_ms: state.updated_at_ms,
    }
}

fn maybe_bump_status(
    session_id: &str,
    state: &mut HubState,
    next_status_version: &AtomicU64,
    force: bool,
) -> Option<SessionStatusSummary> {
    let summary_preview = build_status_summary(session_id, state);
    let fingerprint = StatusFingerprint {
        state: summary_preview.state,
        active_operation_id: summary_preview.active_operation_id.clone(),
        active_operation_kind: summary_preview.active_operation_kind,
        pending_interactions: summary_preview.pending_interactions,
        pending_plans: summary_preview.pending_plans,
        waiting_kind: summary_preview.waiting_kind,
        browser_waiting: summary_preview.browser_waiting,
        activity_kind: summary_preview.activity_kind,
        retry_attempt: summary_preview.retry_attempt,
        retry_max_attempts: summary_preview.retry_max_attempts,
        last_outcome: summary_preview.last_outcome.clone(),
        swarm: summary_preview.swarm.clone(),
        title: summary_preview.title.clone(),
    };
    if !force && state.last_status.as_ref() == Some(&fingerprint) {
        return None;
    }
    state.status_version = next_status_version.fetch_add(1, Ordering::Relaxed);
    state.last_status = Some(fingerprint);
    Some(SessionStatusSummary {
        version: state.status_version,
        ..summary_preview
    })
}

fn apply_update_to_projection(
    session_id: &str,
    state: &mut HubState,
    _operation_id: Option<&str>,
    update: &SessionUpdate,
) {
    match update {
        SessionUpdate::PlanReviewUpdated { review } => {
            state.live_review = review.phase.running().then(|| review.clone());
        }
        SessionUpdate::OperationStarted {
            operation_id,
            kind,
            prompt_id,
            started_at_ms,
        } => {
            if *kind != OperationKind::Btw {
                state.outcome_synced = true;
                state.last_outcome = None;
                state.persisted_finish_reason = None;
                state.persisted_finish_at_ms = None;
                state.active_operation = Some(LiveOperationSnapshot {
                    operation_id: operation_id.clone(),
                    kind: *kind,
                    phase: if *kind == OperationKind::Compact {
                        OperationPhase::Compacting
                    } else {
                        OperationPhase::Running
                    },
                    started_at_ms: *started_at_ms,
                    prompt_id: prompt_id.clone(),
                    model: None,
                    user_entry_id: None,
                    pending_text: String::new(),
                    pending_reasoning: String::new(),
                    pending_blocks: Vec::new(),
                    reasoning_started_at_ms: None,
                    mcp_connecting: Vec::new(),
                    fusion_wait: None,
                    compacting: *kind == OperationKind::Compact,
                    retry_notice: None,
                    provider_wait: None,
                    guard_notice: None,
                    persistent_deadline: None,
                    persistent_local: false,
                    active_tools: Vec::new(),
                });
            }
        }
        SessionUpdate::OperationFinished { outcome } => {
            if state
                .active_operation
                .as_ref()
                .is_some_and(|op| op.operation_id == outcome.operation_id)
            {
                state.active_operation = None;
                state.live_review = None;
                state.outcome_synced = true;
                state.last_outcome = Some(outcome.clone());
                state.persisted_finish_reason = None;
                state.persisted_finish_at_ms = None;
            } else if outcome.kind != OperationKind::Btw {
                state.outcome_synced = true;
                state.last_outcome = Some(outcome.clone());
                state.persisted_finish_reason = None;
                state.persisted_finish_at_ms = None;
            }
        }
        SessionUpdate::PromptStarted {
            prompt_id,
            model,
            user_entry_id,
            ..
        } => {
            if let Some(op) = &mut state.active_operation {
                op.prompt_id = Some(prompt_id.clone());
                op.model = Some(model.clone());
                if user_entry_id.is_some() {
                    op.user_entry_id = user_entry_id.clone();
                }
                op.phase = if state.pending_interactions.is_empty() {
                    OperationPhase::Running
                } else {
                    OperationPhase::WaitingInteraction
                };
                op.retry_notice = None;
                op.provider_wait = None;
                op.guard_notice = None;
                op.persistent_deadline = None;
                op.persistent_local = false;
            }
        }
        SessionUpdate::GenerationStarted { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.mcp_connecting.clear();
                op.fusion_wait = None;
                op.retry_notice = None;
                op.provider_wait = None;
                if op.guard_notice.as_ref().is_some_and(|g| g.transient) {
                    op.guard_notice = None;
                }
            }
        }
        SessionUpdate::GenerationDiscarded { .. } | SessionUpdate::GenerationRetry { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.pending_text.clear();
                op.pending_reasoning.clear();
                op.pending_blocks.clear();
                op.reasoning_started_at_ms = None;
                op.active_tools.retain(|tool| tool.preview_id.is_none());
                op.provider_wait = None;
                if op.guard_notice.as_ref().is_some_and(|g| g.transient) {
                    op.guard_notice = None;
                }
                op.retry_notice = match update {
                    SessionUpdate::GenerationRetry {
                        message,
                        retry_in_ms,
                        attempt,
                        max_attempts,
                        reason,
                        ..
                    } => Some(LiveRetryNotice {
                        message: message.clone(),
                        retry_in_ms: *retry_in_ms,
                        attempt: *attempt,
                        max_attempts: *max_attempts,
                        reason: reason.clone(),
                        at_ms: now_ms(),
                    }),
                    _ => None,
                };
            }
        }
        SessionUpdate::McpConnecting { servers, .. } => {
            if let Some(op) = &mut state.active_operation {
                op.mcp_connecting = servers.clone();
            }
        }
        SessionUpdate::ProviderWaiting { wait, .. } => {
            if let Some(op) = &mut state.active_operation {
                op.provider_wait = wait.clone();
            }
        }
        SessionUpdate::FusionWait { agent_id, .. } => {
            if let Some(op) = &mut state.active_operation {
                op.fusion_wait.clone_from(agent_id);
            }
        }
        SessionUpdate::AssistantDelta {
            delta, block_id, ..
        } => {
            if let Some(op) = &mut state.active_operation {
                op.retry_notice = None;
                op.provider_wait = None;
                if op.guard_notice.as_ref().is_some_and(|g| g.transient) {
                    op.guard_notice = None;
                }
                match delta {
                    // 正文/思考既保留旧前端使用的聚合文本，也保存带身份的块边界。
                    AssistantDelta::Text { delta } => op.pending_text.push_str(delta),
                    AssistantDelta::Reasoning { delta } => {
                        if op.reasoning_started_at_ms.is_none() {
                            op.reasoning_started_at_ms = Some(now_ms());
                        }
                        op.pending_reasoning.push_str(delta);
                    }
                    AssistantDelta::Usage { .. } => {}
                }
                if let Some(id) = block_id {
                    if let Some(block) = op.pending_blocks.iter_mut().find(|block| block.id == *id)
                    {
                        match (&mut block.delta, delta) {
                            (
                                AssistantDelta::Text { delta: text },
                                AssistantDelta::Text { delta },
                            )
                            | (
                                AssistantDelta::Reasoning { delta: text },
                                AssistantDelta::Reasoning { delta },
                            ) => text.push_str(delta),
                            _ => unreachable!("同一展示块的类型必须一致"),
                        }
                    } else {
                        op.pending_blocks.push(LiveAssistantBlock {
                            id: id.clone(),
                            sequence: state.seq,
                            delta: delta.clone(),
                        });
                    }
                }
            }
        }
        SessionUpdate::AssistantResponseCommitted { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.pending_text.clear();
                op.pending_reasoning.clear();
                op.pending_blocks.clear();
                op.reasoning_started_at_ms = None;
                op.retry_notice = None;
                op.provider_wait = None;
            }
        }
        SessionUpdate::ToolPreview {
            preview_id,
            tool_call_id,
            name,
            preview,
            ..
        } => {
            if let Some(op) = &mut state.active_operation {
                let existing = op.active_tools.iter_mut().find(|tool| {
                    tool.preview_id.as_deref() == Some(preview_id.as_str())
                        || tool_call_id
                            .as_deref()
                            .is_some_and(|id| tool.tool_call_id == id)
                });
                if let Some(tool) = existing {
                    if let Some(id) = tool_call_id {
                        tool.tool_call_id = id.clone();
                    }
                    if let Some(name) = name {
                        tool.name = name.clone();
                    }
                    tool.preview = Some(preview.clone());
                } else {
                    op.active_tools.push(LiveToolSnapshot {
                        tool_call_id: tool_call_id.clone().unwrap_or_else(|| preview_id.clone()),
                        name: name.clone().unwrap_or_default(),
                        parent_tool_call_id: None,
                        batch_id: None,
                        arguments: String::new(),
                        status: LiveToolStatus::Previewing,
                        preview_id: Some(preview_id.clone()),
                        preview: Some(preview.clone()),
                        progress: Vec::new(),
                        started_at_ms: Some(now_ms()),
                        sequence: state.seq,
                    });
                }
            }
        }
        SessionUpdate::ToolPreviewsResolved { calls, .. } => {
            if let Some(op) = &mut state.active_operation {
                if calls.is_empty() {
                    op.active_tools.retain(|tool| tool.preview_id.is_none());
                } else {
                    let map: HashMap<&str, &str> = calls
                        .iter()
                        .map(|c| (c.preview_id.as_str(), c.tool_call_id.as_str()))
                        .collect();
                    op.active_tools.retain_mut(|tool| {
                        let Some(pid) = tool.preview_id.as_deref() else {
                            return true;
                        };
                        if let Some(real_id) = map.get(pid) {
                            tool.tool_call_id = (*real_id).to_owned();
                            true
                        } else {
                            false
                        }
                    });
                }
            }
        }
        SessionUpdate::ToolBatchStarted {
            batch_id, calls, ..
        } => {
            if let Some(op) = &mut state.active_operation {
                for call in calls {
                    if let Some(existing) = op
                        .active_tools
                        .iter_mut()
                        .find(|t| t.tool_call_id == call.tool_call_id)
                    {
                        existing.batch_id = Some(batch_id.clone());
                        existing.name = call.name.clone();
                    } else {
                        op.active_tools.push(LiveToolSnapshot {
                            tool_call_id: call.tool_call_id.clone(),
                            name: call.name.clone(),
                            parent_tool_call_id: None,
                            batch_id: Some(batch_id.clone()),
                            arguments: String::new(),
                            status: LiveToolStatus::Running,
                            preview_id: None,
                            preview: None,
                            progress: Vec::new(),
                            started_at_ms: Some(now_ms()),
                            sequence: state.seq,
                        });
                    }
                }
            }
        }
        SessionUpdate::ToolStarted {
            tool_call_id,
            name,
            parent_tool_call_id,
            arguments,
            ..
        } => {
            if let Some(op) = &mut state.active_operation {
                if let Some(existing) = op
                    .active_tools
                    .iter_mut()
                    .find(|t| t.tool_call_id == *tool_call_id)
                {
                    existing.name = name.clone();
                    existing.parent_tool_call_id = parent_tool_call_id.clone();
                    existing.arguments = arguments.clone();
                    existing.status = LiveToolStatus::Running;
                    existing.preview_id = None;
                } else {
                    op.active_tools.push(LiveToolSnapshot {
                        tool_call_id: tool_call_id.clone(),
                        name: name.clone(),
                        parent_tool_call_id: parent_tool_call_id.clone(),
                        batch_id: None,
                        arguments: arguments.clone(),
                        status: LiveToolStatus::Running,
                        preview_id: None,
                        preview: None,
                        progress: Vec::new(),
                        started_at_ms: Some(now_ms()),
                        sequence: state.seq,
                    });
                }
            }
        }
        SessionUpdate::BashStarted {
            tool_call_id,
            command,
        } => {
            if let Some(op) = &mut state.active_operation {
                let arguments = serde_json::to_string(command).unwrap_or_default();
                op.active_tools.push(LiveToolSnapshot {
                    tool_call_id: tool_call_id.clone(),
                    name: "bash".into(),
                    parent_tool_call_id: None,
                    batch_id: None,
                    arguments,
                    status: LiveToolStatus::Running,
                    preview_id: None,
                    preview: None,
                    progress: Vec::new(),
                    started_at_ms: Some(now_ms()),
                    sequence: state.seq,
                });
            }
        }
        SessionUpdate::ToolProgress {
            tool_call_id, rows, ..
        } => {
            if let Some(op) = &mut state.active_operation
                && let Some(tool) = op
                    .active_tools
                    .iter_mut()
                    .find(|t| t.tool_call_id == *tool_call_id)
            {
                tool.progress = rows.clone();
            }
        }
        SessionUpdate::ToolFinished { tool_call_id, .. } => {
            if let Some(op) = &mut state.active_operation {
                op.active_tools.retain(|t| t.tool_call_id != *tool_call_id);
            }
        }
        SessionUpdate::PersistentDeadline {
            deadline, local, ..
        } => {
            if let Some(op) = &mut state.active_operation {
                op.persistent_deadline = Some(deadline.clone());
                op.persistent_local = *local;
            }
        }
        SessionUpdate::GuardNotice {
            message,
            terminal,
            transient,
            ..
        } => {
            if let Some(op) = &mut state.active_operation {
                op.guard_notice = Some(LiveGuardNotice {
                    message: message.clone(),
                    terminal: *terminal,
                    transient: *transient,
                });
                if *terminal {
                    op.active_tools.retain(|t| t.preview_id.is_none());
                }
            }
        }
        SessionUpdate::ContextCompactionStarted => {
            if let Some(op) = &mut state.active_operation {
                op.compacting = true;
                op.phase = OperationPhase::Compacting;
            }
        }
        SessionUpdate::ContextCompacted { .. } | SessionUpdate::ContextCompactionFailed { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.compacting = false;
                if op.phase == OperationPhase::Compacting {
                    op.phase = if state.pending_interactions.is_empty() {
                        OperationPhase::Running
                    } else {
                        OperationPhase::WaitingInteraction
                    };
                }
            }
        }
        SessionUpdate::InteractionRequested { interaction } => {
            state
                .pending_interactions
                .retain(|item| item.interaction_id != interaction.interaction_id);
            state.pending_interactions.push((**interaction).clone());
            if let Some(op) = &mut state.active_operation {
                op.phase = OperationPhase::WaitingInteraction;
            }
        }
        SessionUpdate::InteractionResolved { interaction_id, .. } => {
            state
                .pending_interactions
                .retain(|item| item.interaction_id != *interaction_id);
            if state.pending_interactions.is_empty()
                && let Some(op) = &mut state.active_operation
                && op.phase == OperationPhase::WaitingInteraction
            {
                op.phase = if op.compacting {
                    OperationPhase::Compacting
                } else {
                    OperationPhase::Running
                };
            }
        }
        SessionUpdate::BtwEvent {
            operation_id,
            request_id,
            question,
            update,
        } => {
            apply_btw_update(
                &mut state.btw_turns,
                operation_id,
                *request_id,
                question.as_deref(),
                update,
            );
        }
        SessionUpdate::TitleChanged { title } => {
            state.title = Some(title.clone());
            state.updated_at_ms = Some(now_ms());
        }
        SessionUpdate::PlanSubmitted { plan } => {
            if plan.status == PlanStatus::Submitted {
                state.pending_plans = state.pending_plans.max(1);
            }
        }
        SessionUpdate::BrowserStateChanged { state: browser } => {
            state.browser_waiting =
                browser.active && browser.control_mode == BrowserControlMode::WaitingForUser;
        }
        SessionUpdate::HistoryReset { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.pending_text.clear();
                op.pending_reasoning.clear();
                op.reasoning_started_at_ms = None;
                op.active_tools.clear();
            }
        }
        SessionUpdate::SwarmChanged { summary } => {
            merge_swarm_summary(session_id, state, summary);
        }
        SessionUpdate::PromptFinished { .. } => {
            if let Some(op) = &mut state.active_operation {
                op.pending_text.clear();
                op.pending_reasoning.clear();
                op.reasoning_started_at_ms = None;
                op.active_tools.clear();
                op.mcp_connecting.clear();
                op.fusion_wait = None;
                op.retry_notice = None;
                op.provider_wait = None;
            }
        }
        _ => {}
    }
}

fn apply_btw_update(
    turns: &mut VecDeque<BtwTurnSnapshot>,
    operation_id: &str,
    request_id: u64,
    question: Option<&str>,
    update: &BtwUpdate,
) {
    let pos = turns.iter().position(|t| t.operation_id == operation_id);
    let idx = match pos {
        Some(idx) => idx,
        None => {
            // 有界淘汰：保留最多 MAX_BTW_HISTORY_TURNS 轮，优先淘汰最旧的已结束轮次。
            while turns.len() >= MAX_BTW_HISTORY_TURNS {
                if let Some(old_idx) = turns.iter().position(|t| {
                    !matches!(t.status, BtwTurnStatus::Waiting | BtwTurnStatus::Generating)
                }) {
                    turns.remove(old_idx);
                } else {
                    turns.pop_front();
                }
            }
            turns.push_back(BtwTurnSnapshot {
                operation_id: operation_id.to_owned(),
                request_id,
                question: question.unwrap_or_default().to_owned(),
                answer: String::new(),
                reasoning: String::new(),
                status: BtwTurnStatus::Waiting,
                model: None,
                finish_reason: None,
                error: None,
                result: None,
            });
            turns.len() - 1
        }
    };
    let turn = &mut turns[idx];
    if let Some(q) = question
        && !q.is_empty()
    {
        turn.question = q.to_owned();
    }
    match update {
        BtwUpdate::Started | BtwUpdate::Waiting => {
            turn.status = BtwTurnStatus::Waiting;
        }
        BtwUpdate::Generating => {
            turn.status = BtwTurnStatus::Generating;
        }
        BtwUpdate::TextDelta { text } => {
            turn.status = BtwTurnStatus::Generating;
            turn.answer.push_str(text);
        }
        BtwUpdate::ReasoningDelta { text } => {
            turn.status = BtwTurnStatus::Generating;
            turn.reasoning.push_str(text);
        }
        BtwUpdate::Finished { result } => {
            turn.status = if result.finish_reason == FinishReason::Cancelled {
                BtwTurnStatus::Cancelled
            } else {
                BtwTurnStatus::Done
            };
            turn.answer = result.text.clone();
            turn.model = Some(result.model.clone());
            turn.finish_reason = Some(result.finish_reason.clone());
            turn.result = Some((**result).clone());
        }
        BtwUpdate::Failed { message } => {
            turn.status = BtwTurnStatus::Failed;
            turn.error = Some(message.clone());
        }
    }
}

/// 快速估算单条 `SessionUpdate` 的内存占用，用于慢订阅者字节上限计数，避免热路径反复序列化。
fn estimate_update_bytes(update: &SessionUpdate) -> usize {
    const BASE: usize = 256;
    match update {
        SessionUpdate::AssistantDelta { delta, .. } => match delta {
            AssistantDelta::Text { delta } | AssistantDelta::Reasoning { delta } => {
                BASE + delta.len()
            }
            AssistantDelta::Usage { .. } => BASE,
        },
        SessionUpdate::ToolStarted { arguments, .. } => BASE + arguments.len(),
        SessionUpdate::ToolFinished {
            arguments,
            result,
            display,
            ..
        } => {
            BASE + arguments.len()
                + result.content.len()
                + display.as_ref().map_or(0, String::len)
                + result.images.len() * 4096
        }
        SessionUpdate::ToolPreview { preview, .. } => {
            let extra = preview
                .calls
                .iter()
                .map(|call| {
                    64 + call.name.len()
                        + call.arguments.len()
                        + call.target.len()
                        + call.summary.len()
                        + call.body.len()
                })
                .sum::<usize>()
                + preview.diff.as_ref().map_or(0, |diff| {
                    diff.files
                        .iter()
                        .flat_map(|f| &f.hunks)
                        .flat_map(|h| &h.lines)
                        .map(|l| 24 + l.text.len())
                        .sum()
                })
                + preview
                    .todos
                    .iter()
                    .map(|p| {
                        32 + p.phase.len()
                            + p.items.iter().map(|i| 24 + i.task.len()).sum::<usize>()
                    })
                    .sum::<usize>()
                + preview
                    .entries
                    .iter()
                    .map(|e| 24 + e.label.len() + e.text.len())
                    .sum::<usize>();
            BASE + preview.target.len() + preview.summary.len() + preview.body.len() + extra
        }
        SessionUpdate::PromptFinished { message, .. } => {
            BASE + message.text().len().saturating_mul(2)
        }
        SessionUpdate::UserMessageCommitted { entry }
        | SessionUpdate::AssistantResponseCommitted { entry, .. } => {
            BASE + entry.message.text().len().saturating_mul(2)
        }
        SessionUpdate::BtwEvent { update, .. } => match update {
            BtwUpdate::TextDelta { text } | BtwUpdate::ReasoningDelta { text } => BASE + text.len(),
            BtwUpdate::Finished { result } => BASE + result.text.len(),
            BtwUpdate::Failed { message } => BASE + message.len(),
            _ => BASE,
        },
        SessionUpdate::JobOutput { tail, .. } => BASE + tail.len(),
        SessionUpdate::SwarmWake { body, .. } => BASE + body.len(),
        SessionUpdate::SwarmActivityChanged {
            swarm_id,
            member,
            activity,
        } => BASE + swarm_id.len() + member.len() + activity.as_deref().map_or(0, str::len),
        SessionUpdate::PlanSubmitted { plan } | SessionUpdate::PlanUpdated { plan } => {
            BASE + plan.markdown.len()
        }
        _ => BASE,
    }
}

/// 向全部在线全局连接广播 `session/status_updated`（优先非阻塞快路径，通道瞬时满载时异步补发）。
pub(crate) fn broadcast_status_to_sinks(
    sinks: &Arc<Mutex<HashMap<u64, UpdateSink>>>,
    summary: SessionStatusSummary,
) {
    let targets: Vec<(u64, UpdateSink)> = sinks
        .lock()
        .iter()
        .map(|(id, sink)| (*id, sink.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let mut dead = Vec::new();
    for (id, sink) in targets {
        if sink.is_closed() {
            dead.push(id);
            continue;
        }
        match sink.try_notify::<SessionStatusUpdated>(summary.clone()) {
            Ok(()) => {}
            Err(_) if sink.is_closed() => {
                dead.push(id);
            }
            Err(_) => {
                // 出站通道因高频流式输出瞬时满载时异步补发，避免丢失 running/idle/waiting 等关键状态跃迁；
                // 前端按 `(session_id, version)` 单调合并，即使并发补发乱序到达也不会回退。
                if tokio::runtime::Handle::try_current().is_ok() {
                    let sinks = Arc::clone(sinks);
                    let summary = summary.clone();
                    moc_shared::task::spawn(async move {
                        let sent = tokio::time::timeout(
                            STATUS_NOTIFY_TIMEOUT,
                            sink.notify::<SessionStatusUpdated>(summary),
                        )
                        .await;
                        if matches!(sent, Ok(Err(moc_protocol::ProtocolError::ConnectionClosed)))
                            || sink.is_closed()
                        {
                            sinks.lock().remove(&id);
                        }
                    });
                }
            }
        }
    }
    if !dead.is_empty() {
        let mut guard = sinks.lock();
        for id in dead {
            guard.remove(&id);
        }
    }
}

/// 向全部在线全局连接广播 `skills/progress`（非阻塞，自动剔除已关闭连接）。
pub(crate) fn broadcast_skills_progress_to_sinks(
    sinks: &Mutex<HashMap<u64, UpdateSink>>,
    snapshot: SkillsCompactSnapshot,
) {
    let targets: Vec<(u64, UpdateSink)> = sinks
        .lock()
        .iter()
        .map(|(id, sink)| (*id, sink.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let mut dead = Vec::new();
    for (id, sink) in targets {
        if sink.is_closed() {
            dead.push(id);
            continue;
        }
        if sink.try_notify::<SkillsProgress>(snapshot.clone()).is_err() && sink.is_closed() {
            dead.push(id);
        }
    }
    if !dead.is_empty() {
        let mut guard = sinks.lock();
        for id in dead {
            guard.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::{
        BrowserControlMode, BrowserCursorState, BrowserStateSnapshot, InteractionPayload,
        InteractionResolution, OperationOutcomeSummary, PendingInteraction,
        PermissionRequestParams, PlanInfo, PlanStatus,
    };

    fn new_test_hub() -> (Arc<SessionEventHub>, Arc<Mutex<Vec<SessionStatusSummary>>>) {
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let sink = emitted.clone();
        let hub = SessionEventHub::new(
            "ses_test".into(),
            1,
            Arc::new(AtomicU64::new(1)),
            Arc::new(move |summary| {
                sink.lock().push(summary);
            }),
        );
        (hub, emitted)
    }

    #[test]
    fn pending_blocks_keep_identity_and_first_event_order() {
        let (hub, _) = new_test_hub();
        let emit = |update| hub.publish(Some("op".into()), update);
        emit(SessionUpdate::OperationStarted {
            operation_id: "op".into(),
            kind: OperationKind::Prompt,
            prompt_id: Some("p".into()),
            started_at_ms: 0,
        });
        let text = |id: &str, text: &str| SessionUpdate::AssistantDelta {
            prompt_id: "p".into(),
            block_id: Some(id.into()),
            delta: AssistantDelta::Text { delta: text.into() },
        };
        let first = emit(text("r:text:0", "前"));
        let tool = emit(SessionUpdate::ToolStarted {
            prompt_id: "p".into(),
            tool_call_id: "call".into(),
            parent_tool_call_id: None,
            name: "read".into(),
            arguments: "{}".into(),
        });
        let second = emit(text("r:text:1", "后"));
        emit(text("r:text:0", "半段"));
        {
            let state = hub.state.lock();
            let op = state.active_operation.as_ref().unwrap();
            assert_eq!(op.pending_blocks.len(), 2);
            assert_eq!(op.pending_blocks[0].id, "r:text:0");
            assert_eq!(op.pending_blocks[0].sequence, first);
            assert_eq!(
                op.pending_blocks[0].delta,
                AssistantDelta::Text {
                    delta: "前半段".into()
                }
            );
            assert_eq!(op.pending_blocks[1].sequence, second);
            assert_eq!(op.active_tools[0].sequence, tool);
            assert!(first < tool && tool < second);
        }
        emit(SessionUpdate::GenerationRetry {
            prompt_id: "p".into(),
            message: "重试".into(),
            retry_in_ms: 1,
            attempt: None,
            max_attempts: None,
            reason: None,
        });
        assert!(
            hub.state
                .lock()
                .active_operation
                .as_ref()
                .unwrap()
                .pending_blocks
                .is_empty()
        );
        emit(text("r:text:2", "静默重连前的片段"));
        emit(SessionUpdate::GenerationDiscarded {
            prompt_id: "p".into(),
        });
        let state = hub.state.lock();
        let op = state.active_operation.as_ref().unwrap();
        assert!(op.retry_notice.is_none());
        assert!(op.pending_blocks.is_empty());
        assert!(op.pending_text.is_empty());
        assert_eq!(op.active_tools[0].sequence, tool);
    }

    #[test]
    fn status_summary_projects_waiting_kinds_browser_retry_and_outcome() {
        let (hub, emitted) = new_test_hub();

        // 1. 持久化异常结束态在冷同步时可映射为 last_outcome
        hub.sync_metadata(
            Some("标题".into()),
            Some(100),
            0,
            Some(FinishReason::MaxTurns),
            Some(95),
            None,
        );
        let summary = hub.status_summary().expect("未卸载会话应返回摘要");
        assert_eq!(summary.state, SessionRunState::Idle);
        assert_eq!(summary.active_operation_started_at_ms, None);
        assert_eq!(
            summary
                .last_outcome
                .as_ref()
                .and_then(|o| o.finish_reason.clone()),
            Some(FinishReason::MaxTurns)
        );
        assert_eq!(
            summary.last_outcome.as_ref().map(|o| o.phase),
            Some(OperationPhase::Completed)
        );

        // 2. 启动运行并进入重试子阶段
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::OperationStarted {
                operation_id: "op-1".into(),
                kind: OperationKind::Prompt,
                prompt_id: Some("p-1".into()),
                started_at_ms: 101,
            },
        );
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::GenerationRetry {
                prompt_id: "p-1".into(),
                message: "429".into(),
                retry_in_ms: 1000,
                attempt: Some(2),
                max_attempts: Some(4),
                reason: None,
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.state, SessionRunState::Running);
        assert_eq!(summary.active_operation_started_at_ms, Some(101));
        assert_eq!(summary.activity_kind, Some(SessionActivityKind::Retrying));
        assert_eq!(summary.retry_attempt, Some(2));
        assert_eq!(summary.retry_max_attempts, Some(4));

        // 2b. 供应商限流冷却与并发排队态必须在状态摘要里显式区分，不得退化为普通 Working
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::GenerationStarted {
                prompt_id: "p-1".into(),
            },
        );
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::ProviderWaiting {
                prompt_id: "p-1".into(),
                wait: Some(moc_protocol::methods::LiveProviderWait {
                    provider: "cpa-cx".into(),
                    kind: ProviderWaitKind::Cooldown,
                    wait_ms: Some(12_000),
                    in_flight: None,
                    limit: None,
                    message: "12.0s 后发送请求 · 供应商 cpa-cx 限流冷却中".into(),
                    at_ms: 102,
                }),
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(
            summary.activity_kind,
            Some(SessionActivityKind::RateLimited)
        );
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::ProviderWaiting {
                prompt_id: "p-1".into(),
                wait: Some(moc_protocol::methods::LiveProviderWait {
                    provider: "cpa-cx".into(),
                    kind: ProviderWaitKind::Concurrency,
                    wait_ms: None,
                    in_flight: Some(1),
                    limit: Some(1),
                    message: "供应商 cpa-cx 并发已达上限（1/1），正在排队等待发送请求".into(),
                    at_ms: 103,
                }),
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.activity_kind, Some(SessionActivityKind::Queued));
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::ProviderWaiting {
                prompt_id: "p-1".into(),
                wait: None,
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.activity_kind, Some(SessionActivityKind::Working));

        // 3. 浏览器暂停交回用户时进入 WaitingInteraction + waiting_kind = Browser
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::BrowserStateChanged {
                state: BrowserStateSnapshot {
                    session_id: "ses_test".into(),
                    active: true,
                    url: "https://example.com".into(),
                    title: "Login".into(),
                    viewport_width: 1280,
                    viewport_height: 720,
                    tab_count: 1,
                    tabs: Vec::new(),
                    control_mode: BrowserControlMode::WaitingForUser,
                    pause_reason: Some("请登录".into()),
                    cursor_state: BrowserCursorState::Idle,
                    last_action_label: None,
                    headless: false,
                    agent_busy: false,
                    agent_waiting_control: false,
                    console_error_count: 0,
                    network_error_count: 0,
                    is_loading: false,
                    can_go_back: false,
                    can_go_forward: false,
                    favicon: None,
                    security: moc_protocol::methods::BrowserSecurityLevel::Secure,
                    load_error: None,
                    page_theme: moc_protocol::methods::BrowserPageTheme::Light,
                    click_seq: 0,
                    scroll_direction: None,
                    step_started_at_ms: None,
                },
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.state, SessionRunState::WaitingInteraction);
        assert_eq!(summary.active_operation_started_at_ms, Some(101));
        assert_eq!(summary.waiting_kind, Some(SessionWaitingKind::Browser));
        assert!(summary.browser_waiting);

        // 4. 权限审批优先级高于浏览器等待
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::InteractionRequested {
                interaction: Box::new(PendingInteraction {
                    interaction_id: "perm-1".into(),
                    session_id: "ses_test".into(),
                    source_session_id: "ses_test".into(),
                    operation_id: "op-1".into(),
                    created_at_ms: 102,
                    payload: InteractionPayload::Permission {
                        params: PermissionRequestParams {
                            session_id: "ses_test".into(),
                            prompt_id: "p-1".into(),
                            request_id: "perm-1".into(),
                            tool_call_id: "tc-1".into(),
                            tool_name: "bash".into(),
                            title: "bash".into(),
                            body: None,
                            details: None,
                            diff: None,
                            dangerous: false,
                            options: Vec::new(),
                        },
                    },
                }),
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.waiting_kind, Some(SessionWaitingKind::Permission));
        assert_eq!(summary.pending_interactions, 1);

        // 交互还原时必须与同一条工具卡匹配，且不改变权限结算的原始请求。
        {
            hub.register_partner("ses_work");
            hub.relay_tool(
                "ses_work",
                &SessionUpdate::ToolStarted {
                    prompt_id: "child".into(),
                    tool_call_id: "tc-1".into(),
                    parent_tool_call_id: None,
                    name: "bash".into(),
                    arguments: "{}".into(),
                },
            );
            let state = hub.state.lock();
            let mut pending = state.pending_interactions[0].clone();
            pending.source_session_id = "ses_work".into();
            let mut op = state.active_operation.clone().unwrap();
            let mut raw = op.clone();
            state.display.snapshot(&mut raw, false);
            assert!(raw.active_tools.is_empty());
            state.display.snapshot(&mut op, true);
            state.display.interaction(&mut pending);
            let InteractionPayload::Permission { params } = pending.payload else {
                panic!()
            };
            assert_eq!(params.request_id, "perm-1");
            assert_eq!(params.session_id, "ses_test");
            assert_eq!(params.tool_call_id, op.active_tools[0].tool_call_id);
            assert_ne!(params.tool_call_id, "tc-1");
        }

        // 5. 计划提交不会在 sync_metadata 后重复累加
        hub.sync_metadata(None, None, 1, None, None, None);
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::PlanSubmitted {
                plan: PlanInfo {
                    plan_id: "plan-1".into(),
                    title: "Plan".into(),
                    path: "local://plan-1.md".into(),
                    markdown: "# Plan".into(),
                    status: PlanStatus::Submitted,
                    version: 1,
                    previous_plan_id: None,
                    annotations: Vec::new(),
                },
            },
        );
        assert_eq!(hub.status_summary().unwrap().pending_plans, 1);

        hub.publish(
            Some("op-1".into()),
            SessionUpdate::InteractionResolved {
                interaction_id: "perm-1".into(),
                operation_id: "op-1".into(),
                source_session_id: "ses_test".into(),
                resolution: InteractionResolution::Dismissed,
            },
        );
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::BrowserStateChanged {
                state: BrowserStateSnapshot {
                    session_id: "ses_test".into(),
                    active: true,
                    url: "https://example.com".into(),
                    title: "Login".into(),
                    viewport_width: 1280,
                    viewport_height: 720,
                    tab_count: 1,
                    tabs: Vec::new(),
                    control_mode: BrowserControlMode::Agent,
                    pause_reason: None,
                    cursor_state: BrowserCursorState::Idle,
                    last_action_label: None,
                    headless: false,
                    agent_busy: false,
                    agent_waiting_control: false,
                    console_error_count: 0,
                    network_error_count: 0,
                    is_loading: false,
                    can_go_back: false,
                    can_go_forward: false,
                    favicon: None,
                    security: moc_protocol::methods::BrowserSecurityLevel::Secure,
                    load_error: None,
                    page_theme: moc_protocol::methods::BrowserPageTheme::Light,
                    click_seq: 0,
                    scroll_direction: None,
                    step_started_at_ms: None,
                },
            },
        );

        // 6. 最终操作失败时写入 last_outcome 并广播给全局订阅者
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: "op-1".into(),
                    kind: OperationKind::Prompt,
                    phase: OperationPhase::Failed,
                    prompt_id: Some("p-1".into()),
                    finished_at_ms: 200,
                    finish_reason: None,
                    error: Some("upstream 500".into()),
                },
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.active_operation_started_at_ms, None);
        assert_eq!(
            summary.last_outcome.as_ref().map(|o| o.phase),
            Some(OperationPhase::Failed)
        );
        assert_eq!(
            summary
                .last_outcome
                .as_ref()
                .and_then(|o| o.error.as_deref()),
            Some("upstream 500")
        );
        assert!(!emitted.lock().is_empty());
    }

    #[test]
    fn hub_tracks_root_swarm_status_without_overriding_run_state() {
        use moc_protocol::methods::SwarmPulse;

        let (hub, emitted) = new_test_hub();
        let make =
            |root_id: &str, revision: u64, phase: SwarmPhase, paused: bool, pulse| SwarmSummary {
                root_id: root_id.into(),
                swarm_id: "sw_1".into(),
                phase,
                title: "demo".into(),
                revision,
                version: 1,
                head: 0,
                paused,
                automatic: false,
                pulse,
            };

        // 非根会话忽略 SwarmChanged
        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "other_root",
                    1,
                    SwarmPhase::Running,
                    false,
                    SwarmPulse {
                        members: 5,
                        working: 2,
                        queued: 0,
                        interrupted: 0,
                        workers: Some(4),
                    },
                ),
            },
        );
        assert!(hub.status_summary().unwrap().swarm.is_none());

        // 协调者空闲时，根会话仅写入 swarm 投影，state 仍保持 Idle
        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "ses_test",
                    2,
                    SwarmPhase::Running,
                    false,
                    SwarmPulse {
                        members: 5,
                        working: 2,
                        queued: 0,
                        interrupted: 0,
                        workers: Some(4),
                    },
                ),
            },
        );
        let summary = hub.status_summary().unwrap();
        assert_eq!(summary.state, SessionRunState::Idle);
        let swarm = summary.swarm.expect("root swarm should be tracked");
        assert_eq!(swarm.phase, SwarmPhase::Running);
        assert_eq!(swarm.pulse.working, 2);
        assert_eq!(swarm.pulse.members, 5);
        assert!(!emitted.lock().is_empty());

        // 旧 revision 不覆盖；同 revision 的 pulse 变更仍会更新
        emitted.lock().clear();
        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "ses_test",
                    1,
                    SwarmPhase::Running,
                    false,
                    SwarmPulse {
                        members: 5,
                        working: 1,
                        queued: 0,
                        interrupted: 0,
                        workers: Some(4),
                    },
                ),
            },
        );
        assert_eq!(
            hub.status_summary().unwrap().swarm.unwrap().pulse.working,
            2
        );
        assert!(emitted.lock().is_empty());

        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "ses_test",
                    2,
                    SwarmPhase::Running,
                    false,
                    SwarmPulse {
                        members: 5,
                        working: 1,
                        queued: 0,
                        interrupted: 0,
                        workers: Some(4),
                    },
                ),
            },
        );
        assert_eq!(
            hub.status_summary().unwrap().swarm.unwrap().pulse.working,
            1
        );
        assert_eq!(emitted.lock().len(), 1);

        // Complete 且无活动/中断成员或 Off 时清空侧栏蜂群投影
        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "ses_test",
                    3,
                    SwarmPhase::Complete,
                    false,
                    SwarmPulse::default(),
                ),
            },
        );
        assert!(hub.status_summary().unwrap().swarm.is_none());

        hub.publish(
            None,
            SessionUpdate::SwarmChanged {
                summary: make(
                    "ses_test",
                    4,
                    SwarmPhase::Running,
                    true,
                    SwarmPulse {
                        members: 5,
                        working: 0,
                        queued: 0,
                        interrupted: 1,
                        workers: Some(4),
                    },
                ),
            },
        );
        assert!(hub.status_summary().unwrap().swarm.is_some());
        hub.sync_swarm(None);
        assert!(hub.status_summary().unwrap().swarm.is_none());
    }

    #[test]
    fn cold_swarm_status_mirrors_recovery_unless_externally_locked() {
        use moc_protocol::methods::SwarmPulse;
        let running = SessionSwarmStatus {
            phase: SwarmPhase::Running,
            paused: false,
            pulse: SwarmPulse {
                members: 5,
                working: 2,
                queued: 1,
                interrupted: 0,
                workers: Some(4),
            },
        };
        assert_eq!(
            cold_swarm_status(Some(running.clone()), false),
            Some(SessionSwarmStatus {
                phase: SwarmPhase::Running,
                paused: true,
                pulse: SwarmPulse {
                    members: 5,
                    working: 0,
                    queued: 0,
                    interrupted: 3,
                    workers: Some(4),
                },
            })
        );
        // 外部进程持写锁时保留原始运行态，不误报为中断。
        assert_eq!(
            cold_swarm_status(Some(running), true)
                .unwrap()
                .pulse
                .working,
            2
        );

        // Running 态且仍有活跃非辅助工蜂时，即便全员空闲重启后也须标记 paused=true。
        let idle_running = SessionSwarmStatus {
            phase: SwarmPhase::Running,
            paused: false,
            pulse: SwarmPulse {
                members: 3,
                working: 0,
                queued: 0,
                interrupted: 0,
                workers: Some(2),
            },
        };
        assert!(cold_swarm_status(Some(idle_running), false).unwrap().paused);

        // 全部非辅助工蜂已移除（含仅剩协调者或协调者+监控员）时，冷列表不得伪造 paused=true。
        let empty_workers_with_monitor = SessionSwarmStatus {
            phase: SwarmPhase::Running,
            paused: false,
            pulse: SwarmPulse {
                members: 2,
                working: 0,
                queued: 0,
                interrupted: 0,
                workers: Some(0),
            },
        };
        assert!(
            !cold_swarm_status(Some(empty_workers_with_monitor), false)
                .unwrap()
                .paused
        );
        let legacy_coordinator_only = SessionSwarmStatus {
            phase: SwarmPhase::Running,
            paused: false,
            pulse: SwarmPulse {
                members: 1,
                working: 0,
                queued: 0,
                interrupted: 0,
                workers: None,
            },
        };
        assert!(
            !cold_swarm_status(Some(legacy_coordinator_only), false)
                .unwrap()
                .paused
        );

        // Complete 且仍有中断成员时保留告警，静默 Complete 返回 None；在途协调者折算为中断暂停。
        let complete_interrupted = SessionSwarmStatus {
            phase: SwarmPhase::Complete,
            paused: false,
            pulse: SwarmPulse {
                members: 3,
                working: 0,
                queued: 0,
                interrupted: 1,
                workers: Some(2),
            },
        };
        assert_eq!(
            cold_swarm_status(Some(complete_interrupted.clone()), false),
            Some(complete_interrupted)
        );
        let complete_inflight = SessionSwarmStatus {
            phase: SwarmPhase::Complete,
            paused: false,
            pulse: SwarmPulse {
                members: 2,
                working: 1,
                queued: 0,
                interrupted: 0,
                workers: Some(1),
            },
        };
        assert_eq!(
            cold_swarm_status(Some(complete_inflight), false),
            Some(SessionSwarmStatus {
                phase: SwarmPhase::Complete,
                paused: true,
                pulse: SwarmPulse {
                    members: 2,
                    working: 0,
                    queued: 0,
                    interrupted: 1,
                    workers: Some(1),
                },
            })
        );
        assert_eq!(
            cold_swarm_status(
                Some(SessionSwarmStatus {
                    phase: SwarmPhase::Complete,
                    paused: false,
                    pulse: SwarmPulse::default(),
                }),
                false
            ),
            None
        );
    }

    #[test]
    fn unhydrated_hub_suppresses_empty_broadcasts_and_preserves_cold_swarm_before_sync() {
        use moc_protocol::methods::SwarmPulse;

        let (hub, emitted) = new_test_hub();
        let entry = hub.status_summary_entry().expect("新建 hub 应返回条目");
        assert!(!entry.metadata_synced);
        assert!(!entry.outcome_synced);
        assert!(!entry.swarm_synced);

        // 未预热的 hub 收到与侧栏状态无关的配置变更时，不得广播空壳摘要冲掉前端已读消隐。
        hub.publish(None, SessionUpdate::FastModeChanged { enabled: true });
        hub.publish(
            None,
            SessionUpdate::ModelChanged {
                model: "p/m2".into(),
            },
        );
        assert!(emitted.lock().is_empty());

        // sync_metadata 可带入精确终态时间戳与冷蜂群兜底，在 sync_swarm 到达前不会丢失 swarm。
        let cold_paused = SessionSwarmStatus {
            phase: SwarmPhase::Running,
            paused: true,
            pulse: SwarmPulse {
                members: 3,
                working: 0,
                queued: 0,
                interrupted: 0,
                workers: Some(2),
            },
        };
        hub.sync_metadata(
            Some("标题".into()),
            Some(500),
            0,
            Some(FinishReason::Other("error".into())),
            Some(120),
            Some(cold_paused.clone()),
        );
        let hydrated = hub.status_summary_entry().unwrap();
        assert!(hydrated.metadata_synced);
        assert!(hydrated.outcome_synced);
        assert!(!hydrated.swarm_synced);
        assert_eq!(hydrated.summary.swarm, Some(cold_paused));
        assert_eq!(
            hydrated
                .summary
                .last_outcome
                .as_ref()
                .and_then(|o| o.finished_at_ms),
            Some(120)
        );
    }

    #[test]
    fn recreated_hub_after_unload_keeps_monotonic_status_version() {
        let versions = Arc::new(AtomicU64::new(1));
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let make_hub = |epoch: u64| {
            let sink = emitted.clone();
            SessionEventHub::new(
                "ses_evict".into(),
                epoch,
                Arc::clone(&versions),
                Arc::new(move |summary| sink.lock().push(summary)),
            )
        };

        // 首代 hub 完成一次提示后被空闲维护或 session/unload 卸载，广播高版本 Idle。
        let hub1 = make_hub(1);
        hub1.publish(
            Some("op-1".into()),
            SessionUpdate::OperationStarted {
                operation_id: "op-1".into(),
                kind: OperationKind::Prompt,
                prompt_id: Some("p-1".into()),
                started_at_ms: 10,
            },
        );
        hub1.publish(
            Some("op-1".into()),
            SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: "op-1".into(),
                    kind: OperationKind::Prompt,
                    phase: OperationPhase::Completed,
                    prompt_id: Some("p-1".into()),
                    finished_at_ms: 20,
                    finish_reason: Some(FinishReason::Stop),
                    error: None,
                },
            },
        );
        hub1.mark_unloaded(false);
        let unloaded = emitted
            .lock()
            .last()
            .cloned()
            .expect("卸载时应广播 Idle 摘要");
        assert_eq!(unloaded.state, SessionRunState::Idle);

        // 重建第二代 hub 后，初始摘要与新运行态广播的版本号都必须严格大于卸载前版本。
        let hub2 = make_hub(2);
        let initial = hub2.status_summary().expect("新建 hub 应返回摘要");
        assert!(initial.version > unloaded.version);

        hub2.publish(
            Some("op-2".into()),
            SessionUpdate::OperationStarted {
                operation_id: "op-2".into(),
                kind: OperationKind::Prompt,
                prompt_id: Some("p-2".into()),
                started_at_ms: 30,
            },
        );
        let running = emitted
            .lock()
            .last()
            .cloned()
            .expect("重启运行应广播 Running 摘要");
        assert_eq!(running.state, SessionRunState::Running);
        assert!(running.version > initial.version);
        assert!(running.version > unloaded.version);
    }

    #[tokio::test]
    async fn subscriber_queue_wait_flushed_tracks_emitted_seq_and_close() {
        let queue = Arc::new(SubscriberQueue::new());
        let sample = |seq| SessionUpdateParams {
            session_id: "ses_flush".into(),
            subscription_id: "sub_1".into(),
            epoch: 1,
            seq,
            operation_id: None,
            update: SessionUpdate::ContextCompactionStarted,
        };
        assert!(queue.try_push(sample(1), 64));
        assert!(queue.try_push(sample(2), 64));

        // 未完成 emit 前 wait_flushed 必须等待；推进到 1 仍不放行，到 2 立即返回。
        let waiter = {
            let queue = Arc::clone(&queue);
            tokio::spawn(async move { queue.wait_flushed(2).await })
        };
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        queue.mark_emitted(1);
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        queue.mark_emitted(2);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("mark_emitted(2) 后应立即唤醒")
            .expect("waiter 不 panic");

        // 队列关闭时等待者应立即退出，不挂起。
        let closed_waiter = {
            let queue = Arc::clone(&queue);
            tokio::spawn(async move { queue.wait_flushed(3).await })
        };
        tokio::task::yield_now().await;
        assert!(!closed_waiter.is_finished());
        queue.close();
        tokio::time::timeout(Duration::from_secs(1), closed_waiter)
            .await
            .expect("close 后应立即唤醒")
            .expect("waiter 不 panic");
    }

    #[test]
    fn relayed_retry_notice_is_unified_only_and_clears_on_recovery() {
        let hub = SessionEventHub::new(
            "ses_lead".into(),
            1,
            Arc::new(AtomicU64::new(1)),
            Arc::new(|_| {}),
        );
        hub.register_partner("ses_sk");
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::OperationStarted {
                operation_id: "op-1".into(),
                kind: OperationKind::Prompt,
                prompt_id: Some("p-1".into()),
                started_at_ms: 1,
            },
        );
        let retry = SessionUpdate::GenerationRetry {
            prompt_id: "sk-p".into(),
            message: "retrying partner".into(),
            retry_in_ms: 100,
            attempt: Some(1),
            max_attempts: Some(3),
            reason: Some("503".into()),
        };
        hub.relay_tool("ses_sk", &retry);
        {
            let state = hub.state.lock();
            assert!(
                state
                    .active_operation
                    .as_ref()
                    .unwrap()
                    .guard_notice
                    .is_none()
            );
            assert_eq!(
                state.relayed_guard_notice.as_ref().unwrap().message,
                "retrying partner"
            );
        }
        // 搭档开始新生成后，中继重试提示应立即清理。
        hub.relay_tool(
            "ses_sk",
            &SessionUpdate::GenerationStarted {
                prompt_id: "sk-p".into(),
            },
        );
        assert!(hub.state.lock().relayed_guard_notice.is_none());
        // 搭档开始工具也会清理中继重试提示。
        hub.relay_tool("ses_sk", &retry);
        assert!(hub.state.lock().relayed_guard_notice.is_some());
        hub.relay_tool(
            "ses_sk",
            &SessionUpdate::ToolStarted {
                prompt_id: "sk-p".into(),
                tool_call_id: "tc-2".into(),
                parent_tool_call_id: None,
                name: "bash".into(),
                arguments: "{}".into(),
            },
        );
        assert!(hub.state.lock().relayed_guard_notice.is_none());
        // 主回合存在非瞬态提示时，中继重试不得覆盖它。
        hub.publish(
            Some("op-1".into()),
            SessionUpdate::GuardNotice {
                prompt_id: "p-1".into(),
                message: "lead fatal".into(),
                terminal: true,
                transient: false,
            },
        );
        hub.relay_tool("ses_sk", &retry);
        let state = hub.state.lock();
        assert!(state.relayed_guard_notice.is_none());
        assert_eq!(
            state
                .active_operation
                .as_ref()
                .unwrap()
                .guard_notice
                .as_ref()
                .unwrap()
                .message,
            "lead fatal"
        );
    }
}
