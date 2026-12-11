use super::CoreInner;
use super::SessionRuntime;
use super::events::{
    SessionEventHub, broadcast_skills_progress_to_sinks, broadcast_status_to_sinks,
};
use super::management;
use super::operation::{ClientCapabilitySnapshot, OperationContext, OperationGuard};
use super::plugin_persistence;
use super::prompt;
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::service::plugin_tools_of;
use crate::tools::JobManager;
use moc_protocol::RequestContext;
use moc_protocol::methods::{
    SessionAutonomy, SessionEngine, SessionPermission, SessionStatusSummary, SessionUpdate,
    SkillsCompactSnapshot,
};
use parking_lot::RwLock;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;

impl SessionRuntime {
    pub(super) fn new(support: &crate::sandbox::SandboxSupport) -> Self {
        let scratch = support
            .runner
            .and_then(|_| crate::sandbox::SandboxScratch::new().ok())
            .map(Arc::new);
        Self {
            anchors: Arc::new(crate::hashline::AnchorStore::new()),
            jobs: Arc::new(JobManager::new()),
            context_files: Mutex::new(None),
            reminders: tokio::sync::Mutex::new(
                crate::system_prompt::reminder::ReminderState::default(),
            ),
            loaded_skills: Arc::new(RwLock::new(std::collections::HashSet::new())),
            steering: Mutex::new(management::Steering::default()),
            agent_inbox: Mutex::new(crate::agents::AgentInbox::default()),
            agent_finishing: AtomicBool::new(false),
            agent_finish_notify: tokio::sync::Notify::new(),
            #[cfg(test)]
            agent_finish_gate: Mutex::new(None),
            guard: parking_lot::Mutex::new(None),
            goal_armed: crate::goal::GoalArmed::new(),
            goal_active_round: parking_lot::Mutex::new(None),
            goal_op: tokio::sync::Mutex::new(()),
            grok_prefire: crate::compact::grok_build::prefire::PrefireState::default(),
            sandbox_grants: Arc::new(RwLock::new(crate::sandbox::SandboxGrants::default())),
            sandbox_scratch: scratch,
            workflows: tokio::sync::OnceCell::new(),
            workflow_wake: AtomicBool::new(false),
            last_control_caps: parking_lot::Mutex::new(None),
            pending_suspend: parking_lot::Mutex::new(None),
        }
    }

    /// 调用方须持有提示锁，等待上一轮子代理收尾后才能重建注册表条目。
    pub(crate) async fn wait_agent_finish(&self) {
        loop {
            // 先建立等待者再读标志，避免清位与 notify_waiters 发生在检查和 await 之间。
            let notified = self.agent_finish_notify.notified();
            if !self.agent_finishing.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    /// 是否有后台结果（shell 任务或 workflow 通知）等待送达，且未被用户取消抑制。
    pub(crate) fn wants_wake(&self) -> bool {
        self.jobs.wants_wake()
            || (!self.jobs.wake_suppressed() && self.workflow_wake.load(Ordering::Acquire))
    }
}

impl CoreInner {
    pub(crate) fn effective_permission(&self, permission: SessionPermission) -> SessionPermission {
        permission
    }
    pub(crate) fn config(&self) -> Arc<ResolvedConfig> {
        Arc::clone(&self.config.read())
    }

    /// 当前请求所属会话是否启用 WebUI 嵌入式交互组件（仅顶层 webui 会话且 `web.toml` 的 `widgets = true`）。
    pub(crate) fn web_widgets_enabled(&self, ctx: &RequestContext, subagent: bool) -> bool {
        let caps =
            self.capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.effective_web_widgets_enabled(&caps, subagent)
    }

    pub(crate) fn effective_web_widgets_enabled(
        &self,
        caps: &ClientCapabilitySnapshot,
        subagent: bool,
    ) -> bool {
        if subagent || !caps.web_widgets {
            return false;
        }
        let home = self.config().home.clone();
        crate::config::web::load(&home)
            .map(|doc| doc.state.widgets)
            .unwrap_or(true)
    }

    /// 当前请求所属会话是否启用 WebUI 矢量画板（仅顶层 webui 会话且 `web.toml` 的 `sketches = true`）。
    pub(crate) fn web_sketches_enabled(&self, ctx: &RequestContext, subagent: bool) -> bool {
        let caps =
            self.capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.effective_web_sketches_enabled(&caps, subagent)
    }

    pub(crate) fn effective_web_sketches_enabled(
        &self,
        caps: &ClientCapabilitySnapshot,
        subagent: bool,
    ) -> bool {
        if subagent || !caps.web_widgets {
            return false;
        }
        let home = self.config().home.clone();
        crate::config::web::load(&home)
            .map(|doc| doc.state.sketches)
            .unwrap_or(true)
    }
}

/// 会话级按需注入的内置 skill 开关。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BuiltinSkillFlags {
    pub workflows: bool,
    pub web_widgets: bool,
    pub web_sketches: bool,
}

impl CoreInner {

    /// 获取或创建会话的有序事件中心；卸载后重新创建时保证 `epoch` 严格递增。
    pub(crate) fn session_hub(&self, session_id: &str) -> Arc<SessionEventHub> {
        let mut hubs = self.session_hubs.lock();
        if let Some(existing) = hubs.get(session_id) {
            return Arc::clone(existing);
        }
        let epoch = {
            let mut epochs = self.session_epochs.lock();
            let entry = epochs.entry(session_id.to_owned()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        let sinks = Arc::clone(&self.global_sinks);
        let broadcaster = Arc::new(move |summary: SessionStatusSummary| {
            broadcast_status_to_sinks(&sinks, summary);
        });
        let hub = SessionEventHub::new(session_id.to_owned(), epoch, broadcaster);
        hubs.insert(session_id.to_owned(), Arc::clone(&hub));
        hub
    }

    pub(crate) fn session_hub_if_present(&self, session_id: &str) -> Option<Arc<SessionEventHub>> {
        self.session_hubs.lock().get(session_id).cloned()
    }

    pub(crate) fn active_main_operation_id(&self, session_id: &str) -> Option<String> {
        self.operations.active_main_operation_id(session_id)
    }

    /// 向指定会话的有序事件流发布一条更新（自动分配 `epoch`/`seq` 并更新运行态投影）。
    pub(crate) fn publish_session_update(
        &self,
        session_id: &str,
        operation_id: Option<String>,
        update: SessionUpdate,
    ) -> u64 {
        self.session_hub(session_id).publish(operation_id, update)
    }

    /// 卸载或删除会话时停用事件中心、撤销挂起交互并清理旧订阅。
    pub(crate) fn unload_session_hub(&self, session_id: &str, deleted: bool) {
        self.interactions.cancel_all_for_session(session_id);
        if let Some(hub) = self.session_hubs.lock().remove(session_id) {
            hub.mark_unloaded(deleted);
        }
    }

    /// 刷新并向所有在线连接广播全局 `skills/compact` 投影快照。
    pub(crate) fn broadcast_skills_progress(&self, snapshot: SkillsCompactSnapshot) {
        *self.skills_compact.lock() = Some(snapshot.clone());
        broadcast_skills_progress_to_sinks(&self.global_sinks, snapshot);
    }

    /// 返回当前内存中所有活跃会话的简要状态摘要（供 `session/list` 带回初始态）。
    pub(crate) fn all_session_statuses(&self) -> Vec<SessionStatusSummary> {
        let hubs: Vec<Arc<SessionEventHub>> = self.session_hubs.lock().values().cloned().collect();
        hubs.into_iter()
            .filter_map(|hub| hub.status_summary())
            .collect()
    }

    /// 连接彻底关闭时回收全部连接级资源，不影响正在运行的 Core 操作。
    pub(crate) fn on_connection_closed(&self, connection_id: u64) {
        self.capabilities.write().remove(&connection_id);
        self.clients.write().remove(&connection_id);
        self.global_sinks.lock().remove(&connection_id);
        self.mcp_status_sinks.lock().remove(&connection_id);
        self.web_state_sinks.lock().remove(&connection_id);
        self.history_transfers
            .lock()
            .remove_connection(connection_id);
        self.context_views.lock().remove_connection(connection_id);
        let hubs: Vec<Arc<SessionEventHub>> = self.session_hubs.lock().values().cloned().collect();
        for hub in hubs {
            hub.remove_connection(connection_id);
        }
    }

    /// 构造指定连接当前的能力快照。
    pub(crate) fn capability_snapshot_for_connection(
        &self,
        connection_id: u64,
        frontend_fallback: &str,
    ) -> ClientCapabilitySnapshot {
        let caps = self
            .capabilities
            .read()
            .get(&connection_id)
            .copied()
            .unwrap_or_default();
        let frontend = self
            .clients
            .read()
            .get(&connection_id)
            .map(|info| info.frontend.clone())
            .unwrap_or_else(|| frontend_fallback.to_owned());
        let web_widgets = frontend == "webui";
        ClientCapabilitySnapshot {
            ask_requests: caps.ask_requests,
            permission_requests: caps.permission_requests,
            frontend,
            web_widgets,
        }
    }

    /// 解析当前会话生效的客户端能力：优先合并根会话在线 `control` 连接能力，
    /// 全部离线时回退到最近一次 `control` 能力或发起操作时的快照。
    pub(crate) async fn effective_session_capabilities(
        &self,
        session_id: &str,
        fallback: &ClientCapabilitySnapshot,
    ) -> ClientCapabilitySnapshot {
        let root_id = self.root_session_id(session_id).await;
        if let Some(hub) = self.session_hub_if_present(&root_id) {
            let conn_ids = hub.active_control_connections();
            if !conn_ids.is_empty() {
                let caps_table = self.capabilities.read();
                let clients_table = self.clients.read();
                let mut merged = ClientCapabilitySnapshot {
                    ask_requests: false,
                    permission_requests: false,
                    frontend: fallback.frontend.clone(),
                    web_widgets: false,
                };
                let mut picked_frontend = false;
                for conn_id in conn_ids {
                    if let Some(caps) = caps_table.get(&conn_id) {
                        merged.ask_requests |= caps.ask_requests;
                        merged.permission_requests |= caps.permission_requests;
                    }
                    if let Some(client) = clients_table.get(&conn_id) {
                        if !picked_frontend {
                            merged.frontend = client.frontend.clone();
                            picked_frontend = true;
                        }
                        if client.frontend == "webui" {
                            merged.web_widgets = true;
                        }
                    }
                }
                return merged;
            }
        }
        if let Some(runtime) = self.runtimes.lock().await.get(&root_id).cloned()
            && let Some(cached) = runtime.last_control_caps.lock().clone()
        {
            return cached;
        }
        fallback.clone()
    }

    /// 记住某会话最近一次 `control` 能力快照，供离线后台续跑参考。
    pub(crate) async fn remember_control_capabilities(
        &self,
        session_id: &str,
        caps: ClientCapabilitySnapshot,
    ) {
        let runtime = self.runtime(session_id).await;
        *runtime.last_control_caps.lock() = Some(caps);
    }

    /// 校验该连接是否被允许对 `session_id` 执行控制/写动作（纯 `observe` 订阅者被拒）。
    pub(crate) fn ensure_control_allowed(
        &self,
        connection_id: u64,
        session_id: &str,
    ) -> Result<(), moc_protocol::RpcError> {
        if let Some(hub) = self.session_hub_if_present(session_id)
            && hub.is_observe_only(connection_id)
        {
            return Err(moc_protocol::RpcError::new(
                moc_protocol::RpcErrorCode::SessionLocked.code(),
                "read-only observer subscription cannot control this session",
            ));
        }
        Ok(())
    }

    /// 获取或创建指定供应商的自适应并发门控器。
    pub(crate) fn provider_gate(
        &self,
        provider_id: &str,
    ) -> Arc<crate::concurrency::ProviderGate> {
        if let Some(gate) = self.provider_gates.read().get(provider_id).cloned() {
            return gate;
        }
        let mut gates = self.provider_gates.write();
        Arc::clone(gates.entry(provider_id.to_owned()).or_default())
    }

    /// 按优先级与估算输入 token 向供应商门控器申请发射许可。
    pub(crate) async fn provider_permit_with(
        &self,
        model: &crate::ResolvedModel,
        priority: crate::concurrency::RequestPriority,
        estimated_tokens: u64,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<crate::concurrency::ProviderPermit, CoreError> {
        let gate = self.provider_gate(&model.provider_id);
        let pacing_cap = std::time::Duration::from_millis(250).min(
            std::time::Duration::from_secs_f64(model.llm.retry.max_backoff_secs.max(0.001)),
        );
        gate.acquire(
            model.max_concurrency,
            priority,
            estimated_tokens,
            pacing_cap,
            cancel,
        )
        .await
        .ok_or(CoreError::Cancelled)
    }

    pub(crate) async fn provider_permit(
        &self,
        model: &crate::ResolvedModel,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<crate::concurrency::ProviderPermit, CoreError> {
        self.provider_permit_with(
            model,
            crate::concurrency::RequestPriority::Interactive,
            0,
            cancel,
        )
        .await
    }

    /// 该会话当前是否处于休眠流程（进程级优雅停机或 `/pause`），且未被用户显式取消。
    pub(crate) fn is_hibernating(&self, session_id: &str) -> bool {
        if self.user_cancelled_sessions.read().contains(session_id) {
            return false;
        }
        self.hibernating.load(Ordering::Acquire)
            || self.hibernating_sessions.read().contains(session_id)
    }

    /// 返回当前休眠原因（进程级关闭返回 `ProcessHibernate`，会话级暂停返回 `UserPaused`）。
    pub(crate) fn hibernate_reason(
        &self,
        session_id: &str,
    ) -> Option<moc_protocol::methods::SuspendReasonKind> {
        if self.user_cancelled_sessions.read().contains(session_id) {
            return None;
        }
        if self.hibernating.load(Ordering::Acquire) {
            Some(moc_protocol::methods::SuspendReasonKind::ProcessHibernate)
        } else if self.hibernating_sessions.read().contains(session_id) {
            Some(moc_protocol::methods::SuspendReasonKind::UserPaused)
        } else {
            None
        }
    }
    pub(crate) fn project_config(&self, cwd: &Path) -> Result<Arc<ResolvedConfig>, CoreError> {
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        if let Some(config) = self.project_configs.read().get(&cwd).cloned() {
            return Ok(config);
        }
        let config = Arc::new(self.config().for_project(&cwd)?);
        self.project_configs
            .write()
            .insert(cwd, Arc::clone(&config));
        Ok(config)
    }
    pub(crate) async fn runtime(&self, session_id: &str) -> Arc<SessionRuntime> {
        let mut runtimes = self.runtimes.lock().await;
        Arc::clone(
            runtimes
                .entry(session_id.to_owned())
                .or_insert_with(|| Arc::new(SessionRuntime::new(&self.sandbox_support))),
        )
    }
    pub(crate) async fn reset_loaded_skills(&self, session_id: &str) {
        if let Some(runtime) = self.runtimes.lock().await.get(session_id).cloned() {
            runtime.loaded_skills.write().clear();
        }
    }

    /// 在后台跑一次由 Core 托管的提示：任务挂在 `prompts` JoinSet 上，结果只记日志。
    ///
    /// 用于代理消息、后台任务唤醒顶层会话、Unattended 自动批准执行与目标续跑。
    /// 调用方必须先完成操作准入（持有 [`OperationGuard`]）并持有该会话的 `prompt_lock`。
    pub(crate) fn spawn_detached_prompt(
        inner: &Arc<CoreInner>,
        op_ctx: OperationContext,
        guard: OperationGuard,
        params: moc_protocol::methods::PromptParams,
        record: Arc<crate::session::SessionRecord>,
        prompt_lock: tokio::sync::OwnedMutexGuard<()>,
        run: prompt::PromptRun,
    ) -> futures_util::future::BoxFuture<'_, ()> {
        Box::pin(async move {
            let session_id = params.session_id.clone();
            let cancel = guard.cancel.clone();
            let task_inner = Arc::clone(inner);
            let mut prompts = inner.prompts.lock().await;
            if inner.shutdown.is_cancelled() {
                return;
            }
            while let Some(result) = prompts.try_join_next() {
                if let Err(error) = result {
                    tracing::error!(%error, "会话操作任务失败");
                }
            }
            prompts.spawn(async move {
                let running = prompt::run_prompt_with_lock(
                    Arc::clone(&task_inner),
                    op_ctx,
                    guard,
                    params,
                    record,
                    prompt_lock,
                    run,
                );
                tokio::pin!(running);
                let result = tokio::select! {
                    biased;
                    _ = task_inner.shutdown.cancelled() => {
                        cancel.cancel();
                        running.await
                    }
                    result = &mut running => result,
                };
                if let Err(error) = result {
                    tracing::warn!(session_id = %session_id, %error, "后台续跑提示执行失败");
                }
            });
        })
    }

    pub(crate) fn client_supports_ask(&self, connection_id: u64) -> bool {
        self.capabilities
            .read()
            .get(&connection_id)
            .is_some_and(|caps| caps.ask_requests)
    }

    /// ask 工具可用：前端能转达问题（`ask_requests` 能力），或自主程度让 core
    /// 自己代答（Don't Ask 及以上——提问根本不会送到前端）。
    pub(crate) fn ask_available(&self, connection_id: u64, autonomy: SessionAutonomy) -> bool {
        self.client_supports_ask(connection_id) || autonomy >= SessionAutonomy::DontAsk
    }

    pub(crate) fn ask_available_for_caps(
        &self,
        caps: &ClientCapabilitySnapshot,
        autonomy: SessionAutonomy,
    ) -> bool {
        caps.ask_requests || autonomy >= SessionAutonomy::DontAsk
    }

    /// 发起一次托管在 Core 的 Ask 类用户交互（自动冒泡到根会话并遵守取消与 PTC 时钟暂停）。
    pub(crate) async fn request_ask_interaction(
        &self,
        op: &OperationContext,
        params: moc_protocol::methods::AskParams,
    ) -> super::interactions::InteractionOutcome {
        let root_id = self.root_session_id(&op.session_id).await;
        let target_hub = self.session_hub(&root_id);
        self.interactions
            .request(
                target_hub,
                op.session_id.clone(),
                op.operation_id.clone(),
                moc_protocol::methods::InteractionPayload::Ask { params },
                &op.cancel,
                op.interaction_observer.as_ref(),
            )
            .await
    }

    /// 发起一次托管在 Core 的权限确认交互（自动冒泡到根会话并遵守取消与 PTC 时钟暂停）。
    pub(crate) async fn request_permission_interaction(
        &self,
        op: &OperationContext,
        params: moc_protocol::methods::PermissionRequestParams,
    ) -> super::interactions::InteractionOutcome {
        let root_id = self.root_session_id(&op.session_id).await;
        let target_hub = self.session_hub(&root_id);
        self.interactions
            .request(
                target_hub,
                op.session_id.clone(),
                op.operation_id.clone(),
                moc_protocol::methods::InteractionPayload::Permission { params },
                &op.cancel,
                op.interaction_observer.as_ref(),
            )
            .await
    }

    /// 获取该项目的 MCP 管理器，没有就创建。这里不建立连接，连接在执行提示或预热时才启动。
    pub(crate) async fn project_mcp(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_mcp::McpManager>, CoreError> {
        self.mcp_manager(cwd, true, || self.project_config(cwd))
            .await
    }

    /// 取或建该项目的 MCP 管理器；`config` 只在需要新建时调用。
    /// `cache_empty` 为假时若解析出空 server 列表则不写入缓存，避免预热把空项目锁死在缓存里。
    /// 配置解析失败时不缓存空管理器，而是记录错误供前端展示与 `/mcp reconnect` 重试。
    async fn mcp_manager(
        &self,
        cwd: &Path,
        cache_empty: bool,
        config: impl FnOnce() -> Result<Arc<ResolvedConfig>, CoreError>,
    ) -> Result<Arc<moc_mcp::McpManager>, CoreError> {
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        if let Some(manager) = self.mcp_managers.lock().await.get(&key) {
            return Ok(Arc::clone(manager));
        }
        // 同步读取配置与 `mcp.json` 放在锁外执行，避免慢盘阻塞其它工作区的 MCP 查询。
        let resolved = config()?;
        let (servers, config_ok) = match resolved.mcp_servers() {
            Ok(servers) => {
                self.mcp_config_errors.write().remove(&key);
                (servers, true)
            }
            Err(error) => {
                tracing::error!(%error, cwd = %key.display(), "MCP 配置解析失败，跳过全部 server");
                self.mcp_config_errors
                    .write()
                    .insert(key.clone(), error.to_string());
                (Vec::new(), false)
            }
        };
        let mut managers = self.mcp_managers.lock().await;
        if let Some(existing) = managers.get(&key) {
            return Ok(Arc::clone(existing));
        }
        let manager = moc_mcp::McpManager::new(servers, self.shutdown.child_token());
        let watch = !manager.is_empty();
        if config_ok && (cache_empty || watch) {
            managers.insert(key.clone(), Arc::clone(&manager));
        }
        drop(managers);
        if watch {
            self.spawn_mcp_watcher(key, &manager).await;
        }
        Ok(manager)
    }

    async fn spawn_mcp_watcher(&self, key: std::path::PathBuf, manager: &Arc<moc_mcp::McpManager>) {
        let mut rx = manager.subscribe_status();
        let weak = Arc::downgrade(manager);
        let cancel = manager.shutdown_token();
        let sinks = Arc::clone(&self.mcp_status_sinks);
        let cwd = key.to_string_lossy().into_owned();
        let mut watchers = self.mcp_watchers.lock().await;
        while watchers.try_join_next().is_some() {}
        watchers.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                let Some(manager) = weak.upgrade() else {
                    break;
                };
                let snapshot = mcp_snapshot_from_manager(&cwd, &manager, None);
                broadcast_mcp_status(&sinks, snapshot).await;
            }
        });
    }

    /// 登记接收全局通知（`mcp/status_updated`、`session/status_updated`、`skills/progress`）的连接。
    pub(crate) fn register_connection_sinks(
        &self,
        connection_id: u64,
        sink: moc_protocol::UpdateSink,
    ) {
        self.mcp_status_sinks
            .lock()
            .insert(connection_id, sink.clone());
        self.global_sinks.lock().insert(connection_id, sink);
    }

    /// 登记接收 `mcp/status_updated` 通知的连接。
    pub(crate) fn register_mcp_sink(&self, connection_id: u64, sink: moc_protocol::UpdateSink) {
        self.mcp_status_sinks.lock().insert(connection_id, sink);
    }

    /// 惰性启动浏览器事件广播任务（最多启动一次；无 tokio 运行时时静默延后）。
    pub(crate) fn ensure_browser_fanout(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self
            .browser_fanout_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            super::browser_api::spawn_fanout(self);
        }
    }

    /// 沿 `parent_session_id` 向上回溯至顶层根会话，让 `browser` 子代理与主会话共享同一浏览器视图。
    pub(crate) async fn root_session_id(&self, session_id: &str) -> String {
        let mut current = session_id.to_owned();
        for _ in 0..16 {
            let Ok(record) = self.sessions.get(&current).await else {
                break;
            };
            let parent = record.state.lock().await.session.parent_session_id.clone();
            match parent {
                Some(pid) if !pid.is_empty() && pid != current => current = pid,
                _ => break,
            }
        }
        current
    }

    /// 按顶层根会话所在项目目录解析当前生效的浏览器运行时配置，找不到会话时回退全局默认配置。
    pub(crate) async fn session_browser_config(
        &self,
        session_id: &str,
    ) -> moc_browser::BrowserConfig {
        let root_id = self.root_session_id(session_id).await;
        if let Ok(record) = self.sessions.get(&root_id).await {
            let cwd = record.state.lock().await.session.cwd.clone();
            if let Ok(cfg) = self.project_config(Path::new(&cwd)) {
                return cfg.tools.browser.to_runtime_config(&cfg.home);
            }
        }
        self.browser.config()
    }

    /// 在后台拉起该项目的 MCP 连接而不等待，让首次握手与用户输入重叠，首条提示不必干等。
    /// 不经项目配置缓存读取配置，且无 server 时不落入管理器缓存：避免在首个会话之前锁死项目配置；
    /// 已配置的 server 会进入管理器缓存供后续提示复用，配置变更经设置保存重载。
    pub(crate) async fn warm_mcp(&self, cwd: &Path) {
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        let manager = self
            .mcp_manager(&key, false, || {
                Ok(Arc::new(self.config().for_project(&key)?))
            })
            .await;
        if let Ok(manager) = manager
            && !manager.is_empty()
        {
            manager.start().await;
            return;
        }
        // 配置错误不会创建非空管理器，因此没有状态监听任务；主动推送一次让前端立即可见。
        if let Some(config_error) = self.mcp_config_errors.read().get(&key).cloned() {
            let snapshot = moc_protocol::methods::McpStatusSnapshot {
                cwd: key.to_string_lossy().into_owned(),
                servers: Vec::new(),
                config_error: Some(config_error),
            };
            self.spawn_broadcast_mcp_status(snapshot);
        }
    }

    /// 构造指定目录的 MCP 运行态快照；`warm` 为真时顺便在后台启动尚未开始的 server。
    pub(crate) async fn mcp_status_snapshot(
        &self,
        cwd: &Path,
        warm: bool,
    ) -> Result<moc_protocol::methods::McpStatusSnapshot, CoreError> {
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        let manager = self
            .mcp_manager(&key, false, || {
                Ok(Arc::new(self.config().for_project(&key)?))
            })
            .await?;
        if warm && !manager.is_empty() {
            manager.start().await;
        }
        let config_error = self.mcp_config_errors.read().get(&key).cloned();
        Ok(mcp_snapshot_from_manager(
            &key.to_string_lossy(),
            &manager,
            config_error,
        ))
    }

    /// 手动重连指定或全部已启用的 MCP server；若此前因配置错误或空配置未建立管理器，
    /// 会先丢弃空缓存重新解析 `mcp.json`。
    pub(crate) async fn mcp_reconnect(
        &self,
        cwd: &Path,
        server: Option<&str>,
    ) -> Result<moc_protocol::methods::McpStatusSnapshot, CoreError> {
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        if server.is_none() {
            let mut managers = self.mcp_managers.lock().await;
            if managers.get(&key).is_some_and(|manager| manager.is_empty()) {
                managers.remove(&key);
            }
        }
        let manager = self
            .mcp_manager(&key, false, || {
                Ok(Arc::new(self.config().for_project(&key)?))
            })
            .await?;
        if manager.is_empty() {
            if let Some(name) = server {
                return Err(CoreError::Tool(format!("unknown MCP server `{name}`")));
            }
            let config_error = self.mcp_config_errors.read().get(&key).cloned();
            let snapshot = moc_protocol::methods::McpStatusSnapshot {
                cwd: key.to_string_lossy().into_owned(),
                servers: Vec::new(),
                config_error,
            };
            self.spawn_broadcast_mcp_status(snapshot.clone());
            return Ok(snapshot);
        }
        manager
            .reconnect(server)
            .await
            .map_err(|error| CoreError::Tool(error.to_string()))?;
        let config_error = self.mcp_config_errors.read().get(&key).cloned();
        Ok(mcp_snapshot_from_manager(
            &key.to_string_lossy(),
            &manager,
            config_error,
        ))
    }

    /// 在配置保存等全局变更后向全部已登记连接异步广播该目录的最新 MCP 状态。
    pub(crate) async fn broadcast_mcp_snapshot(&self, cwd: &Path) {
        if let Ok(snapshot) = self.mcp_status_snapshot(cwd, true).await {
            self.spawn_broadcast_mcp_status(snapshot);
        }
    }

    fn spawn_broadcast_mcp_status(&self, snapshot: moc_protocol::methods::McpStatusSnapshot) {
        let sinks = Arc::clone(&self.mcp_status_sinks);
        tokio::spawn(async move {
            broadcast_mcp_status(&sinks, snapshot).await;
        });
    }

    pub(crate) async fn mcp_summary(&self, config: &ResolvedConfig) -> Result<String, CoreError> {
        let manager = self.project_mcp(&config.cwd).await?;
        let snapshot = manager.snapshot().await;
        let plugins = self.plugin_tools(&config.cwd).await;
        let catalog = self
            .tools
            .catalog(&snapshot, manager, plugins, crate::tools::ToolScope::top())
            .map_err(|err| CoreError::Tool(err.to_string()))?;
        Ok(catalog.summary())
    }

    /// 渲染角色目录与 PTC 工具声明；压缩、预览和实际请求使用相同的会话权限快照。
    pub(crate) async fn tool_declarations(
        &self,
        engine: SessionEngine,
        config: &ResolvedConfig,
        ask_supported: bool,
        scope: crate::tools::ToolScope,
    ) -> Result<String, CoreError> {
        let manager = self.project_mcp(&config.cwd).await?;
        let snapshot = manager.snapshot().await;
        let plugins = self.plugin_tools(&config.cwd).await;
        let workflows_active = scope.workflows;
        let catalog = self
            .tools
            .catalog(&snapshot, manager, plugins, scope)
            .map_err(|err| CoreError::Tool(err.to_string()))?;
        Ok(crate::tools::declarations::render_signatures(
            &catalog,
            engine,
            ask_supported,
            workflows_active,
            config,
        )
        .unwrap_or_default())
    }

    /// 获取该项目的插件宿主：没有就发现并加载，目录内容变了就重建。
    ///
    /// 缓存键是工作目录；命中之后还要比对目录指纹，插件目录增删或清单/模块改动都会
    /// 让旧宿主失效。配置改动改不到文件，由保存配置时清空缓存。
    pub(crate) async fn project_plugins(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        let config = self.project_config(cwd)?;
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        let settings = config.plugins.settings();
        let stamp = moc_plugin::fingerprint(&key, &config.home, &settings);
        if let Some(host) = self.plugin_hosts.lock().await.get(&key).cloned()
            && host.stamp() == stamp
        {
            return Ok(host);
        }
        // 加载期间不持锁：模块求值可能耗到 load_timeout，不能挡住其它会话。
        let reserved: Vec<&str> = self.tools.all().iter().map(|tool| tool.name()).collect();
        let mut boot = self.boot.clone();
        boot.home = config.home.clone();
        let bridge = Arc::new(plugin_persistence::Bridge {
            boot,
            sessions: Arc::clone(&self.sessions),
            cwd: key.clone(),
        });
        let host = moc_plugin::PluginHost::start_with_persistence(
            &key,
            &config.home,
            &settings,
            &reserved,
            bridge,
        )
        .await;
        // 必须覆盖：命中的旧宿主指纹过期了，`or_insert` 会把它留下、丢掉刚加载的这份。
        self.plugin_hosts
            .lock()
            .await
            .insert(key, Arc::clone(&host));
        Ok(host)
    }

    /// 丢弃该项目的宿主缓存并重建，忽略指纹；插件在本进程内被停用后靠它恢复。
    pub(crate) async fn reload_plugins(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        // 键必须与 `project_plugins` 一致：先按 canonicalize 后的 cwd 移除，再走正常加载。
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        self.plugin_hosts.lock().await.remove(&key);
        self.project_plugins(&key).await
    }

    /// 该项目的插件工具；插件宿主不可用时退化成空列表。
    pub(crate) async fn plugin_tools(&self, cwd: &Path) -> Vec<Arc<dyn crate::tools::Tool>> {
        match self.project_plugins(cwd).await {
            Ok(host) => plugin_tools_of(&host),
            Err(error) => {
                tracing::warn!(%error, "插件宿主不可用，按无插件继续");
                Vec::new()
            }
        }
    }

    /// 获取该项目的 skill 索引，没有就扫描生成。
    pub(crate) fn project_skills(
        &self,
        cwd: &Path,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let config = self.project_config(cwd)?;
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        if let Some(index) = self.skill_indexes.read().get(&key).cloned() {
            return Ok(index);
        }
        let mut discovered = crate::skills::discovery::discover_index(
            cwd,
            &config.home,
            config.user_home.as_deref(),
            &config.skills,
        );
        crate::skills::cache::Cache::load(&config.home)?.apply(&mut discovered);
        let index = Arc::new(discovered);
        self.skill_indexes.write().insert(key, Arc::clone(&index));
        Ok(index)
    }

    /// 根据能力快照推导当前会话应注入的内置 skill 开关。
    pub(crate) fn builtin_skill_flags_for_caps(
        &self,
        caps: &ClientCapabilitySnapshot,
        subagent: bool,
        workflows: bool,
    ) -> BuiltinSkillFlags {
        BuiltinSkillFlags {
            workflows,
            web_widgets: self.effective_web_widgets_enabled(caps, subagent),
            web_sketches: self.effective_web_sketches_enabled(caps, subagent),
        }
    }

    /// 根据请求上下文推导当前会话应注入的内置 skill 开关。
    pub(crate) fn builtin_skill_flags(
        &self,
        ctx: &RequestContext,
        subagent: bool,
        workflows: bool,
    ) -> BuiltinSkillFlags {
        let caps =
            self.capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.builtin_skill_flags_for_caps(&caps, subagent, workflows)
    }

    /// 会话级 skill 索引：按需注入内置 `workflow-authoring`、`generative-ui` 与 `vector-sketch`
    ///（只在对应能力开启的会话出现；未开启原样返回——零泄漏）。
    pub(crate) fn session_skills(
        &self,
        cwd: &Path,
        flags: BuiltinSkillFlags,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let index = self.project_skills(cwd)?;
        if !flags.workflows && !flags.web_widgets && !flags.web_sketches {
            return Ok(index);
        }
        let config = self.project_config(cwd)?;
        let inject_widgets = flags.web_widgets && config.skills.enabled;
        let inject_sketches = flags.web_sketches && config.skills.enabled;
        if !flags.workflows && !inject_widgets && !inject_sketches {
            return Ok(index);
        }
        let mut cloned = (*index).clone();
        if flags.workflows {
            crate::workflow::skill::inject(&mut cloned, &config.home);
        }
        if inject_widgets {
            crate::skills::builtin::inject_generative_ui(&mut cloned, &config.home);
        }
        if inject_sketches {
            crate::skills::builtin::inject_vector_sketch(&mut cloned, &config.home);
        }
        crate::skills::cache::Cache::load(&config.home)?.apply(&mut cloned);
        Ok(Arc::new(cloned))
    }

    async fn cached_context_files(
        &self,
        session_id: &str,
        cwd: &Path,
        take_warning: bool,
    ) -> super::CachedContextFiles {
        let runtime = self.runtime(session_id).await;
        let mut slot = runtime.context_files.lock().await;
        if let Some(cached) = slot.as_mut() {
            let warning = if take_warning {
                cached.warning.take()
            } else {
                cached.warning.clone()
            };
            return super::CachedContextFiles {
                files: Arc::clone(&cached.files),
                warning,
            };
        }
        let config = self.project_config(cwd).expect("project config is loaded");
        let report = if config.context_files.enabled {
            crate::system_prompt::context_files::load_context_files_report(
                cwd,
                &config.home,
                &config.context_files,
            )
        } else {
            crate::system_prompt::context_files::ContextFilesReport::default()
        };
        let files = Arc::new(report.files);
        let stored_warning = if take_warning {
            None
        } else {
            report.warning.clone()
        };
        *slot = Some(super::CachedContextFiles {
            files: Arc::clone(&files),
            warning: stored_warning,
        });
        super::CachedContextFiles {
            files,
            warning: report.warning,
        }
    }

    pub(crate) async fn project_context_files(
        &self,
        session_id: &str,
        cwd: &Path,
    ) -> Arc<Vec<crate::system_prompt::context_files::ContextFile>> {
        self.cached_context_files(session_id, cwd, false)
            .await
            .files
    }

    pub(crate) async fn prompt_context_files(
        &self,
        session_id: &str,
        cwd: &Path,
    ) -> (
        Arc<Vec<crate::system_prompt::context_files::ContextFile>>,
        Option<String>,
    ) {
        let cached = self.cached_context_files(session_id, cwd, true).await;
        (cached.files, cached.warning)
    }
}

fn mcp_snapshot_from_manager(
    cwd: &str,
    manager: &moc_mcp::McpManager,
    config_error: Option<String>,
) -> moc_protocol::methods::McpStatusSnapshot {
    use moc_mcp::ServerStatus;
    use moc_protocol::methods::{McpServerInfo, McpServerPhase, McpStatusSnapshot};
    let servers = manager
        .server_states()
        .into_iter()
        .map(|state| {
            let (phase, tool_count, attempts, error) = match state.status {
                ServerStatus::Connecting => (McpServerPhase::Connecting, 0, 0, None),
                ServerStatus::Connected { tool_count } => {
                    (McpServerPhase::Connected, tool_count, 0, None)
                }
                ServerStatus::Reconnecting { attempts, error } => {
                    (McpServerPhase::Reconnecting, 0, attempts, Some(error))
                }
                ServerStatus::Failed { error } => (McpServerPhase::Failed, 0, 0, Some(error)),
                ServerStatus::Disabled => (McpServerPhase::Disabled, 0, 0, None),
            };
            McpServerInfo {
                name: state.name,
                transport: state.transport.to_owned(),
                target: state.target,
                phase,
                tool_count,
                attempts,
                started_at_ms: state.started_at_ms,
                error,
                recent_stderr: state.recent_stderr,
            }
        })
        .collect();
    McpStatusSnapshot {
        cwd: cwd.to_owned(),
        servers,
        config_error,
    }
}

async fn broadcast_mcp_status(
    sinks: &Arc<parking_lot::Mutex<std::collections::HashMap<u64, moc_protocol::UpdateSink>>>,
    snapshot: moc_protocol::methods::McpStatusSnapshot,
) {
    let targets: Vec<(u64, moc_protocol::UpdateSink)> = sinks
        .lock()
        .iter()
        .map(|(id, sink)| (*id, sink.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let dead: Vec<u64> = futures_util::future::join_all(targets.into_iter().map(|(id, sink)| {
        let snapshot = snapshot.clone();
        async move {
            matches!(
                sink.notify::<moc_protocol::methods::McpStatusUpdated>(snapshot)
                    .await,
                Err(moc_protocol::ProtocolError::ConnectionClosed)
            )
            .then_some(id)
        }
    }))
    .await
    .into_iter()
    .flatten()
    .collect();
    if !dead.is_empty() {
        let mut table = sinks.lock();
        for id in dead {
            table.remove(&id);
        }
    }
}
