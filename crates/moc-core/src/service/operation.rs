//! Core 托管操作的同步准入注册表、原子续跑交接与连接无关的 `OperationContext`。

use std::collections::HashMap;
use std::sync::Arc;

use moc_protocol::methods::SessionUpdate;
use moc_protocol::{Admission, AdmittedOperation, RpcError, RpcErrorCode};
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::events::SessionEventHub;

/// 同一会话允许并发执行的旁路问答上限（单会话单飞，避免旁路流冲突）。
const MAX_CONCURRENT_BTW_PER_SESSION: usize = 1;

/// 客户端交互与 UI 能力快照（随在线控制连接动态刷新，断连时保留最近一次快照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientCapabilitySnapshot {
    /// 首次准入时的来源，不能随其他控制端的能力改变。
    pub review_origin: bool,
    pub ask_requests: bool,
    pub permission_requests: bool,
    pub frontend: String,
    pub web_widgets: bool,
}

impl Default for ClientCapabilitySnapshot {
    fn default() -> Self {
        Self {
            review_origin: false,
            ask_requests: false,
            permission_requests: false,
            frontend: "moc-core".into(),
            web_widgets: false,
        }
    }
}

/// Core 托管操作的准入通道类型：主会话单飞槽位或旁路问答槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OperationAdmission {
    Main,
    Btw { request_id: u64 },
}

/// 重跑输入不等于人工授权。一次人工操作及它恢复的后代共享同一份限流范围集合。
#[derive(Clone, Default)]
pub(crate) enum Recovery {
    #[default]
    Internal,
    Manual {
        seen: Arc<parking_lot::Mutex<std::collections::HashSet<crate::concurrency::RateKey>>>,
        burst: bool,
    },
    Probe {
        owner: String,
        deadline: tokio::time::Instant,
    },
}

impl Recovery {
    pub(crate) fn manual() -> Self {
        Self::Manual {
            seen: Default::default(),
            burst: false,
        }
    }

    pub(crate) fn deadline(&self) -> Option<tokio::time::Instant> {
        match self {
            Self::Probe { deadline, .. } => Some(*deadline),
            _ => None,
        }
    }

    pub(crate) fn for_children(&self, batch: bool) -> Self {
        match self {
            Self::Manual { seen, burst } => Self::Manual {
                seen: seen.clone(),
                burst: *burst || batch,
            },
            Self::Internal | Self::Probe { .. } => Self::Internal,
        }
    }

    pub(crate) fn authorize(
        &self,
        inner: &super::CoreInner,
        key: &crate::concurrency::RateKey,
        burst: bool,
    ) {
        let Self::Manual { seen, burst: batch } = self else {
            return;
        };
        let mut seen = seen.lock();
        let gate = inner.provider_gate(&key.provider_id);
        if seen.insert(key.clone()) {
            gate.clear_recovery_block(&key.scope);
        }
        if burst || *batch {
            gate.enable_burst_pacing(&key.scope, std::time::Duration::from_secs(10));
        }
    }
}
/// Core 内部操作执行上下文：完全解耦于发起连接的 `RequestContext` 与 `UpdateSink`。
#[derive(Clone)]
pub(crate) struct OperationContext {
    pub approval: crate::service::approval::Call,
    pub operation_id: String,
    pub session_id: String,
    pub cancel: CancellationToken,
    pub capabilities: ClientCapabilitySnapshot,
    pub events: Arc<SessionEventHub>,
    pub(crate) recovery: Recovery,
    /// 仅 Fusion 搭档的真实工具活动投影到主会话，普通子代理不挂载。
    pub(crate) tool_display: Option<Arc<SessionEventHub>>,
    /// 本次提示为计划审查或自动修订时，向父会话同步进度摘要。
    pub(crate) review: Option<Arc<super::prompt::review::Progress>>,
    /// 已按根会话媒体边界投影，不再解析引用或技能。
    pub(crate) managed_input: Option<Arc<moc_llm::Message>>,
    pub interaction_observer: Option<UnboundedSender<(bool, Instant)>>,
}

impl OperationContext {
    pub(crate) fn new(
        operation_id: String,
        session_id: String,
        cancel: CancellationToken,
        capabilities: ClientCapabilitySnapshot,
        events: Arc<SessionEventHub>,
    ) -> Self {
        Self {
            approval: Default::default(),
            operation_id,
            session_id,
            cancel,
            capabilities,
            events,
            recovery: Recovery::Internal,
            tool_display: None,
            review: None,
            managed_input: None,
            interaction_observer: None,
        }
    }

    /// 同步向本会话事件中心发布事件；绝不因前端断连失败。
    pub(crate) fn emit(&self, update: SessionUpdate) -> u64 {
        if let Some(progress) = &self.review {
            progress.observe(&update);
        }
        if let Some(parent) = &self.tool_display {
            parent.relay_tool(&self.session_id, &update);
        }
        self.events.publish(Some(self.operation_id.clone()), update)
    }

    /// 派生带独立子取消令牌的上下文（如 `PromptGuard` 或 PTC 子调用）。
    pub(crate) fn with_cancel(&self, cancel: CancellationToken) -> Self {
        let mut next = self.clone();
        next.cancel = cancel;
        next
    }

    /// 绑定用户交互等待观察器（PTC `ExecutionClock` 用来在等待用户回答期间暂停脚本计时）。
    pub(crate) fn with_interaction_observer(
        &self,
        observer: UnboundedSender<(bool, Instant)>,
    ) -> Self {
        let mut next = self.clone();
        next.interaction_observer = Some(observer);
        next
    }
}

struct ActiveMainOp {
    operation_id: String,
    cancel: CancellationToken,
    interrupted: bool,
    // 只有确实存在待交付消息时才分配通道，槽位释放或交接都会关闭旧发送端。
    released: Option<tokio::sync::watch::Sender<()>>,
}

struct ActiveBtwOp {
    operation_id: String,
    request_id: u64,
    cancel: CancellationToken,
}

struct ActiveSkillsOp {
    operation_id: String,
    session_id: Option<String>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct RegistryInner {
    restarting: bool,
    closing: std::collections::HashSet<String>,
    last_main: HashMap<String, String>,
    main_ops: HashMap<String, ActiveMainOp>,
    btw_ops: HashMap<String, HashMap<String, ActiveBtwOp>>,
    skills_op: Option<ActiveSkillsOp>,
    /// 控制端声明存在本地待发排队项的连接集合；非空期间 Core 暂停自动续跑交接。
    continuation_holds: HashMap<String, std::collections::HashSet<u64>>,
}

/// Core 同步操作注册表：供协议读循环同步准入、跨连接取消路由与原子续跑交接共用。
#[derive(Default)]
pub(crate) struct OperationRegistry {
    inner: Mutex<RegistryInner>,
    pub(super) core: std::sync::OnceLock<std::sync::Weak<super::CoreInner>>,
}

/// 生命周期操作跨异步清理持有准入保留，不能把解锁与下一次启动交错。
pub(crate) struct Closing<'a>(&'a OperationRegistry, &'a str);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.inner.lock().closing.remove(self.1);
    }
}

impl OperationRegistry {
    /// 与所有操作的准入共用一把锁，防止检查空闲后从另一个标签页抢入提示。
    pub(super) fn restart_activity(&self, reserve: bool) -> usize {
        let mut inner = self.inner.lock();
        let active = inner.main_ops.len()
            + inner.btw_ops.values().map(HashMap::len).sum::<usize>()
            + usize::from(
                inner
                    .skills_op
                    .as_ref()
                    .is_some_and(|op| op.session_id.is_none()),
            )
            + inner.closing.len()
            + usize::from(inner.restarting);
        if reserve && active == 0 {
            inner.restarting = true;
        }
        active
    }
    pub(crate) fn close_idle<'a>(&'a self, sid: &'a str) -> Result<Closing<'a>, RpcError> {
        let mut inner = self.inner.lock();
        if inner.restarting
            || inner.main_ops.contains_key(sid)
            || inner.btw_ops.get(sid).is_some_and(|ops| !ops.is_empty())
            || !inner.closing.insert(sid.to_owned())
        {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        Ok(Closing(self, sid))
    }

    // 在注册表锁内发布，保证真正释放与下一次准入按序可见，不为未附着的会话创建事件中心。
    fn slot_changed(&self, sid: &str, id: Option<&str>) {
        if let Some(core) = self.core.get().and_then(std::sync::Weak::upgrade)
            && let Some(hub) = core.session_hub_if_present(sid)
        {
            hub.publish(
                None,
                SessionUpdate::MainSlotChanged {
                    operation_id: id.map(str::to_owned),
                },
            );
        }
    }
}

/// 槽位守卫：持有一个已准入操作的释放责任，支持 `disarm()` 移交或原子交接。
pub(crate) struct OperationGuard {
    pub operation_id: String,
    pub cancel: CancellationToken,
    inner: AdmittedOperation,
}

impl OperationGuard {
    pub(crate) fn from_admitted(admitted: AdmittedOperation) -> Self {
        let operation_id = admitted.operation_id.clone();
        let cancel = admitted.cancel.clone();
        Self {
            operation_id,
            cancel,
            inner: admitted,
        }
    }

    pub(crate) fn new(
        operation_id: String,
        cancel: CancellationToken,
        release: impl FnOnce() + Send + 'static,
    ) -> Self {
        let inner = AdmittedOperation::new(operation_id.clone(), cancel.clone(), release);
        Self {
            operation_id,
            cancel,
            inner,
        }
    }

    pub(crate) fn into_admitted(self) -> AdmittedOperation {
        self.inner
    }

    /// 解除守卫的自动释放（在已通过 `handoff_main_op` 原子替换槽位后调用）。
    pub(crate) fn disarm(&mut self) {
        self.inner.disarm();
    }
}

impl OperationRegistry {
    /// 同步准入主会话操作（供协议读循环 `admit_operation` 调用）。
    pub(crate) fn admit_main_rpc(
        self: &Arc<Self>,
        session_id: String,
        shutdown: &CancellationToken,
    ) -> Admission {
        match self.try_admit_main_internal(session_id, shutdown) {
            Ok(guard) => Admission::Admitted(guard.into_admitted()),
            Err(error) if error.code == RpcErrorCode::SessionBusy.code() => Admission::Busy,
            Err(_) => Admission::NotOperation,
        }
    }

    /// 同步准入主会话操作（供 Core 内部后台唤醒/续跑调用，返回 RAII `OperationGuard`）。
    pub(crate) fn try_admit_main_internal(
        self: &Arc<Self>,
        session_id: String,
        shutdown: &CancellationToken,
    ) -> Result<OperationGuard, RpcError> {
        self.try_admit_main_with_cancel(session_id, shutdown.child_token(), shutdown)
    }

    /// 同步准入主会话操作并绑定调用方提供的取消令牌（供子代理复用父级 取消树）。
    pub(crate) fn try_admit_main_with_cancel(
        self: &Arc<Self>,
        session_id: String,
        cancel: CancellationToken,
        shutdown: &CancellationToken,
    ) -> Result<OperationGuard, RpcError> {
        self.admit_after(session_id, cancel, shutdown, None)
    }

    /// 迟到入队只能紧接指定操作；检查与取得主槽在同一临界区。
    pub(crate) fn admit_after(
        self: &Arc<Self>,
        session_id: String,
        cancel: CancellationToken,
        shutdown: &CancellationToken,
        predecessor: Option<&str>,
    ) -> Result<OperationGuard, RpcError> {
        if shutdown.is_cancelled() {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        let mut inner = self.inner.lock();
        if inner.restarting
            || shutdown.is_cancelled()
            || predecessor.is_some_and(|id| {
                inner
                    .last_main
                    .get(&session_id)
                    .is_none_or(|last| last != id)
            })
        {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        if inner
            .skills_op
            .as_ref()
            .is_some_and(|op| op.session_id.as_deref() == Some(session_id.as_str()))
        {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        if inner.closing.contains(&session_id) || inner.main_ops.contains_key(&session_id) {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        let operation_id = format!("op_{}", crate::ids::entry_id());
        inner.main_ops.insert(
            session_id.clone(),
            ActiveMainOp {
                operation_id: operation_id.clone(),
                cancel: cancel.clone(),
                released: None,
                interrupted: false,
            },
        );
        inner
            .last_main
            .insert(session_id.clone(), operation_id.clone());
        self.slot_changed(&session_id, Some(&operation_id));
        drop(inner);

        let registry = Arc::clone(self);
        let release_sid = session_id;
        let release_op = operation_id.clone();
        Ok(OperationGuard::new(operation_id, cancel, move || {
            registry.release_main(&release_sid, &release_op);
        }))
    }

    /// 在不释放主操作槽的前提下，把 `old_guard` 原子交接为同一会话的下一个主操作。
    ///
    /// 调用后 `old_guard` 被 `disarm()`，外部请求在交接窗口内不可能插队。
    pub(crate) fn handoff_main_op(
        self: &Arc<Self>,
        session_id: String,
        old_guard: &mut OperationGuard,
        shutdown: &CancellationToken,
    ) -> Result<OperationGuard, RpcError> {
        self.replace_main(session_id, old_guard, shutdown, None)
    }

    pub(crate) fn handoff_checked(
        self: &Arc<Self>,
        session_id: String,
        old_guard: &mut OperationGuard,
        shutdown: &CancellationToken,
        interrupt: bool,
    ) -> Result<OperationGuard, RpcError> {
        self.replace_main(session_id, old_guard, shutdown, Some(interrupt))
    }

    fn replace_main(
        self: &Arc<Self>,
        session_id: String,
        old_guard: &mut OperationGuard,
        shutdown: &CancellationToken,
        expected_interrupt: Option<bool>,
    ) -> Result<OperationGuard, RpcError> {
        if shutdown.is_cancelled() {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        let operation_id = format!("op_{}", crate::ids::entry_id());
        let cancel = shutdown.child_token();
        {
            let mut inner = self.inner.lock();
            if inner.main_ops.get(&session_id).is_none_or(|op| {
                op.operation_id != old_guard.operation_id
                    || expected_interrupt.is_some_and(|interrupt| {
                        if interrupt {
                            !op.interrupted
                        } else {
                            op.cancel.is_cancelled()
                        }
                    })
            }) || shutdown.is_cancelled()
            {
                return Err(RpcError::of(RpcErrorCode::RequestCancelled));
            }
            inner.main_ops.insert(
                session_id.clone(),
                ActiveMainOp {
                    operation_id: operation_id.clone(),
                    cancel: cancel.clone(),
                    released: None,
                    interrupted: false,
                },
            );
            inner
                .last_main
                .insert(session_id.clone(), operation_id.clone());
            self.slot_changed(&session_id, Some(&operation_id));
        }
        old_guard.disarm();
        let registry = Arc::clone(self);
        let release_sid = session_id;
        let release_op = operation_id.clone();
        Ok(OperationGuard::new(operation_id, cancel, move || {
            registry.release_main(&release_sid, &release_op);
        }))
    }

    /// 同步准入旁路问答操作（与主操作并行，不互斥）。
    pub(crate) fn try_admit_btw_internal(
        self: &Arc<Self>,
        session_id: String,
        request_id: u64,
        shutdown: &CancellationToken,
    ) -> Result<OperationGuard, RpcError> {
        if shutdown.is_cancelled() {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        let mut inner = self.inner.lock();
        if inner.restarting || inner.closing.contains(&session_id) {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        let bucket = inner.btw_ops.entry(session_id.clone()).or_default();
        if bucket.len() >= MAX_CONCURRENT_BTW_PER_SESSION
            || bucket.values().any(|op| op.request_id == request_id)
        {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        let operation_id = format!("btw_{}", crate::ids::entry_id());
        let cancel = shutdown.child_token();
        bucket.insert(
            operation_id.clone(),
            ActiveBtwOp {
                operation_id: operation_id.clone(),
                request_id,
                cancel: cancel.clone(),
            },
        );
        drop(inner);

        let registry = Arc::clone(self);
        let release_sid = session_id;
        let release_op = operation_id.clone();
        Ok(OperationGuard::new(operation_id, cancel, move || {
            registry.release_btw(&release_sid, &release_op);
        }))
    }

    /// 同步准入旁路问答操作（供协议读循环调用）。
    pub(crate) fn admit_btw_rpc(
        self: &Arc<Self>,
        session_id: String,
        request_id: u64,
        shutdown: &CancellationToken,
    ) -> Admission {
        match self.try_admit_btw_internal(session_id, request_id, shutdown) {
            Ok(guard) => Admission::Admitted(guard.into_admitted()),
            Err(error) if error.code == RpcErrorCode::SessionBusy.code() => Admission::Busy,
            Err(_) => Admission::NotOperation,
        }
    }

    /// 同步准入进程级全局 `skills/compact`（全局单飞；若绑定会话，同时与该会话主操作互斥）。
    pub(crate) fn try_admit_skills_internal(
        self: &Arc<Self>,
        session_id: Option<String>,
        shutdown: &CancellationToken,
    ) -> Result<OperationGuard, RpcError> {
        if shutdown.is_cancelled() {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        let mut inner = self.inner.lock();
        if inner.restarting || inner.skills_op.is_some() {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        if let Some(sid) = session_id.as_deref()
            && (inner.closing.contains(sid) || inner.main_ops.contains_key(sid))
        {
            return Err(RpcError::of(RpcErrorCode::SessionBusy));
        }
        let operation_id = format!("skills_{}", crate::ids::entry_id());
        let cancel = shutdown.child_token();
        inner.skills_op = Some(ActiveSkillsOp {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            cancel: cancel.clone(),
        });
        if let Some(sid) = &session_id {
            inner.main_ops.insert(
                sid.clone(),
                ActiveMainOp {
                    operation_id: operation_id.clone(),
                    cancel: cancel.clone(),
                    released: None,
                    interrupted: false,
                },
            );
            inner.last_main.insert(sid.clone(), operation_id.clone());
            self.slot_changed(sid, Some(&operation_id));
        }
        drop(inner);

        let registry = Arc::clone(self);
        let release_sid = session_id;
        let release_op = operation_id.clone();
        Ok(OperationGuard::new(operation_id, cancel, move || {
            registry.release_skills(release_sid.as_deref(), &release_op);
        }))
    }

    /// 同步准入进程级全局 `skills/compact`（供协议读循环调用）。
    pub(crate) fn admit_skills_rpc(
        self: &Arc<Self>,
        session_id: Option<String>,
        shutdown: &CancellationToken,
    ) -> Admission {
        match self.try_admit_skills_internal(session_id, shutdown) {
            Ok(guard) => Admission::Admitted(guard.into_admitted()),
            Err(error) if error.code == RpcErrorCode::SessionBusy.code() => Admission::Busy,
            Err(_) => Admission::NotOperation,
        }
    }

    /// `session/steer` 准入检查：全局 `skills/compact` 占用该会话时拒绝。
    pub(crate) fn check_steer(&self, session_id: &str) -> Admission {
        let inner = self.inner.lock();
        if inner
            .skills_op
            .as_ref()
            .is_some_and(|op| op.session_id.as_deref() == Some(session_id))
        {
            return Admission::Busy;
        }
        Admission::NotOperation
    }

    pub(crate) fn interrupt(&self, sid: &str, operation_id: &str) -> bool {
        let mut inner = self.inner.lock();
        if let Some(op) = inner.main_ops.get_mut(sid)
            && op.operation_id == operation_id
            && !op.cancel.is_cancelled()
        {
            op.interrupted = true;
            op.cancel.cancel();
            return true;
        }
        false
    }
    /// 取消指定会话的主操作（若指定 `operation_id`，仅在匹配时取消，防迟到取消误杀新操作）。
    pub(crate) fn cancel_main(&self, session_id: &str, operation_id: Option<&str>) -> bool {
        let mut inner = self.inner.lock();
        if let Some(op) = inner.main_ops.get_mut(session_id)
            && operation_id.is_none_or(|id| id == op.operation_id)
        {
            op.interrupted = false;
            op.cancel.cancel();
            return true;
        }
        if let Some(op) = &inner.skills_op
            && op.session_id.as_deref() == Some(session_id)
            && operation_id.is_none_or(|id| id == op.operation_id)
        {
            op.cancel.cancel();
            return true;
        }
        false
    }

    /// 取消指定会话的旁路问答（按 `operation_id`、`request_id` 或全部活跃 `btw`）。
    pub(crate) fn cancel_btw(
        &self,
        session_id: &str,
        operation_id: Option<&str>,
        request_id: Option<u64>,
    ) -> bool {
        let inner = self.inner.lock();
        let Some(bucket) = inner.btw_ops.get(session_id) else {
            return false;
        };
        let mut matched = false;
        for op in bucket.values() {
            let hit = match (operation_id, request_id) {
                (Some(op_id), _) => op.operation_id == op_id,
                (None, Some(req_id)) => op.request_id == req_id,
                (None, None) => true,
            };
            if hit {
                op.cancel.cancel();
                matched = true;
            }
        }
        matched
    }

    /// 取消全局 `skills/compact`。
    pub(crate) fn cancel_skills(&self) -> bool {
        let inner = self.inner.lock();
        if let Some(op) = &inner.skills_op {
            op.cancel.cancel();
            return true;
        }
        false
    }

    /// 该会话当前活跃主操作的 ID（若存在）。
    pub(crate) fn active_main_operation_id(&self, session_id: &str) -> Option<String> {
        self.inner
            .lock()
            .main_ops
            .get(session_id)
            .map(|op| op.operation_id.clone())
    }

    /// 原子地观察当前主操作并订阅其释放，避免在检查忙碌和登记等待之间漏掉通知。
    pub(crate) fn main_release(
        &self,
        session_id: &str,
    ) -> Option<tokio::sync::watch::Receiver<()>> {
        self.main_release_for(session_id, None)
    }

    /// 迟到的队列写入只等指定前置操作释放，不能跟着已经交接的新操作继续等。
    pub(crate) fn main_release_for(
        &self,
        session_id: &str,
        expected: Option<&str>,
    ) -> Option<tokio::sync::watch::Receiver<()>> {
        let mut inner = self.inner.lock();
        let active = inner.main_ops.get_mut(session_id)?;
        if expected.is_some_and(|id| active.operation_id != id) {
            return None;
        }
        Some(
            active
                .released
                .get_or_insert_with(|| tokio::sync::watch::channel(()).0)
                .subscribe(),
        )
    }
    /// 该会话当前是否存在任何运行中的主操作或旁路操作（供 `unload`/`delete` 忙碌判定）。
    pub(crate) fn is_session_busy(&self, session_id: &str) -> bool {
        let inner = self.inner.lock();
        if inner.main_ops.contains_key(session_id) {
            return true;
        }
        if inner
            .skills_op
            .as_ref()
            .is_some_and(|op| op.session_id.as_deref() == Some(session_id))
        {
            return true;
        }
        inner
            .btw_ops
            .get(session_id)
            .is_some_and(|bucket| !bucket.is_empty())
    }

    /// 登记或解除某控制连接在指定会话上的续跑让位；当该会话最后一个让位解除时返回 `true`。
    pub(crate) fn set_continuation_hold(
        &self,
        session_id: &str,
        connection_id: u64,
        held: bool,
    ) -> bool {
        let mut inner = self.inner.lock();
        if held {
            inner
                .continuation_holds
                .entry(session_id.to_owned())
                .or_default()
                .insert(connection_id);
            false
        } else if let Some(holders) = inner.continuation_holds.get_mut(session_id) {
            let removed = holders.remove(&connection_id);
            if holders.is_empty() {
                inner.continuation_holds.remove(session_id);
                removed
            } else {
                false
            }
        } else {
            false
        }
    }

    /// 指定会话当前是否有在线控制端持有本地待发队列（需要暂缓 Goal 等自动续跑）。
    pub(crate) fn has_continuation_hold(&self, session_id: &str) -> bool {
        self.inner
            .lock()
            .continuation_holds
            .get(session_id)
            .is_some_and(|holders| !holders.is_empty())
    }

    /// 连接断开时清理其全部让位，返回让位归零（可重新评估续跑）的会话 ID 列表。
    pub(crate) fn clear_connection_holds(&self, connection_id: u64) -> Vec<String> {
        let mut inner = self.inner.lock();
        let mut released = Vec::new();
        inner.continuation_holds.retain(|session_id, holders| {
            let removed = holders.remove(&connection_id);
            if holders.is_empty() {
                if removed {
                    released.push(session_id.clone());
                }
                false
            } else {
                true
            }
        });
        released
    }

    /// 卸载或删除会话时清理全部续跑让位。
    pub(crate) fn clear_session_holds(&self, session_id: &str) {
        let mut inner = self.inner.lock();
        inner.continuation_holds.remove(session_id);
        inner.last_main.remove(session_id);
    }

    fn release_main(&self, session_id: &str, operation_id: &str) {
        let mut inner = self.inner.lock();
        if inner
            .main_ops
            .get(session_id)
            .is_some_and(|op| op.operation_id == operation_id)
        {
            if inner
                .main_ops
                .remove(session_id)
                .is_some_and(|op| op.cancel.is_cancelled())
            {
                inner.last_main.remove(session_id);
            }
            self.slot_changed(session_id, None);
        }
    }

    fn release_btw(&self, session_id: &str, operation_id: &str) {
        let mut inner = self.inner.lock();
        if let Some(bucket) = inner.btw_ops.get_mut(session_id) {
            bucket.remove(operation_id);
            if bucket.is_empty() {
                inner.btw_ops.remove(session_id);
            }
        }
    }

    fn release_skills(&self, session_id: Option<&str>, operation_id: &str) {
        let mut inner = self.inner.lock();
        if inner
            .skills_op
            .as_ref()
            .is_some_and(|op| op.operation_id == operation_id)
        {
            inner.skills_op = None;
        }
        if let Some(sid) = session_id
            && inner
                .main_ops
                .get(sid)
                .is_some_and(|op| op.operation_id == operation_id)
        {
            inner.main_ops.remove(sid);
            self.slot_changed(sid, None);
        }
    }
}

#[test]
fn update_restart_reservation_blocks_all_new_operations_only_when_idle() {
    let operations = Arc::new(OperationRegistry::default());
    let shutdown = CancellationToken::new();
    let main = operations
        .try_admit_main_internal("first".into(), &shutdown)
        .unwrap();
    assert_eq!(operations.restart_activity(true), 1);
    let btw = operations
        .try_admit_btw_internal("second".into(), 1, &shutdown)
        .unwrap();
    drop(main);
    assert_eq!(operations.restart_activity(true), 1);
    drop(btw);
    assert_eq!(operations.restart_activity(false), 0);
    let skills = operations
        .try_admit_skills_internal(None, &shutdown)
        .unwrap();
    assert_eq!(operations.restart_activity(true), 1);
    drop(skills);
    assert_eq!(operations.restart_activity(true), 0);
    assert!(
        operations
            .try_admit_main_internal("first".into(), &shutdown)
            .is_err()
    );
    assert!(
        operations
            .try_admit_btw_internal("second".into(), 1, &shutdown)
            .is_err()
    );
    assert!(
        operations
            .try_admit_skills_internal(None, &shutdown)
            .is_err()
    );
}
