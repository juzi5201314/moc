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
use crate::system_prompt::context_files::{
    ContextFile, ContextFilesReport, ProjectPaths, load_project_context_files,
};
use crate::tools::JobManager;
use moc_protocol::RequestContext;
use moc_protocol::methods::{
    SessionAutonomy, SessionStatusSummary, SessionUpdate, SkillsCompactSnapshot,
};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PluginRefreshMode {
    UseFreshnessTtl,
    CheckFingerprint,
    ForceRebuild,
}

async fn project_key(cwd: &Path) -> PathBuf {
    tokio::fs::canonicalize(cwd)
        .await
        .unwrap_or_else(|_| cwd.to_owned())
}

#[derive(Default)]
pub(super) struct SessionGrants {
    epoch: std::sync::Weak<crate::session::PermissionEpoch>,
    grants: Arc<RwLock<crate::sandbox::SandboxGrants>>,
}

impl SessionRuntime {
    pub(super) fn new(support: &crate::sandbox::SandboxSupport) -> Self {
        let scratch = support
            .workspace_runner
            .is_some()
            .then(|| crate::sandbox::SandboxScratch::new().ok())
            .flatten()
            .map(Arc::new);
        Self {
            swarm: Default::default(),
            turbo_boundary: Default::default(),
            turbo: Default::default(),
            anchors: Arc::new(crate::hashline::AnchorStore::new()),
            jobs: Arc::new(JobManager::new()),
            responses: Default::default(),
            image_limits: Default::default(),
            context_files: Default::default(),
            plugin_prompt: Default::default(),
            reminders: tokio::sync::Mutex::new(
                crate::system_prompt::reminder::ReminderState::default(),
            ),
            loaded_skills: Arc::new(RwLock::new(std::collections::HashSet::new())),
            steering: Mutex::new(management::Steering::default()),
            approval: Default::default(),
            agent_inbox: Mutex::new(crate::agents::AgentInbox::default()),
            agent_finishing: AtomicBool::new(false),
            agent_finish_notify: tokio::sync::Notify::new(),
            #[cfg(test)]
            agent_finish_gate: Mutex::new(None),
            guard: parking_lot::Mutex::new(None),
            goal_armed: crate::goal::GoalArmed::new(),
            goal_progress: Default::default(),
            goal_active_id: parking_lot::Mutex::new(None),
            goal_op: tokio::sync::Mutex::new(()),
            grok_prefire: crate::compact::grok_build::prefire::PrefireState::default(),
            sandbox_grants: Default::default(),
            sandbox_scratch: scratch,
            last_control_caps: parking_lot::Mutex::new(None),
            pending_suspend: parking_lot::Mutex::new(None),
        }
    }

    pub(crate) fn sandbox_grants(
        &self,
        epoch: &Arc<crate::session::PermissionEpoch>,
    ) -> Arc<RwLock<crate::sandbox::SandboxGrants>> {
        let mut cached = self.sandbox_grants.lock();
        if !std::ptr::eq(cached.epoch.as_ptr(), Arc::as_ptr(epoch)) {
            // 已失效的调用不得把新代授权换回旧代。
            if epoch.changed.is_cancelled() {
                return Arc::default();
            }
            cached.epoch = Arc::downgrade(epoch);
            cached.grants = Arc::default();
        }
        Arc::clone(&cached.grants)
    }

    fn context_files(&self) -> Arc<ContextFilesCache> {
        Arc::clone(&self.context_files.lock())
    }

    /// 替换整代缓存：旧读者可以完成，但不会覆盖新分支或新配置的结果。
    pub(super) fn invalidate_context_files(&self) {
        *self.context_files.lock() = Arc::default();
    }

    /// 调用方须持有提示锁，等待前一次子代理收尾后才能重建注册表条目。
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
}

// 仅用作内存缓存键，NUL 禁止与真实项目路径重合。
fn resource_key(path: &Path) -> PathBuf {
    let mut key = path.to_owned();
    if let Some(env) = moc_shared::environment::current() {
        key.push(format!("\0{}", env.id));
    }
    key
}
impl CoreInner {
    pub(crate) fn config(&self) -> Arc<ResolvedConfig> {
        self.scoped_config()
            .unwrap_or_else(|| Arc::clone(&self.config.read()))
    }

    /// 与 `cache_project_config` 采用相同的锁序，避免新全局配置配上旧项目快照。
    pub(super) fn install_config(&self, mut config: Arc<ResolvedConfig>) {
        {
            let mut generation = self.policy_epoch.write();
            let mut current = self.config.write();
            self.client.set_proxy(config.network.models.clone());
            if current.network.web_fetch == config.network.web_fetch {
                Arc::make_mut(&mut config).fetch_pool = Arc::clone(&current.fetch_pool);
            }
            *current = config;
            self.project_configs.write().clear();
            *generation += 1;
        }
        self.reset_provider_gates();
    }

    pub(crate) fn effective_web_render_options(
        &self,
        caps: &ClientCapabilitySnapshot,
        subagent: bool,
    ) -> crate::system_prompt::WebRenderOptions {
        if subagent {
            return crate::system_prompt::WebRenderOptions::default();
        }
        let webui = caps.frontend == "webui";
        if !webui && !caps.web_widgets {
            return crate::system_prompt::WebRenderOptions::default();
        }
        let state = crate::config::web::load(&self.config().home)
            .map(|doc| doc.state)
            .unwrap_or_default();
        crate::system_prompt::WebRenderOptions {
            webui,
            widgets: caps.web_widgets && state.widgets,
            sketches: caps.web_widgets && state.sketches,
            visual_boost: webui && state.visual_boost,
        }
    }
}

/// 会话级按需注入的内置 skill 开关。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BuiltinSkillFlags {
    pub web_widgets: bool,
    pub web_sketches: bool,
    pub image_gen: bool,
    pub swarm: Option<crate::swarm::Role>,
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
        let hub = SessionEventHub::new(
            session_id.to_owned(),
            epoch,
            Arc::clone(&self.next_status_version),
            broadcaster,
        );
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

    /// 执行不依赖广播。只通知已经存在的根会话和子会话订阅，不唤醒休眠代理。
    pub(super) fn publish_permission_change(
        &self,
        root: &str,
        permission: moc_protocol::SessionPermission,
    ) {
        let hubs: Vec<_> = self
            .session_hubs
            .lock()
            .iter()
            .filter(|(id, hub)| {
                id.as_str() == root || hub.permission_root.get().is_some_and(|id| id == root)
            })
            .map(|(_, hub)| Arc::clone(hub))
            .collect();
        for hub in hubs {
            hub.publish(None, SessionUpdate::PermissionChanged { permission });
        }
    }

    /// 在 RPC 响应返回前等待发起连接排空该会话已入队的通知，保证通知先于响应送达。
    pub(crate) async fn flush_session_updates_for_connection(
        &self,
        session_id: &str,
        connection_id: u64,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        if let Some(hub) = self.session_hub_if_present(session_id) {
            hub.flush_connection(connection_id).await;
        }
    }

    /// 卸载或删除会话时停用事件中心、撤销挂起交互并清理旧订阅。
    pub(crate) fn unload_session_hub(&self, session_id: &str, deleted: bool) {
        self.operations.clear_session_holds(session_id);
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

    /// 摘要或技能配置变化时，已打开的技能列表与后续提示共用新索引。
    pub(crate) fn invalidate_skills(&self) {
        self.skill_indexes.write().clear();
        self.broadcast_skills_changed();
    }

    pub(crate) fn broadcast_skills_changed(&self) {
        broadcast_skills_changed(&self.global_sinks);
    }

    /// 返回当前内存中所有活跃会话的状态摘要及字段预热标记（供 `session/list` 合并冷扫描兜底字段）。
    pub(crate) fn all_session_statuses_with_hydration(
        &self,
    ) -> Vec<super::events::SessionStatusEntry> {
        let hubs: Vec<Arc<SessionEventHub>> = self.session_hubs.lock().values().cloned().collect();
        hubs.into_iter()
            .filter_map(|hub| hub.status_summary_entry())
            .collect()
    }

    /// 连接彻底关闭时回收全部连接级资源，不影响正在运行的 Core 操作；
    /// 返回因本连接断开而解除续跑让位（`continuation_holds` 归零）的会话 ID 列表。
    pub(crate) fn on_connection_closed(self: &Arc<Self>, connection_id: u64) -> Vec<String> {
        self.capabilities.write().remove(&connection_id);
        self.clients.write().remove(&connection_id);
        self.global_sinks.lock().remove(&connection_id);
        self.mcp_status_sinks.lock().remove(&connection_id);
        self.web_state_sinks.lock().remove(&connection_id);
        self.web_session_meta_sinks.lock().remove(&connection_id);
        self.history_transfers
            .lock()
            .remove_connection(connection_id);
        self.context_views.lock().remove_connection(connection_id);
        let hubs: Vec<Arc<SessionEventHub>> = self.session_hubs.lock().values().cloned().collect();
        for hub in hubs {
            let was_attached = hub.has_connection(connection_id);
            hub.remove_connection(connection_id);
            if was_attached && !hub.has_subscribers() {
                self.schedule_idle_unload(hub.session_id());
                self.worktree_departures
                    .lock()
                    .insert(hub.session_id().to_owned());
            }
        }
        self.operations.clear_connection_holds(connection_id)
    }

    pub(super) fn schedule_idle_unload(self: &Arc<Self>, sid: &str) {
        let Some(record) = self.sessions.get_loaded(sid) else {
            return;
        };
        record.disconnected();
        let stamp = record.last_accessed_ms();
        let record = Arc::downgrade(&record);
        let inner = Arc::downgrade(self);
        let sid = sid.to_owned();
        moc_shared::task::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let (Some(inner), Some(record)) = (inner.upgrade(), record.upgrade()) else {
                return;
            };
            if inner.shutdown.is_cancelled()
                || record.last_accessed_ms() != stamp
                || inner.sessions.check_record(&sid, &record).is_err()
            {
                return;
            }
            let protected = inner.live_agent_protected_ids().await;
            inner
                .try_evict_idle_session(&sid, &record, &protected)
                .await;
        });
    }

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
            review_origin: matches!(frontend.as_str(), "tui" | "webui"),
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
                    review_origin: fallback.review_origin,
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
            return ClientCapabilitySnapshot {
                review_origin: fallback.review_origin,
                ..cached
            };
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
    pub(crate) fn provider_gate(&self, provider_id: &str) -> Arc<crate::concurrency::ProviderGate> {
        if let Some(gate) = self.provider_gates.read().get(provider_id).cloned() {
            return gate;
        }
        let mut gates = self.provider_gates.write();
        Arc::clone(gates.entry(provider_id.to_owned()).or_default())
    }

    /// 恢复旧会话时按当前项目配置重新解析限流范围，兼容带思考等级和 Fusion 的选择器。
    pub(crate) fn recovery_key(
        &self,
        cwd: &str,
        selector: &str,
    ) -> Option<crate::concurrency::RateKey> {
        let config = self.project_config(Path::new(cwd)).ok()?;
        Some(config.resolve_model(selector).ok()?.rate_key())
    }

    /// 配置保存重载后清空所有供应商的冷却与熔断状态（不破坏在飞并发计数）。
    pub(crate) fn reset_provider_gates(&self) {
        let gates: Vec<Arc<crate::concurrency::ProviderGate>> =
            self.provider_gates.read().values().cloned().collect();
        for gate in gates {
            gate.reset_backoff();
        }
    }

    /// 按优先级与估算输入 token 向供应商门控器申请发射许可，并在门禁阻塞时通知调用方。
    pub(crate) async fn provider_permit_with_notice(
        &self,
        model: &crate::ResolvedModel,
        priority: crate::concurrency::RequestPriority,
        estimated_tokens: u64,
        cancel: &tokio_util::sync::CancellationToken,
        probe_deadline: Option<tokio::time::Instant>,
        mut on_wait: impl FnMut(crate::concurrency::GateWait),
    ) -> Result<crate::concurrency::ProviderPermit, CoreError> {
        let gate = self.provider_gate(&model.provider_id);
        gate.acquire_model(
            model,
            priority,
            estimated_tokens,
            cancel,
            probe_deadline,
            |wait| {
                match wait {
                    crate::concurrency::GateWait::Cooldown(remaining) => {
                        if remaining >= std::time::Duration::from_millis(200) {
                            tracing::info!(
                                provider = %model.provider_id,
                                wait_ms = remaining.as_millis() as u64,
                                scope = ?model.rate_scope,
                                "处于限流冷却期，等待单探针放行"
                            );
                        }
                    }
                    crate::concurrency::GateWait::Concurrency {
                        in_flight,
                        limit,
                        probing,
                        model_limited,
                    } => {
                        tracing::info!(
                            provider = %model.provider_id,
                            model = %model.model_id,
                            model_limited,
                            in_flight,
                            limit,
                            probing,
                            "并发槽位已满，排队等待发送请求"
                        );
                    }
                }
                on_wait(wait);
            },
        )
        .await
        .ok_or(CoreError::Cancelled)
    }

    /// 按优先级与估算输入 token 向供应商门控器申请发射许可。
    pub(crate) async fn provider_permit_with(
        &self,
        model: &crate::ResolvedModel,
        priority: crate::concurrency::RequestPriority,
        estimated_tokens: u64,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<crate::concurrency::ProviderPermit, CoreError> {
        self.provider_permit_with_notice(model, priority, estimated_tokens, cancel, None, |_| {})
            .await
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

    /// 工具和 Web 生图共用同一调度器。只重试上游明确的限流拒绝，避免重放可能已计费的生成。
    pub(crate) async fn request_images(
        &self,
        model: &crate::ResolvedModel,
        priority: crate::concurrency::RequestPriority,
        prompt: &str,
        inputs: &[moc_llm::ImageInputFile],
        params: &moc_llm::ImageGenParams,
    ) -> Result<moc_llm::ImageGenResponse, moc_llm::ImageGenError> {
        let retry = &model.llm.retry;
        let mut attempt = 0;
        loop {
            // 两个调用方均在外层 select 取消整个 future，等待守卫和请求许可随之释放。
            let mut permit = self
                .provider_permit_with(model, priority, 0, &self.shutdown)
                .await
                .map_err(|error| moc_llm::ImageGenError::Transport(error.to_string()))?;
            attempt += 1;
            let result = self
                .client
                .generate_images(&model.llm, prompt, inputs, params)
                .await;
            match &result {
                Ok(_) => permit.report_success(),
                Err(moc_llm::ImageGenError::Upstream(api)) => {
                    permit.report_api_error(api, retry);
                    if api.is_rate_limit()
                        && let Some(delay) = retry.delay(attempt, api.retry_after)
                    {
                        drop(permit);
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                Err(_) => {}
            }
            return result;
        }
    }

    /// 该会话是否正在随进程或会话树休眠，且未被用户显式取消。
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
    pub(crate) fn touch_cwd(&self, canonical_cwd: &Path) {
        self.cwd_last_used
            .lock()
            .insert(canonical_cwd.to_path_buf(), std::time::Instant::now());
    }

    pub(crate) fn project_config(&self, cwd: &Path) -> Result<Arc<ResolvedConfig>, CoreError> {
        let key = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        self.touch_cwd(&key);
        if moc_shared::environment::current().is_none()
            && let Some(config) = self.project_configs.read().get(&key).cloned()
        {
            return Ok(config);
        }
        let base = self.config();
        let config = Arc::new(base.for_project(&key)?);
        self.cache_project_config(key, &base, &config);
        Ok(config)
    }

    fn cache_project_config(
        &self,
        key: PathBuf,
        base: &Arc<ResolvedConfig>,
        config: &Arc<ResolvedConfig>,
    ) {
        // 读取期间保存了配置时，旧快照只供发起读取的一方使用。
        let mut generation = self.policy_epoch.write();
        let current = self.config.read();
        if Arc::ptr_eq(&current, base) {
            let mut cache = self.project_configs.write();
            if cache
                .get(&key)
                .is_some_and(|old| old.policy != config.policy)
            {
                *generation += 1;
            }
            cache.insert(key, Arc::clone(config));
        }
    }

    pub(super) async fn config_for_key(
        &self,
        key: &Path,
        cache: bool,
    ) -> Result<Arc<ResolvedConfig>, CoreError> {
        if cache
            && moc_shared::environment::current().is_none()
            && let Some(config) = self.project_configs.read().get(key).cloned()
        {
            return Ok(config);
        }
        let base = self.config();
        let source = Arc::clone(&base);
        let cwd = key.to_owned();
        let config =
            moc_shared::task::spawn_blocking(move || source.for_project(cwd).map(Arc::new))
                .await
                .map_err(|error| CoreError::Config(error.to_string()))??;
        if cache {
            self.cache_project_config(key.to_owned(), &base, &config);
        }
        Ok(config)
    }

    pub(crate) async fn prompt_project(
        &self,
        session_id: &str,
        cwd: &Path,
    ) -> Result<PromptProject, CoreError> {
        // 先取缓存代，避免配置保存后把本次准备的旧配置写入新代。
        let context_files = self.runtime(session_id).await.context_files();
        let key = project_key(cwd).await;
        self.touch_cwd(&key);
        Ok(PromptProject {
            config: self.config_for_key(&key, true).await?,
            paths: Arc::new(ProjectPaths::new(cwd)),
            context_files,
        })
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

    /// 所有托管操作共用一个 Tokio 任务类型。停机与任务登记在同一把锁下交接，
    /// 已登记的操作收到取消后仍须跑完收尾，不能直接丢弃 future。
    pub(super) async fn spawn_operation(
        &self,
        cancel: tokio_util::sync::CancellationToken,
        mut running: futures_util::future::BoxFuture<'static, ()>,
    ) -> bool {
        let mut prompts = self.prompts.lock().await;
        if self.shutdown.is_cancelled() {
            return false;
        }
        while let Some(result) = prompts.try_join_next() {
            if let Err(error) = result {
                tracing::error!(%error, "会话操作任务失败");
            }
        }
        let shutdown = self.shutdown.clone();
        prompts.spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    cancel.cancel();
                    running.await;
                }
                () = &mut running => {}
            }
        });
        true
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
    ) -> impl Future<Output = bool> + Send + '_ {
        let cancel = guard.cancel.clone();
        let task_inner = Arc::clone(inner);
        let task = async move {
            let session_id = params.session_id.clone();
            let result = prompt::run_prompt_with_lock(
                task_inner.clone(),
                op_ctx.clone(),
                guard,
                params,
                record.clone(),
                prompt_lock,
                run,
            )
            .await;
            if let Err(error) = result {
                super::queue::failed(&task_inner, &record, &op_ctx).await;
                tracing::warn!(session_id = %session_id, %error, "后台续跑提示执行失败");
            }
        };
        inner.spawn_operation(cancel, Box::pin(task))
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
                super::interactions::Reviewer::Standard,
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
        reviewer: super::interactions::Reviewer,
    ) -> super::interactions::InteractionOutcome {
        let root_id = self.root_session_id(&op.session_id).await;
        let target_hub = self.session_hub(&root_id);
        if reviewer == super::interactions::Reviewer::Personal
            && !self.personal_control(&target_hub, None)
        {
            return super::interactions::InteractionOutcome::Unavailable(None);
        }
        self.interactions
            .request(
                target_hub,
                op.session_id.clone(),
                op.operation_id.clone(),
                moc_protocol::methods::InteractionPayload::Permission { params },
                reviewer,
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
        let key = project_key(cwd).await;
        self.mcp_manager(&key, true, None).await
    }

    pub(crate) async fn prompt_mcp(
        &self,
        project: &PromptProject,
    ) -> Result<Arc<moc_mcp::McpManager>, CoreError> {
        self.mcp_manager(&project.config.cwd, true, Some(&project.paths))
            .await
    }

    /// 取或建该项目的 MCP 管理器；仅在未命中时解析配置。
    /// `cache_empty` 为假时若解析出空 server 列表则不写入缓存，避免预热把空项目锁死在缓存里。
    /// 配置解析失败时不缓存空管理器，而是记录错误供前端展示与 `/mcp reconnect` 重试。
    async fn mcp_manager(
        &self,
        key: &Path,
        cache_empty: bool,
        paths: Option<&Arc<ProjectPaths>>,
    ) -> Result<Arc<moc_mcp::McpManager>, CoreError> {
        self.touch_cwd(key);
        let scope = resource_key(key);
        if let Some(manager) = self.mcp_managers.lock().await.get(&scope) {
            return Ok(Arc::clone(manager));
        }
        let key = key.to_owned();
        // 解析期间可保存设置；拿到发布锁后复核，避免旧配置覆盖刚失效的管理器或错误。
        let (parsed, mut managers, route) = loop {
            let base = self.config();
            let resolved = self.config_for_key(&key, cache_empty).await?;
            let paths = paths.filter(|paths| paths.cwd == resolved.cwd).cloned();
            let parsed = moc_shared::task::spawn_blocking(move || match paths {
                Some(paths) => resolved.mcp_servers_for(&paths),
                None => resolved.mcp_servers(),
            })
            .await
            .map_err(|error| CoreError::Config(error.to_string()))?;
            let managers = self.mcp_managers.lock().await;
            if let Some(existing) = managers.get(&scope) {
                return Ok(Arc::clone(existing));
            }
            if Arc::ptr_eq(&base, &self.config()) {
                break (parsed, managers, base.network.mcp.clone());
            }
        };
        let (servers, config_ok) = match parsed {
            Ok(servers) => {
                self.mcp_config_errors.write().remove(&scope);
                (servers, true)
            }
            Err(error) => {
                tracing::error!(%error, cwd = %key.display(), "MCP 配置解析失败，跳过全部 server");
                self.mcp_config_errors
                    .write()
                    .insert(scope.clone(), error.to_string());
                (Vec::new(), false)
            }
        };
        let manager = moc_mcp::McpManager::with_proxy(servers, self.shutdown.child_token(), route);
        let watch = !manager.is_empty();
        if config_ok && (cache_empty || watch) {
            managers.insert(scope, Arc::clone(&manager));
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
        let scope = moc_shared::environment::current()
            .map(|env| env.id)
            .unwrap_or_default();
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
                broadcast_mcp_status(&sinks, scope, snapshot).await;
            }
        });
    }

    /// 登记接收全局通知（`mcp/status_updated`、`session/status_updated`、`skills/progress`）的连接。
    pub(crate) fn register_connection_sinks(
        &self,
        connection_id: u64,
        sink: moc_protocol::UpdateSink,
    ) {
        self.mcp_status_sinks.lock().insert(
            connection_id,
            (
                moc_shared::environment::current()
                    .map(|env| env.id)
                    .unwrap_or_default(),
                sink.clone(),
            ),
        );
        self.global_sinks.lock().insert(connection_id, sink);
    }

    /// 登记接收 `mcp/status_updated` 通知的连接。
    pub(crate) fn register_mcp_sink(&self, connection_id: u64, sink: moc_protocol::UpdateSink) {
        self.mcp_status_sinks.lock().insert(
            connection_id,
            (
                moc_shared::environment::current()
                    .map(|env| env.id)
                    .unwrap_or_default(),
                sink,
            ),
        );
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

    /// 惰性启动后台空闲维护任务（每 60s 回收离线空闲会话、孤儿 runtime、超时工作区缓存与词表/图片缓存）。
    pub(crate) fn ensure_maintenance(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self
            .maintenance_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let weak = Arc::downgrade(self);
            let shutdown = self.shutdown.clone();
            moc_shared::task::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // 跳过立即触发的首拍，等首个 60s 周期后再扫描。
                tick.tick().await;
                let mut next_sweep = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => break,
                        _ = tick.tick() => {
                            let Some(inner) = weak.upgrade() else {
                                break;
                            };
                            inner.run_idle_maintenance().await;
                            if tokio::time::Instant::now() >= next_sweep {
                                let policy = inner.config().session.retention.clone();
                                if let Err(error) = inner.sessions.reclaim_runtime_files(&policy).await {
                                    tracing::warn!(%error, "回收会话运行缓存失败");
                                }
                                next_sweep = tokio::time::Instant::now() + std::time::Duration::from_secs(86_400);
                            }
                        }
                    }
                }
            });
        }
    }

    /// 惰性启动后台在线模型价格定时同步循环：
    /// 启动后立即检查是否有缺失或过期的价格源；之后每 60s 或配置变更时重新检查并按间隔拉取，
    /// 同步完成后经 `pricing/updated` 扇出给全部在线前端。
    pub(crate) fn ensure_pricing_sync(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self
            .pricing_sync_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let weak = Arc::downgrade(self);
            let shutdown = self.shutdown.clone();
            moc_shared::task::spawn(async move {
                // 启动时立即做一次到期检查（不阻塞启动路径），随后按 60s 节拍或配置变更事件唤醒。
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let config = inner.config();
                    if let Some(status) = inner.pricing.refresh_if_due(&config).await {
                        inner.broadcast_pricing_updated(status);
                    }
                    let pricing = Arc::clone(&inner.pricing);
                    drop(inner);
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => break,
                        _ = pricing.wait_config_change() => {}
                        _ = tick.tick() => {}
                    }
                }
            });
        }
    }

    /// 向所有已连接客户端异步扇出 `pricing/updated`，不阻塞调用方。
    pub(crate) fn broadcast_pricing_updated(
        &self,
        status: moc_protocol::methods::PricingCatalogStatus,
    ) {
        let sinks = Arc::clone(&self.global_sinks);
        let targets: Vec<(u64, moc_protocol::UpdateSink)> = sinks
            .lock()
            .iter()
            .map(|(id, sink)| (*id, sink.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        moc_shared::task::spawn(async move {
            let dead: Vec<u64> =
                futures_util::future::join_all(targets.into_iter().map(|(id, sink)| {
                    let status = status.clone();
                    async move {
                        matches!(
                            sink.notify::<moc_protocol::methods::PricingUpdated>(status)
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
        });
    }

    /// 收集当前仍处于活跃/待恢复状态的子代理及其父会话 ID，以及处于活跃/布防态的蜂群根会话 ID，
    /// 防止空闲回收误卸运行中的代理树或解除蜂群布防。
    pub(super) async fn live_agent_protected_ids(&self) -> std::collections::HashSet<String> {
        let mut protected = {
            let registry = self.agents.lock().await;
            let mut protected = std::collections::HashSet::new();
            for runtime in registry.items.values() {
                if crate::agents::live(runtime.info.status) || runtime.info.auto_recovering {
                    protected.insert(runtime.info.id.clone());
                    protected.insert(runtime.info.parent_id.clone());
                }
            }
            protected
        };
        let runtimes = self.runtimes.lock().await;
        for (id, rt) in runtimes.iter() {
            if swarm_keeps_runtime_alive(rt) {
                protected.insert(id.clone());
            }
        }
        protected
    }

    /// 在不中断任何在途操作、在线订阅或未持久化空会话的前提下，安全卸载单个空闲会话并级联释放关联资源。
    async fn try_evict_idle_session(
        &self,
        session_id: &str,
        record: &Arc<crate::session::SessionRecord>,
        protected_ids: &std::collections::HashSet<String>,
    ) -> bool {
        if protected_ids.contains(session_id)
            || self.operations.is_session_busy(session_id)
            || record.has_rewind_stash()
        {
            return false;
        }
        if self
            .session_hub_if_present(session_id)
            .is_some_and(|hub| hub.has_subscribers() || hub.has_pending_interactions())
        {
            return false;
        }
        let Ok(_files) = record.files.try_write() else {
            return false;
        };
        let Ok(_prompt) = record.try_prompt_lock() else {
            return false;
        };
        let Ok(_change) = record.permission_change.try_lock() else {
            return false;
        };
        let Ok(mut gate) = record.lease_gate.try_lock() else {
            return false;
        };
        if gate.disk.claim.is_some() || gate.interrupt.is_some() {
            return false;
        }
        // 拿到提示锁后二次校验，封死抢锁窗口内的并发附着、提交或交互。
        if self.operations.is_session_busy(session_id)
            || record.has_rewind_stash()
            || !record.is_persisted().await
            || self
                .session_hub_if_present(session_id)
                .is_some_and(|hub| hub.has_subscribers() || hub.has_pending_interactions())
        {
            return false;
        }
        if let Some(runtime) = self.runtimes.lock().await.get(session_id).cloned() {
            let has_running_jobs = runtime
                .jobs
                .list()
                .iter()
                .any(|job| job.status == moc_protocol::methods::JobStatus::Running);
            let has_pending_inbox = !runtime.agent_inbox.lock().await.messages.is_empty();
            if has_running_jobs
                || has_pending_inbox
                || runtime.goal_armed.is_armed()
                || runtime.agent_finishing.load(Ordering::Acquire)
                || swarm_keeps_runtime_alive(&runtime)
            {
                return false;
            }
        }
        let is_subagent = record.state.lock().await.session.is_subagent();
        if !is_subagent {
            self.browser.end_borrow(session_id).await;
            self.browser.close_session(session_id).await;
        }
        self.sessions.cache_record_listing(record).await;
        let removed_runtime = {
            let mut runtimes = self.runtimes.lock().await;
            if runtimes.get(session_id).is_some_and(|rt| {
                rt.goal_armed.is_armed()
                    || rt.agent_finishing.load(Ordering::Acquire)
                    || swarm_keeps_runtime_alive(rt)
            }) || self.operations.is_session_busy(session_id)
                || self
                    .session_hub_if_present(session_id)
                    .is_some_and(|hub| hub.has_subscribers() || hub.has_pending_interactions())
            {
                return false;
            }
            let Ok(_closing) = self.operations.close_idle(session_id) else {
                return false;
            };
            self.unload_session_hub(session_id, false);
            self.sessions.unload_locked(session_id, record, &mut gate);
            self.context_views.lock().remove_session(session_id);
            runtimes.remove(session_id)
        };
        drop(removed_runtime);
        true
    }

    /// 子代理终态收尾后调用：保留刚完成与最近 1 个热子代理以兼顾紧随其后的唤醒/查看，
    /// 立即卸载更早的已脱离终态子代理会话，防止大规模子代理扇出常驻堆内存。
    pub(crate) async fn evict_excess_terminal_subagents(&self, keep_id: &str) {
        const MAX_WARM_TERMINAL_SUBAGENTS: usize = 2;
        let protected = self.live_agent_protected_ids().await;
        let loaded = self.sessions.loaded_records();
        let mut candidates = Vec::new();
        for (id, record) in loaded {
            if id == keep_id || protected.contains(&id) {
                continue;
            }
            let is_subagent = record.state.lock().await.session.is_subagent();
            if is_subagent {
                candidates.push((id, record.last_accessed_ms(), record));
            }
        }
        if candidates.len() < MAX_WARM_TERMINAL_SUBAGENTS {
            return;
        }
        // 按最近访问升序，最旧的优先淘汰，保留 keep_id + 1 个最新热子代理。
        candidates.sort_unstable_by_key(|(_, accessed, _)| *accessed);
        let to_evict = candidates
            .len()
            .saturating_sub(MAX_WARM_TERMINAL_SUBAGENTS - 1);
        for (id, _, record) in candidates.into_iter().take(to_evict) {
            self.try_evict_idle_session(&id, &record, &protected).await;
        }
    }

    /// 定期空闲维护：回收脱离前端的空闲会话、孤儿运行态、过期工作区缓存与词表/图片缓存。
    pub(crate) async fn run_idle_maintenance(&self) {
        const MAX_IDLE_SESSIONS: usize = 4;
        const MAX_IDLE_BYTES: usize = 64 * 1024 * 1024;
        const IDLE_SESSION_TTL_MS: u64 = 30_000;
        const IDLE_SUBAGENT_TTL_MS: u64 = 5 * 60 * 1000;
        const CWD_CACHE_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

        moc_tok::trim_idle();
        self.client.trim_idle_caches();

        let protected = self.live_agent_protected_ids().await;
        let loaded = self.sessions.loaded_records();
        let loaded_ids: std::collections::HashSet<&str> =
            loaded.iter().map(|(id, _)| id.as_str()).collect();

        // 1. 清理已被 SessionTable 只读 LRU 逐出、但仍残留在 runtimes / hubs / context_views 的孤儿项。
        let orphan_runtime_ids: Vec<String> = {
            let runtimes = self.runtimes.lock().await;
            runtimes
                .iter()
                .filter_map(|(id, rt)| {
                    if loaded_ids.contains(id.as_str())
                        || protected.contains(id)
                        || self.operations.is_session_busy(id)
                        || rt.agent_finishing.load(Ordering::Acquire)
                        || rt.goal_armed.is_armed()
                        || swarm_keeps_runtime_alive(rt)
                        || rt
                            .jobs
                            .list()
                            .iter()
                            .any(|job| job.status == moc_protocol::methods::JobStatus::Running)
                        || self.session_hub_if_present(id).is_some_and(|hub| {
                            hub.has_subscribers() || hub.has_pending_interactions()
                        })
                    {
                        None
                    } else {
                        Some(id.clone())
                    }
                })
                .collect()
        };
        if !orphan_runtime_ids.is_empty() {
            let mut runtimes = self.runtimes.lock().await;
            let mut views = self.context_views.lock();
            for id in &orphan_runtime_ids {
                runtimes.remove(id);
                views.remove_session(id);
            }
            drop(views);
            drop(runtimes);
            for id in orphan_runtime_ids {
                self.unload_session_hub(&id, false);
            }
        }
        let orphan_hub_ids: Vec<String> = self
            .session_hubs
            .lock()
            .iter()
            .filter_map(|(id, hub)| {
                if !loaded_ids.contains(id.as_str())
                    && !protected.contains(id)
                    && !self.operations.is_session_busy(id)
                    && !hub.has_subscribers()
                    && !hub.has_pending_interactions()
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        for id in orphan_hub_ids {
            self.unload_session_hub(&id, false);
        }

        // 2. 回收已持久化、无前端附着且超预算或超空闲 TTL 的会话与子代理。
        let now_ms = crate::session::store::now_ms();
        let mut detached_candidates = Vec::new();
        for (id, record) in loaded {
            if protected.contains(&id)
                || self.operations.is_session_busy(&id)
                || record.has_rewind_stash()
                || self
                    .session_hub_if_present(&id)
                    .is_some_and(|hub| hub.has_subscribers() || hub.has_pending_interactions())
            {
                continue;
            }
            if !record.is_persisted().await {
                continue;
            }
            let is_subagent = record.state.lock().await.session.is_subagent();
            detached_candidates.push((
                id,
                record.last_accessed_ms(),
                record.cache_bytes(),
                is_subagent,
                record,
            ));
        }
        detached_candidates.sort_unstable_by_key(|(_, accessed, _, _, _)| *accessed);
        let mut remaining_count = detached_candidates.len();
        let mut remaining_bytes: usize = detached_candidates
            .iter()
            .fold(0usize, |sum, (_, _, size, _, _)| sum.saturating_add(*size));
        for (id, accessed, size, is_subagent, record) in detached_candidates {
            let idle_ms = now_ms.saturating_sub(accessed);
            let ttl_ms = if is_subagent {
                IDLE_SUBAGENT_TTL_MS
            } else {
                IDLE_SESSION_TTL_MS
            };
            let over_budget =
                remaining_count > MAX_IDLE_SESSIONS || remaining_bytes > MAX_IDLE_BYTES;
            let expired = idle_ms >= ttl_ms;
            if (over_budget && idle_ms >= IDLE_SESSION_TTL_MS) || expired {
                if self.try_evict_idle_session(&id, &record, &protected).await {
                    remaining_count = remaining_count.saturating_sub(1);
                    remaining_bytes = remaining_bytes.saturating_sub(size);
                }
            } else if idle_ms >= IDLE_SESSION_TTL_MS {
                // 留在内存里的最后一个脱离会话，释放其可能高达 16 MiB 的编辑撤销栈。
                if let Some(runtime) = self.runtimes.lock().await.get(&id).cloned() {
                    runtime.anchors.clear_undo();
                }
            }
        }

        // 3. 清理超过 15 分钟未被任何已加载会话引用的工作区级缓存（保留启动默认工作区）。
        let mut active_cwds = std::collections::HashSet::new();
        let boot_cwd = self.config().cwd.clone();
        active_cwds.insert(std::fs::canonicalize(&boot_cwd).unwrap_or(boot_cwd));
        for (_, record) in self.sessions.loaded_records() {
            let cwd_str = record.state.lock().await.session.cwd.clone();
            let path = std::path::PathBuf::from(cwd_str);
            active_cwds.insert(std::fs::canonicalize(&path).unwrap_or(path));
        }
        let stale_cwds: Vec<std::path::PathBuf> = {
            let now = std::time::Instant::now();
            self.cwd_last_used
                .lock()
                .iter()
                .filter_map(|(cwd, last)| {
                    if !active_cwds.contains(cwd)
                        && now.saturating_duration_since(*last) >= CWD_CACHE_IDLE_TTL
                    {
                        Some(cwd.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };
        if !stale_cwds.is_empty() {
            let mut managers_to_shutdown = Vec::new();
            {
                let mut configs = self.project_configs.write();
                let mut skills = self.skill_indexes.write();
                let mut errors = self.mcp_config_errors.write();
                let mut touched = self.cwd_last_used.lock();
                for cwd in &stale_cwds {
                    configs.remove(cwd);
                    skills.remove(cwd);
                    errors.remove(cwd);
                    touched.remove(cwd);
                }
            }
            {
                let mut plugins = self.plugin_hosts.lock().await;
                for cwd in &stale_cwds {
                    plugins.remove(cwd);
                }
            }
            {
                let mut managers = self.mcp_managers.lock().await;
                for cwd in &stale_cwds {
                    if let Some(manager) = managers.remove(cwd) {
                        managers_to_shutdown.push(manager);
                    }
                }
            }
            self.workspace_files.evict(&stale_cwds);
            for manager in managers_to_shutdown {
                manager.shutdown().await;
            }
        }

        // 5 分钟兜底巡检，与启动、任务结束和离开会话共用同一判定。
        const WORKTREE_GC_INTERVAL_MS: u64 = 5 * 60 * 1000;
        {
            let last_gc = self.last_worktree_gc_ms.load(Ordering::Relaxed);
            if now_ms.saturating_sub(last_gc) >= WORKTREE_GC_INTERVAL_MS
                && self
                    .last_worktree_gc_ms
                    .compare_exchange(last_gc, now_ms, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                crate::worktree::gc::maintain(self).await;
            }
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
                return cfg.browser_config();
            }
        }
        self.browser.config()
    }

    /// 在后台拉起该项目的 MCP 连接而不等待，让首次握手与用户输入重叠，首条提示不必干等。
    /// 不经项目配置缓存读取配置，且无 server 时不落入管理器缓存：避免在首个会话之前锁死项目配置；
    /// 已配置的 server 会进入管理器缓存供后续提示复用，配置变更经设置保存重载。
    pub(crate) async fn warm_mcp(&self, cwd: &Path) {
        let key = project_key(cwd).await;
        let manager = self.mcp_manager(&key, false, None).await;
        if let Ok(manager) = manager
            && !manager.is_empty()
        {
            manager.start().await;
            return;
        }
        // 配置错误不会创建非空管理器，因此没有状态监听任务；主动推送一次让前端立即可见。
        if let Some(config_error) = self
            .mcp_config_errors
            .read()
            .get(&resource_key(&key))
            .cloned()
        {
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
        let key = project_key(cwd).await;
        let manager = self.mcp_manager(&key, false, None).await?;
        if warm && !manager.is_empty() {
            manager.start().await;
        }
        let config_error = self
            .mcp_config_errors
            .read()
            .get(&resource_key(&key))
            .cloned();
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
        let key = project_key(cwd).await;
        if server.is_none() {
            let mut managers = self.mcp_managers.lock().await;
            let scope = resource_key(&key);
            if managers
                .get(&scope)
                .is_some_and(|manager| manager.is_empty())
            {
                managers.remove(&scope);
            }
        }
        let manager = self.mcp_manager(&key, false, None).await?;
        if manager.is_empty() {
            if let Some(name) = server {
                return Err(CoreError::Tool(format!("unknown MCP server `{name}`")));
            }
            let config_error = self
                .mcp_config_errors
                .read()
                .get(&resource_key(&key))
                .cloned();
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
        let config_error = self
            .mcp_config_errors
            .read()
            .get(&resource_key(&key))
            .cloned();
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
        moc_shared::task::spawn(async move {
            broadcast_mcp_status(
                &sinks,
                moc_shared::environment::current()
                    .map(|env| env.id)
                    .unwrap_or_default(),
                snapshot,
            )
            .await;
        });
    }

    /// 检查只读已加载且指纹仍有效的声明，不启动宿主或求值插件模块。
    pub(super) async fn cached_plugins(
        &self,
        config: &ResolvedConfig,
    ) -> Option<Arc<moc_plugin::PluginHost>> {
        let scope_key = resource_key(&config.cwd);
        let host = self.plugin_hosts.lock().await.get(&scope_key)?;
        let stamp = moc_plugin::fingerprint_async(
            config.cwd.clone(),
            config.home.clone(),
            config.plugins.settings(),
        )
        .await;
        if host.stamp() == stamp {
            Some(host)
        } else {
            self.plugin_hosts
                .lock()
                .await
                .remove_if_same(&scope_key, &host);
            None
        }
    }

    /// 获取该项目的插件宿主：新鲜度窗口内直接返回缓存，过期后在阻塞线程池校验指纹，
    /// 目录内容变了再重建。
    ///
    /// 缓存键是规范化后的工作目录，同时缓存原始路径到规范化键的映射以保证热命中零系统调用。
    /// 配置改动改不到插件文件，由保存配置时清空缓存并立即绕过新鲜度窗口重建。
    pub(crate) async fn project_plugins(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        self.project_plugins_inner(cwd, PluginRefreshMode::UseFreshnessTtl)
            .await
    }

    /// 绕过新鲜度窗口在阻塞线程池校验目录指纹：目录未变时复用既有宿主，目录改动则立即重建。
    /// 供 `plugin/list` 等显式检查接口使用。
    pub(crate) async fn refresh_project_plugins(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        self.project_plugins_inner(cwd, PluginRefreshMode::CheckFingerprint)
            .await
    }

    async fn project_plugins_inner(
        &self,
        cwd: &Path,
        mode: PluginRefreshMode,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        const PLUGIN_HOST_FRESHNESS_TTL: std::time::Duration = std::time::Duration::from_secs(2);

        let raw_scope_key = resource_key(cwd);
        let generation = if mode == PluginRefreshMode::UseFreshnessTtl {
            let now = tokio::time::Instant::now();
            let (fresh, generation) = {
                let cache = self.plugin_hosts.lock().await;
                (
                    cache.get_fresh(&raw_scope_key, now, PLUGIN_HOST_FRESHNESS_TTL),
                    cache.generation(),
                )
            };
            if let Some((canonical_key, host)) = fresh {
                self.touch_cwd(&canonical_key);
                return Ok(host);
            }
            generation
        } else {
            self.plugin_hosts.lock().await.generation()
        };

        // 以下文件系统与插件激活操作均不得持有 `self.plugin_hosts` 锁，也不能在 Tokio 工作线程上阻塞。
        let key = project_key(cwd).await;
        let scope_key = resource_key(&key);
        self.touch_cwd(&key);
        let config = self.config_for_key(&key, true).await?;
        let settings = config.plugins.settings();
        #[cfg(test)]
        self.plugin_scan_count.fetch_add(1, Ordering::Relaxed);
        let inventory =
            moc_plugin::scan_inventory(key.clone(), config.home.clone(), settings.clone()).await;

        if mode != PluginRefreshMode::ForceRebuild {
            let mut cache = self.plugin_hosts.lock().await;
            if let Some(host) = cache.refresh_if_matching(
                &raw_scope_key,
                &scope_key,
                inventory.stamp(),
                tokio::time::Instant::now(),
            ) {
                return Ok(host);
            }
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
        let host = moc_plugin::PluginHost::start_with_inventory(
            &settings,
            &reserved,
            Some(bridge),
            inventory,
        )
        .await;
        // 必须覆盖：命中的旧宿主指纹过期了，`or_insert` 会把它留下、丢掉刚加载的这份。
        self.plugin_hosts.lock().await.insert(
            &raw_scope_key,
            scope_key,
            key,
            Arc::clone(&host),
            tokio::time::Instant::now(),
            generation,
        );
        Ok(host)
    }

    /// 丢弃该项目的宿主缓存并立即绕过新鲜度窗口重建，忽略指纹；插件在本进程内被停用后靠它恢复。
    pub(crate) async fn reload_plugins(
        &self,
        cwd: &Path,
    ) -> Result<Arc<moc_plugin::PluginHost>, CoreError> {
        // 键必须与 `project_plugins` 一致：先按 canonicalize 后的 cwd 移除，再绕过新鲜度窗口重建。
        let key = project_key(cwd).await;
        self.plugin_hosts.lock().await.remove(&resource_key(&key));
        self.project_plugins_inner(&key, PluginRefreshMode::ForceRebuild)
            .await
    }

    fn skill_discovery(&self) -> SkillDiscovery {
        SkillDiscovery {
            project_configs: Arc::clone(&self.project_configs),
            skill_indexes: Arc::clone(&self.skill_indexes),
            skill_watcher: Arc::clone(&self.skill_watcher),
            global_sinks: Arc::clone(&self.global_sinks),
        }
    }

    /// 同步入口只供已在阻塞池内的资源操作使用。
    pub(crate) fn session_skills(
        &self,
        cwd: &Path,
        flags: BuiltinSkillFlags,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let config = self.project_config(cwd)?;
        self.skill_discovery()
            .session_skills(&ProjectPaths::new(cwd), &config, flags)
    }

    pub(super) async fn session_skills_async(
        self: &Arc<Self>,
        cwd: &Path,
        flags: BuiltinSkillFlags,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let inner = Arc::clone(self);
        let cwd = cwd.to_owned();
        moc_shared::task::spawn_blocking(move || inner.session_skills(&cwd, flags))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))?
    }

    pub(crate) async fn prompt_skills(
        &self,
        project: &PromptProject,
        flags: BuiltinSkillFlags,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let discovery = self.skill_discovery();
        let config = self.config_for_key(&project.config.cwd, true).await?;
        let paths = Arc::clone(&project.paths);
        moc_shared::task::spawn_blocking(move || discovery.session_skills(&paths, &config, flags))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))?
    }
}

#[derive(Default)]
pub(super) struct SkillWatcher {
    roots: HashSet<PathBuf>,
    watcher: Option<notify::RecommendedWatcher>,
}

struct SkillDiscovery {
    project_configs: Arc<RwLock<HashMap<PathBuf, Arc<ResolvedConfig>>>>,
    skill_indexes: Arc<RwLock<HashMap<PathBuf, Arc<crate::skills::SkillIndex>>>>,
    skill_watcher: Arc<parking_lot::Mutex<SkillWatcher>>,
    global_sinks: Arc<parking_lot::Mutex<HashMap<u64, moc_protocol::UpdateSink>>>,
}

impl SkillDiscovery {
    fn project_skills(
        &self,
        project: &ProjectPaths,
        config: &ResolvedConfig,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        // 先注册监听，再读取索引，覆盖首次扫描期间的目录变更。
        self.watch_skill_dirs(project, config);
        if let Some(index) = self.skill_indexes.read().get(&config.cwd).cloned() {
            return Ok(index);
        }
        let mut discovered = crate::skills::discovery::discover_project_index(
            project,
            &config.home,
            config.user_home.as_deref(),
            &config.skills,
        );
        crate::skills::cache::Cache::load(&config.home)?.apply(&mut discovered);
        let index = Arc::new(discovered);
        // 与配置保存、空闲回收保持相同锁序；失效前启动的扫描不再写入新索引。
        let configs = self.project_configs.read();
        if configs
            .get(&config.cwd)
            .is_some_and(|current| std::ptr::eq(current.as_ref(), config))
        {
            self.skill_indexes
                .write()
                .insert(config.cwd.clone(), Arc::clone(&index));
        }
        Ok(index)
    }

    fn watch_skill_dirs(&self, project: &ProjectPaths, config: &ResolvedConfig) {
        use notify::Watcher;
        let mut roots = Vec::new();
        if config.skills.moc_project || config.skills.agents_project {
            for dir in crate::skills::discovery::project_dirs(&project.cwd, project.git_root()) {
                if config.skills.moc_project {
                    roots.push(dir.join(".moc/skills"));
                }
                if config.skills.agents_project {
                    roots.push(dir.join(".agents/skills"));
                }
            }
        }
        roots.extend(
            config
                .skills
                .dirs
                .iter()
                .map(|dir| crate::config::expand_user_path(dir)),
        );
        if config.skills.moc_user {
            roots.push(config.home.join("skills"));
        }
        if config.skills.agents_user
            && let Some(home) = config.user_home.as_deref()
        {
            roots.push(home.join(".agents/skills"));
        }
        for root in roots.into_iter().filter(|root| root.is_dir()) {
            let key = std::fs::canonicalize(&root).unwrap_or(root);
            let mut state = self.skill_watcher.lock();
            let SkillWatcher { roots, watcher } = &mut *state;
            if roots.contains(&key) {
                continue;
            }
            if watcher.is_none() {
                let skill_indexes = Arc::clone(&self.skill_indexes);
                let global_sinks = Arc::clone(&self.global_sinks);
                let runtime_handle = tokio::runtime::Handle::try_current().ok();
                let pending_notify = Arc::new(std::sync::atomic::AtomicBool::new(false));
                match notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let event = match event {
                        Ok(event) => event,
                        Err(error) => {
                            tracing::warn!(%error, "技能目录监听失败");
                            return;
                        }
                    };
                    if !is_skill_mutation_event(&event) {
                        return;
                    }
                    skill_indexes.write().clear();
                    if pending_notify.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        return;
                    }
                    if let Some(handle) = &runtime_handle {
                        let skill_indexes = Arc::clone(&skill_indexes);
                        let global_sinks = Arc::clone(&global_sinks);
                        let pending_notify = Arc::clone(&pending_notify);
                        moc_shared::task::spawn_on(handle, async move {
                            tokio::time::sleep(SKILL_WATCH_DEBOUNCE).await;
                            pending_notify.store(false, std::sync::atomic::Ordering::Release);
                            skill_indexes.write().clear();
                            broadcast_skills_changed(&global_sinks);
                        });
                    } else {
                        pending_notify.store(false, std::sync::atomic::Ordering::Release);
                        broadcast_skills_changed(&global_sinks);
                    }
                }) {
                    Ok(created) => *watcher = Some(created),
                    Err(error) => {
                        tracing::warn!(%error, "创建技能目录监听器失败");
                        return;
                    }
                }
            }
            if let Some(watcher) = watcher.as_mut() {
                match watcher.watch(&key, notify::RecursiveMode::Recursive) {
                    Ok(()) => {
                        roots.insert(key);
                    }
                    Err(error) => tracing::warn!(path = %key.display(), %error, "监听技能目录失败"),
                }
            }
        }
    }
}

impl CoreInner {
    pub(crate) fn builtin_skill_flags_for_caps(
        &self,
        caps: &ClientCapabilitySnapshot,
        subagent: bool,
    ) -> BuiltinSkillFlags {
        let web = self.effective_web_render_options(caps, subagent);
        BuiltinSkillFlags {
            web_widgets: web.widgets,
            web_sketches: web.sketches,
            image_gen: !subagent,
            swarm: None,
        }
    }

    /// 根据请求上下文推导当前会话应注入的内置 skill 开关。
    pub(crate) fn builtin_skill_flags(
        &self,
        ctx: &RequestContext,
        subagent: bool,
    ) -> BuiltinSkillFlags {
        let caps =
            self.capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.builtin_skill_flags_for_caps(&caps, subagent)
    }
}

impl SkillDiscovery {
    /// 会话级 skill 索引：按需注入内置 `generative-ui`、`vector-sketch` 与 `image-gen`。
    fn session_skills(
        &self,
        project: &ProjectPaths,
        config: &ResolvedConfig,
        flags: BuiltinSkillFlags,
    ) -> Result<Arc<crate::skills::SkillIndex>, CoreError> {
        let index = self.project_skills(project, config)?;
        if !flags.web_widgets && !flags.web_sketches && !flags.image_gen && flags.swarm.is_none() {
            return Ok(index);
        }
        let inject_widgets = flags.web_widgets && config.skills.enabled;
        let inject_sketches = flags.web_sketches && config.skills.enabled;
        let inject_image_gen = flags.image_gen
            && flags.swarm.is_none()
            && config.skills.enabled
            && config.image_gen_enabled();
        if !inject_widgets && !inject_sketches && !inject_image_gen && flags.swarm.is_none() {
            return Ok(index);
        }
        let mut cloned = (*index).clone();
        if inject_widgets {
            crate::skills::builtin::inject_generative_ui(&mut cloned, &config.home);
        }
        if inject_sketches {
            crate::skills::builtin::inject_vector_sketch(&mut cloned, &config.home);
        }
        if inject_image_gen {
            crate::skills::builtin::inject_image_gen(&mut cloned, &config.home);
        }
        if let Some(role) = flags.swarm {
            crate::skills::builtin::inject_swarm(&mut cloned, &config.home, role);
            if inject_widgets && matches!(role, crate::swarm::Role::Coordinator(_)) {
                cloned.swarm_instructions.push_str("Only for a user-requested custom visualization, load generative-ui and write a session widget. Keep the native board as the source of truth.\n");
            }
        }
        crate::skills::cache::Cache::load(&config.home)?.apply(&mut cloned);
        Ok(Arc::new(cloned))
    }
}

/// 一次准备持有同一份配置、Git 判断和会话缓存代；不跨提示缓存 Git 结果。
pub(crate) struct PromptProject {
    pub config: Arc<ResolvedConfig>,
    paths: Arc<ProjectPaths>,
    context_files: Arc<ContextFilesCache>,
}

impl PromptProject {
    pub(crate) async fn context_files(&self) -> Result<&CachedContextFiles, CoreError> {
        let config = Arc::clone(&self.config);
        let paths = Arc::clone(&self.paths);
        self.context_files
            .get_or_load(move || {
                if !config.context_files.enabled {
                    return ContextFilesReport::default();
                }
                load_project_context_files(&paths, &config.home, &config.context_files)
            })
            .await
    }
}

#[derive(Default)]
pub(super) struct ContextFilesCache(tokio::sync::OnceCell<CachedContextFiles>);

impl ContextFilesCache {
    async fn get_or_load(
        &self,
        load: impl FnOnce() -> ContextFilesReport + Send + 'static,
    ) -> Result<&CachedContextFiles, CoreError> {
        self.0
            .get_or_try_init(|| async move {
                let report = moc_shared::task::spawn_blocking(load)
                    .await
                    .map_err(|error| CoreError::Session(error.to_string()))?;
                Ok(CachedContextFiles {
                    files: Arc::new(report.files),
                    warning: parking_lot::Mutex::new(report.warning),
                })
            })
            .await
    }
}

pub(crate) struct CachedContextFiles {
    pub files: Arc<Vec<ContextFile>>,
    warning: parking_lot::Mutex<Option<String>>,
}

impl CachedContextFiles {
    /// 只有主提示消费提醒；预览、旁路问答和压缩只读文件。
    pub(super) fn take_warning(&self) -> Option<String> {
        self.warning.lock().take()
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
    sinks: &Arc<
        parking_lot::Mutex<std::collections::HashMap<u64, (u64, moc_protocol::UpdateSink)>>,
    >,
    scope: u64,
    snapshot: moc_protocol::methods::McpStatusSnapshot,
) {
    let targets: Vec<(u64, moc_protocol::UpdateSink)> = sinks
        .lock()
        .iter()
        .filter(|(_, (owner, _))| *owner == scope)
        .map(|(id, (_, sink))| (*id, sink.clone()))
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

/// 技能目录变更通知防抖窗口：合并一次保存/拷贝产生的连续文件事件。
const SKILL_WATCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(120);

/// 只将真实增删改视为技能目录变更；忽略 Linux inotify 的只读 `IN_OPEN`/`IN_CLOSE_NOWRITE`
/// 及 `atime` 更新，防止 `project_skills()` 扫描读取本身反向清空索引缓存并引发广播风暴。
fn is_skill_mutation_event(event: &notify::Event) -> bool {
    use notify::event::{EventKind, MetadataKind, ModifyKind};
    if event.paths.is_empty() {
        return false;
    }
    match event.kind {
        EventKind::Create(_) | EventKind::Remove(_) => true,
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        EventKind::Modify(_) => true,
        EventKind::Access(_) | EventKind::Any | EventKind::Other => false,
    }
}

fn broadcast_skills_changed(
    global_sinks: &parking_lot::Mutex<std::collections::HashMap<u64, moc_protocol::UpdateSink>>,
) {
    let sinks = global_sinks.lock();
    for sink in sinks.values() {
        let _ = sink.try_notify::<moc_protocol::methods::SkillsChangedMethod>(
            moc_protocol::methods::SkillsChanged {},
        );
    }
}

/// 非阻塞判断蜂群运行时是否仍处于活跃或布防态；锁被在途事务持有时保守视为活跃，避免误回收或死锁。
fn swarm_keeps_runtime_alive(runtime: &SessionRuntime) -> bool {
    let Some(store) = runtime.swarm.get() else {
        return false;
    };
    match store.try_lock() {
        Err(_) => true,
        Ok(guard) => guard.keeps_runtime_alive(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxSupport;

    #[tokio::test]
    async fn swarm_runtime_guard_treats_locked_store_as_active() {
        let runtime = SessionRuntime::new(&SandboxSupport::full_only());
        assert!(!swarm_keeps_runtime_alive(&runtime));

        let store = runtime.swarm.get_or_init(Default::default);
        assert!(!swarm_keeps_runtime_alive(&runtime));

        // 事务持有 Store 锁期间必须保守视为活跃，且不阻塞等待锁。
        let guard = store.lock().await;
        assert!(swarm_keeps_runtime_alive(&runtime));
        drop(guard);
        assert!(!swarm_keeps_runtime_alive(&runtime));
    }

    #[tokio::test]
    async fn context_files_share_one_load_and_warning_per_generation() {
        use crate::system_prompt::context_files::ContextFileScope;
        use std::time::Duration;

        let runtime = SessionRuntime::new(&SandboxSupport::full_only());
        let first = runtime.context_files();
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let load = tokio::spawn(async move {
            let result = first
                .get_or_load(move || {
                    started.send(std::thread::current().id()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5))
                        .expect("放行首次加载");
                    ContextFilesReport {
                        files: vec![ContextFile {
                            path: "v1/AGENTS.md".into(),
                            content: "v1".into(),
                            scope: ContextFileScope::Project,
                        }],
                        warning: Some("v1".into()),
                    }
                })
                .await
                .unwrap();
            Arc::clone(&result.files)
        });
        let worker = entered.await.unwrap();
        assert_ne!(worker, std::thread::current().id());

        // 先把第二个读取者推进到等待点，再失效；它必须与首次读取共享旧代的文件和提醒。
        let same = runtime.context_files();
        let waiting = same.get_or_load(|| panic!("同代只能发起一次加载"));
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        runtime.invalidate_context_files();
        let next = runtime.context_files();
        let fresh = next
            .get_or_load(|| ContextFilesReport {
                warning: Some("v2".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        release.send(()).unwrap();
        let previous = load.await.unwrap();
        let joined = waiting.await.unwrap();
        assert!(Arc::ptr_eq(&previous, &joined.files));
        assert_eq!(joined.files[0].content, "v1");
        assert_eq!(joined.take_warning().as_deref(), Some("v1"));
        assert_eq!(joined.take_warning(), None);

        let current = runtime.context_files();
        let hit = current
            .get_or_load(|| panic!("旧代不能覆盖新代"))
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&fresh.files, &hit.files));
        assert_eq!(hit.take_warning().as_deref(), Some("v2"));
        assert_eq!(fresh.take_warning(), None);
    }

    #[tokio::test]
    async fn context_file_loader_failure_is_retryable() {
        let cache = ContextFilesCache::default();
        let failed = cache.get_or_load(|| panic!("模拟阻塞任务失败")).await;
        assert!(failed.is_err());
        let retry = cache
            .get_or_load(|| ContextFilesReport {
                warning: Some("retry".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(retry.take_warning().as_deref(), Some("retry"));
    }

    #[test]
    fn prefilled_index_registers_watchers_and_old_config_cannot_repopulate_cache() {
        let root = tempfile::tempdir().unwrap();
        let boot = crate::CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("user")),
            ..Default::default()
        };
        let skills = boot.home.join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::create_dir(&boot.cwd).unwrap();
        let config = ResolvedConfig::load(&boot).unwrap();
        let paths = ProjectPaths::new(&config.cwd);
        let discovery = SkillDiscovery {
            project_configs: Default::default(),
            skill_indexes: Default::default(),
            skill_watcher: Default::default(),
            global_sinks: Default::default(),
        };
        let prefilled = Arc::new(crate::skills::SkillIndex::empty());
        discovery
            .skill_indexes
            .write()
            .insert(config.cwd.clone(), Arc::clone(&prefilled));
        let hit = discovery.project_skills(&paths, &config).unwrap();
        assert!(Arc::ptr_eq(&prefilled, &hit));
        let watched = skills.canonicalize().unwrap();
        assert!(discovery.skill_watcher.lock().roots.contains(&watched));

        // 将有效配置替换为新快照；旧任务晚到不得写回，新配置仍正常填充索引。
        let next = Arc::new(config.clone());
        discovery
            .project_configs
            .write()
            .insert(next.cwd.clone(), Arc::clone(&next));
        discovery.skill_indexes.write().clear();
        discovery.project_skills(&paths, &config).unwrap();
        assert!(discovery.skill_indexes.read().is_empty());
        let fresh = discovery.project_skills(&paths, &next).unwrap();
        assert!(Arc::ptr_eq(
            &discovery.skill_indexes.read()[&next.cwd],
            &fresh
        ));
    }

    #[test]
    fn skill_mutation_filter_ignores_read_only_access_events() {
        use notify::event::{
            AccessKind, AccessMode, CreateKind, DataChange, EventKind, MetadataKind, ModifyKind,
            RemoveKind,
        };
        let path = std::path::PathBuf::from("/tmp/skills/demo/SKILL.md");
        let make = |kind| notify::Event::new(kind).add_path(path.clone());

        assert!(!is_skill_mutation_event(&make(EventKind::Access(
            AccessKind::Open(AccessMode::Read)
        ))));
        assert!(!is_skill_mutation_event(&make(EventKind::Access(
            AccessKind::Close(AccessMode::Read)
        ))));
        assert!(!is_skill_mutation_event(&make(EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::AccessTime)
        ))));
        assert!(!is_skill_mutation_event(&notify::Event::new(
            EventKind::Create(CreateKind::File)
        )));

        assert!(is_skill_mutation_event(&make(EventKind::Create(
            CreateKind::File
        ))));
        assert!(is_skill_mutation_event(&make(EventKind::Modify(
            ModifyKind::Data(DataChange::Content)
        ))));
        assert!(is_skill_mutation_event(&make(EventKind::Remove(
            RemoveKind::File
        ))));
    }

    /// 8 个插件（其中 1 个含 500 文件 `node_modules`）夹具：用于采集冷启动、连续 50 次热查找与
    /// 并发 Tokio 定时器任务唤醒抖动指标。
    fn install_benchmark_plugins(cwd: &Path, activate_work_ms: u64) {
        let plugins_root = cwd.join(".moc/plugins");
        for idx in 0..8 {
            let name = format!("bench-{idx}");
            let dir = plugins_root.join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("plugin.json"), format!(r#"{{"name":"{name}"}}"#)).unwrap();
            let body = if activate_work_ms > 0 {
                format!(
                    r#"export default {{
                        activate() {{
                            const until = Date.now() + {activate_work_ms};
                            while (Date.now() < until) {{}}
                        }},
                        tools: {{
                            tool_{idx}: {{
                                description: "bench tool {idx}",
                                parameters: {{ type: "object" }},
                                run: () => "ok-{idx}"
                            }}
                        }}
                    }};"#
                )
            } else {
                format!(
                    r#"export default {{
                        tools: {{
                            tool_{idx}: {{
                                description: "bench tool {idx}",
                                parameters: {{ type: "object" }},
                                run: () => "ok-{idx}"
                            }}
                        }}
                    }};"#
                )
            };
            std::fs::write(dir.join("index.js"), body).unwrap();
            if idx == 0 {
                let nm = dir.join("node_modules");
                for pkg in 0..10 {
                    let pkg_dir = nm.join(format!("pkg-{pkg}"));
                    std::fs::create_dir_all(&pkg_dir).unwrap();
                    for file in 0..50 {
                        std::fs::write(
                            pkg_dir.join(format!("mod_{file}.js")),
                            format!("export const v = {file};"),
                        )
                        .unwrap();
                    }
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn plugin_lookup_benchmark_fixture() {
        let root = tempfile::tempdir().unwrap();
        let boot = crate::CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        install_benchmark_plugins(&boot.cwd, 30);

        let core = crate::Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_timer = Arc::clone(&stop);
        let timer = tokio::spawn(async move {
            let interval = std::time::Duration::from_millis(2);
            let mut max_jitter = std::time::Duration::ZERO;
            let mut ticks = 0usize;
            while !stop_timer.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                tokio::time::sleep(interval).await;
                let jitter = start.elapsed().saturating_sub(interval);
                if jitter > max_jitter {
                    max_jitter = jitter;
                }
                ticks += 1;
            }
            (ticks, max_jitter)
        });

        let cold_start = std::time::Instant::now();
        let host = core.inner.project_plugins(&boot.cwd).await.unwrap();
        let cold_elapsed = cold_start.elapsed();
        assert_eq!(host.info().len(), 8);
        assert_eq!(
            core.inner.plugin_scan_count.load(Ordering::Relaxed),
            1,
            "冷启动应仅执行一次目录扫描"
        );

        let hot_start = std::time::Instant::now();
        for _ in 0..50 {
            let next = core.inner.project_plugins(&boot.cwd).await.unwrap();
            assert!(Arc::ptr_eq(&host, &next));
        }
        let hot_50_elapsed = hot_start.elapsed();
        assert_eq!(
            core.inner.plugin_scan_count.load(Ordering::Relaxed),
            1,
            "新鲜度窗口内连续 50 次热查找不得重新扫描文件系统"
        );

        // 模拟 TTL 过期后的后台指纹刷新（目录未变动，复用同一宿主）。
        {
            let mut cache = core.inner.plugin_hosts.lock().await;
            cache.expire_all_for_test();
        }
        let refresh_start = std::time::Instant::now();
        let refreshed = core.inner.project_plugins(&boot.cwd).await.unwrap();
        let refresh_elapsed = refresh_start.elapsed();
        assert!(Arc::ptr_eq(&host, &refreshed));
        assert_eq!(
            core.inner.plugin_scan_count.load(Ordering::Relaxed),
            2,
            "TTL 过期后应执行一次后台指纹刷新"
        );

        stop.store(true, Ordering::Relaxed);
        let (ticks, max_jitter) = timer.await.unwrap();
        eprintln!(
            "[plugin-bench] cold_start={:?}, hot_50={:?} ({:?}/call), ttl_refresh={:?}, timer_ticks={}, max_jitter={:?}",
            cold_elapsed,
            hot_50_elapsed,
            hot_50_elapsed / 50,
            refresh_elapsed,
            ticks,
            max_jitter
        );
    }

    #[tokio::test(start_paused = true)]
    async fn project_plugins_ttl_cache_avoids_rescan_and_reload_bypasses_ttl() {
        let root = tempfile::tempdir().unwrap();
        let boot = crate::CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        let plugin_dir = boot.cwd.join(".moc/plugins/demo");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("plugin.json"), r#"{"name":"demo"}"#).unwrap();
        std::fs::write(
            plugin_dir.join("index.js"),
            "export default { prompt: () => 'v1' };",
        )
        .unwrap();

        let core = crate::Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();

        let alias_cwd = boot.cwd.join(".");
        let first = core.inner.project_plugins(&alias_cwd).await.unwrap();
        assert_eq!(core.inner.plugin_scan_count.load(Ordering::Relaxed), 1);

        // 新鲜度窗口内即使修改文件，热查找也应直接命中内存缓存且不触发扫描。
        std::fs::write(
            plugin_dir.join("index.js"),
            "export default { prompt: () => 'v2-changed' };",
        )
        .unwrap();
        let second = core.inner.project_plugins(&alias_cwd).await.unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "TTL 内热查找必须返回同一个 Arc<PluginHost>"
        );
        assert_eq!(
            core.inner.plugin_scan_count.load(Ordering::Relaxed),
            1,
            "TTL 内连续热查找不得重新扫描文件系统"
        );

        // 显式 reload_plugins 必须立即绕过新鲜度窗口并重建宿主。
        let reloaded = core.inner.reload_plugins(&alias_cwd).await.unwrap();
        assert!(
            !Arc::ptr_eq(&first, &reloaded),
            "reload_plugins 必须立即绕过 TTL 返回新宿主"
        );
        assert_eq!(core.inner.plugin_scan_count.load(Ordering::Relaxed), 2);

        // 修改文件并推进时钟超过 2s TTL，下一次查找应检测到改动并重建宿主。
        std::fs::write(
            plugin_dir.join("index.js"),
            "export default { prompt: () => 'v3-after-ttl-expiry' };",
        )
        .unwrap();
        tokio::time::advance(std::time::Duration::from_secs(3)).await;
        let after_ttl = core.inner.project_plugins(&alias_cwd).await.unwrap();
        assert!(
            !Arc::ptr_eq(&reloaded, &after_ttl),
            "TTL 过期后应检测到插件文件变更并重建宿主"
        );
        assert_eq!(core.inner.plugin_scan_count.load(Ordering::Relaxed), 3);

        // 再次推进时钟超过 2s 但不改文件：指纹一致，应复用同一宿主并刷新新鲜度窗口。
        tokio::time::advance(std::time::Duration::from_secs(3)).await;
        let refreshed = core.inner.project_plugins(&alias_cwd).await.unwrap();
        assert!(
            Arc::ptr_eq(&after_ttl, &refreshed),
            "指纹未变时 TTL 刷新应复用既有宿主"
        );
        assert_eq!(core.inner.plugin_scan_count.load(Ordering::Relaxed), 4);

        let hot_again = core.inner.project_plugins(&alias_cwd).await.unwrap();
        assert!(Arc::ptr_eq(&after_ttl, &hot_again));
        assert_eq!(
            core.inner.plugin_scan_count.load(Ordering::Relaxed),
            4,
            "刷新后重新进入新鲜度窗口，热查找不应再次扫描"
        );
    }
}
