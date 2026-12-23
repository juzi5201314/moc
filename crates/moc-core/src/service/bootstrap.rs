use super::Core;
use super::CoreInner;
use super::CoreServer;
use super::context;
use super::history;
use super::mode;
use crate::CoreConfig;
use crate::config::ResolvedConfig;
use crate::config::resolve_models;
use crate::service::invalid_params;
use crate::service::plugin_tools_of;
use crate::service::protocol_to_rpc;
use crate::service::to_rpc;
use crate::session::SessionTable;
use crate::session::entries::Entry;
use crate::tools::ToolRegistry;
use moc_i18n::t;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::SessionUpdate;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

impl CoreServer {
    /// 建立独立的内嵌连接；容量和协议选项仍由前端决定。
    #[inline(never)]
    pub fn connect(
        &self,
        capacity: usize,
    ) -> (tokio::io::DuplexStream, moc_protocol::ServerConnection) {
        // 具体传输的实例化留在本 crate，不随前端重新生成服务分发和 Core 状态机。
        let (core_side, frontend_side) = moc_protocol::transport::duplex(capacity);
        let connection = self.server.spawn(core_side);
        (frontend_side, connection)
    }

    /// 在已有 duplex 流上拉起服务端连接，避免集成测试跨 crate 重新单态化 `Server<Core>`。
    #[inline(never)]
    pub fn spawn(&self, stream: tokio::io::DuplexStream) -> moc_protocol::ServerConnection {
        self.server.spawn(stream)
    }

    /// 以类型擦除句柄形式交付给解耦后的前端。
    pub fn into_handle(self) -> moc_shared::host::CoreServerHandle {
        moc_shared::host::CoreServerHandle::new(Arc::new(self))
    }

    /// 取消本服务端的全部连接，保持协议层原有的收尾语义。
    pub fn shutdown(&self) {
        self.server.shutdown();
    }
}

impl moc_shared::host::CoreServerOps for CoreServer {
    fn connect(
        &self,
        capacity: usize,
    ) -> (tokio::io::DuplexStream, moc_protocol::ServerConnection) {
        CoreServer::connect(self, capacity)
    }

    fn shutdown(&self) {
        CoreServer::shutdown(self);
    }
}

impl moc_shared::host::AcpHost for Core {
    fn server(&self, options: moc_protocol::ServerOptions) -> moc_shared::host::CoreServerHandle {
        Core::server(self, options).into_handle()
    }
}

impl moc_shared::host::TuiHost for Core {
    fn config_home(&self) -> PathBuf {
        Core::config_home(self)
    }

    fn sandbox_support(&self) -> crate::sandbox::SandboxSupport {
        Core::sandbox_support(self)
    }

    fn server(&self, options: moc_protocol::ServerOptions) -> moc_shared::host::CoreServerHandle {
        Core::server(self, options).into_handle()
    }
}

impl moc_shared::host::WebHost for Core {
    fn config_home(&self) -> PathBuf {
        Core::config_home(self)
    }

    fn features(&self) -> moc_protocol::features::FeatureStates {
        Core::features(self)
    }

    fn sandbox_support(&self) -> crate::sandbox::SandboxSupport {
        Core::sandbox_support(self)
    }

    fn llm_client(&self) -> moc_llm::Client {
        Core::llm_client(self)
    }

    fn browser_manager(&self) -> Arc<moc_browser::BrowserManager> {
        Core::browser_manager(self)
    }

    fn server(&self, options: moc_protocol::ServerOptions) -> moc_shared::host::CoreServerHandle {
        Core::server(self, options).into_handle()
    }

    fn session_uploads_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, crate::CoreError>> {
        Box::pin(Core::session_uploads_dir(self, session_id))
    }

    fn session_browser_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, crate::CoreError>> {
        Box::pin(Core::session_browser_dir(self, session_id))
    }

    fn stop_browser_agent<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<usize, crate::CoreError>> {
        Box::pin(Core::stop_browser_agent(self, session_id))
    }

    fn root_session_id<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, String> {
        Box::pin(Core::root_session_id(self, session_id))
    }

    fn session_browser_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, moc_browser::BrowserConfig> {
        Box::pin(Core::session_browser_config(self, session_id))
    }

    fn available_image_models(&self) -> Vec<moc_shared::host::WebImageModel> {
        self.config_snapshot()
            .available_image_models()
            .into_iter()
            .map(|m| moc_shared::host::WebImageModel {
                id: m.id,
                provider_id: m.provider_id,
                model_id: m.model_id,
                llm: m.llm,
            })
            .collect()
    }

    fn resolve_image_model(
        &self,
        selector: &str,
    ) -> Result<moc_shared::host::WebImageModel, String> {
        self.config_snapshot()
            .resolve_image_model(selector)
            .map(|m| moc_shared::host::WebImageModel {
                id: m.id,
                provider_id: m.provider_id,
                model_id: m.model_id,
                llm: m.llm,
            })
            .map_err(|error| error.to_string())
    }

    fn read_report_month(&self, month: Option<&str>) -> std::io::Result<serde_json::Value> {
        let home = self.config_home();
        let report = crate::tools::report::read_report_month(&home, month)?;
        serde_json::to_value(report).map_err(std::io::Error::other)
    }

    fn swarm_screenshot_path<'a>(
        &'a self,
        session_id: &'a str,
        swarm_id: &'a str,
        seq: u64,
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, crate::CoreError>> {
        Box::pin(Core::swarm_screenshot_path(self, session_id, swarm_id, seq))
    }
}

impl Core {
    /// 创建前端服务端；同一服务端的多条连接共享连接编号与关闭令牌。
    pub fn server(&self, options: moc_protocol::ServerOptions) -> CoreServer {
        self.inner.ensure_maintenance();
        CoreServer {
            server: moc_protocol::Server::with_options(self.clone(), options),
        }
    }

    /// 显式启动后台在线模型价格定时同步循环（幂等；生产入口在创建 `Core` 后调用）。
    pub fn start_pricing_sync(&self) {
        self.inner.ensure_pricing_sync();
    }

    /// 截断历史后被标孤儿的子代理：还在跑的停掉并广播状态。
    ///
    /// rewind/reask 共用——孤儿代理的收尾投递会污染截断后的历史、也会作废
    /// 前滚尾部；redo 接回引用后标记摘除，但已停的代理不会复活。
    pub(super) async fn stop_orphaned_agents(&self, session_id: &str) {
        let orphaned = self.inner.sessions.orphan_marks(session_id).await;
        if orphaned.is_empty() {
            return;
        }
        let stopped = {
            let mut registry = self.inner.agents.lock().await;
            let mut stopped = Vec::new();
            for runtime in registry.items.values_mut() {
                if runtime.info.parent_id == session_id
                    && crate::agents::live(runtime.info.status)
                    && orphaned.contains(&runtime.info.id)
                {
                    runtime.user_cancelled = true;
                    runtime.cancel.cancel();
                    runtime.info.status = moc_protocol::methods::AgentStatus::Stopped;
                    runtime.info.auto_recovering = false;
                    runtime.info.retry_at_ms = None;
                    runtime.info.suspend_reason = None;
                    stopped.push(runtime.info.clone());
                }
            }
            stopped
        };
        // 与 finish 的正常收尾同样推送状态变化，前端能立刻看到停杀结果。
        for info in stopped {
            self.inner.supervisor.remove(&info.id);
            self.inner.publish_session_update(
                session_id,
                None,
                SessionUpdate::AgentStatusChanged {
                    agent_id: info.id,
                    status: info.status,
                    last_message: info.last_message,
                    suspend_reason: None,
                    auto_recovering: false,
                    retry_at_ms: None,
                },
            );
        }
    }

    pub fn config_home(&self) -> PathBuf {
        self.inner.config().home.clone()
    }

    /// 当前全局生效配置的只读快照（供进程内 Web 扩展模块读取模型列表与连接信息）。
    pub fn config_snapshot(&self) -> Arc<ResolvedConfig> {
        self.inner.config()
    }

    /// 进程内复用的 LLM HTTP 客户端。
    pub fn llm_client(&self) -> moc_llm::Client {
        self.inner.client.clone()
    }

    /// 当前平台的沙盒能力；前端据此只展示可用的权限模式。
    pub fn sandbox_support(&self) -> crate::sandbox::SandboxSupport {
        self.inner.sandbox_support.clone()
    }

    /// 会话的上传目录（[`crate::session::store::SessionPaths::uploads`]）；会话不存在时报错。
    pub async fn session_uploads_dir(&self, session_id: &str) -> Result<PathBuf, crate::CoreError> {
        Ok(self.inner.sessions.get(session_id).await?.paths.uploads())
    }

    /// 会话共享的浏览器产物目录（截图、下载与超长结果落盘）；会话不存在时报错。
    pub async fn session_browser_dir(&self, session_id: &str) -> Result<PathBuf, crate::CoreError> {
        let root_id = self.inner.root_session_id(session_id).await;
        Ok(self.inner.sessions.get(&root_id).await?.paths.browser())
    }

    /// 定位蜂群指定帖子的已验证截图路径（供 WebUI 只读 HTTP 图片路由流式下发）。
    pub async fn swarm_screenshot_path(
        &self,
        session_id: &str,
        swarm_id: &str,
        seq: u64,
    ) -> Result<PathBuf, crate::CoreError> {
        crate::swarm::screenshot_path(&self.inner, session_id, swarm_id, seq).await
    }

    /// 停止指定会话下活跃的 `browser` 子代理并切换为人工接管。
    pub async fn stop_browser_agent(&self, session_id: &str) -> Result<usize, crate::CoreError> {
        super::browser_api::stop_browser_agent(&self.inner, session_id).await
    }

    /// 进程级共享浏览器实例管理器（供 `moc-web` Screencast WebSocket 订阅使用）。
    pub fn browser_manager(&self) -> Arc<moc_browser::BrowserManager> {
        self.inner.ensure_browser_fanout();
        Arc::clone(&self.inner.browser)
    }

    /// 将任意子代理会话 ID 追溯至其顶层根会话 ID，用于共享同一浏览器视图与控制权。
    pub async fn root_session_id(&self, session_id: &str) -> String {
        self.inner.root_session_id(session_id).await
    }

    /// 返回指定会话所属项目当前生效的浏览器运行时配置（供 Web/TUI 非活跃态展示与控制一致）。
    pub async fn session_browser_config(&self, session_id: &str) -> moc_browser::BrowserConfig {
        self.inner.session_browser_config(session_id).await
    }

    /// 特性开关有效状态（`[features]` 覆盖合成后）。
    pub fn features(&self) -> moc_protocol::features::FeatureStates {
        self.inner.config().features
    }

    /// resource/* 方法共用的上下文三件套：会话记录、cwd 与会话级 skill 索引。
    pub(super) async fn resource_context(
        &self,
        ctx: &RequestContext,
        session_id: &str,
    ) -> Result<
        (
            Arc<crate::session::SessionRecord>,
            PathBuf,
            Arc<crate::skills::SkillIndex>,
        ),
        RpcError,
    > {
        let record = self.inner.sessions.get(session_id).await.map_err(to_rpc)?;
        let (cwd, subagent, swarm) = {
            let state = record.state.lock().await;
            let cwd = PathBuf::from(&state.session.cwd);
            (cwd, state.session.is_subagent(), state.swarm_role())
        };
        let mut flags = self.inner.builtin_skill_flags(ctx, subagent);
        flags.swarm =
            crate::swarm::inspect_role(&self.inner, session_id, &ctx.client().frontend, swarm)
                .await;
        let skills = self.inner.session_skills(&cwd, flags).map_err(to_rpc)?;
        Ok((record, cwd, skills))
    }

    /// 只有工具文档请求才准备目录，普通文件读取不触发 MCP/插件发现。
    pub(super) async fn resource_tools(
        &self,
        ctx: &RequestContext,
        record: &crate::session::SessionRecord,
        uri: &str,
    ) -> Result<Option<crate::tools::documentation::ToolDocumentation>, RpcError> {
        if !uri.starts_with("tool://") {
            return Ok(None);
        }
        let mut metadata = record.state.lock().await.metadata();
        metadata.swarm = crate::swarm::inspect_role(
            &self.inner,
            &metadata.session.id,
            &ctx.client().frontend,
            metadata.swarm,
        )
        .await;
        let cwd = Path::new(&metadata.session.cwd);
        let config = self.inner.project_config(cwd).map_err(to_rpc)?;
        let plugins = self.inner.project_plugins(cwd).await.map_err(to_rpc)?;
        let scope = crate::tools::ToolScope::for_metadata(
            &metadata,
            &config,
            crate::agents::roles::descriptions_for(
                &self.inner,
                &config,
                &plugins,
                metadata.session.agent_preset.as_deref(),
            ),
        )
        .with_swarm_widgets(
            metadata.swarm.is_some()
                && ctx.client().frontend == "webui"
                && config.skills.enabled
                && self
                    .inner
                    .web_widgets_enabled(ctx, metadata.session.is_subagent()),
        );
        let manager = self.inner.project_mcp(cwd).await.map_err(to_rpc)?;
        let snapshot = manager.snapshot().await;
        let catalog = self
            .inner
            .tools
            .catalog(&snapshot, manager, plugin_tools_of(&plugins), scope)
            .map_err(|error| invalid_params(error.to_string()))?;
        Ok(Some(crate::tools::documentation::ToolDocumentation {
            catalog: Arc::new(catalog),
            config,
            engine: metadata.engine,
            mode: mode::Mode::effective(metadata.plan_active, None),
            ask_supported: self
                .inner
                .ask_available(ctx.connection_id(), metadata.session.autonomy),
        }))
    }

    /// 加载配置、校验供应商，并创建会话存储目录。
    pub fn new(config: CoreConfig) -> anyhow::Result<Arc<Self>> {
        Self::new_with_sandbox_support(config, crate::sandbox::detect())
    }

    /// 以显式沙盒能力创建 core；测试或嵌入方可注入，避免依赖宿主机 runner。
    pub fn new_with_sandbox_support(
        config: CoreConfig,
        sandbox_support: crate::sandbox::SandboxSupport,
    ) -> anyhow::Result<Arc<Self>> {
        Self::new_with_settings(config, sandbox_support, None)
    }

    /// 允许嵌入方用内存中的配置代替全局文件，不必把供应商凭据写入隔离目录。
    /// 项目配置和显式覆盖层仍按正常顺序合并。
    pub fn new_with_settings(
        config: CoreConfig,
        sandbox_support: crate::sandbox::SandboxSupport,
        settings: Option<toml::Value>,
    ) -> anyhow::Result<Arc<Self>> {
        crate::sandbox::register_detector();
        let mut resolved = ResolvedConfig::load_with_settings(&config, settings)?;
        // 进程级语言初始化由前端入口（moc-cli）在启动 Core 后调用，避免库构造在并发测试中竞争全局 locale。
        if resolved.sandbox.default_mode != moc_protocol::SessionPermission::Full
            && !sandbox_support.supports(resolved.sandbox.default_mode)
        {
            anyhow::bail!(
                "{}",
                moc_i18n::t!(
                    "core.err.sandbox_mode_unavailable",
                    mode = resolved.sandbox.default_mode.as_str()
                )
            );
        }
        if let Some(session_dir) = &config.session_dir {
            resolved.session.dir = session_dir.clone();
        }
        let resolved = Arc::new(resolved);
        std::fs::create_dir_all(&resolved.session.dir)?;
        let sessions = Arc::new(SessionTable::new(resolved.session.dir.clone(), true));
        let browser = moc_browser::BrowserManager::new(
            resolved.tools.browser.to_runtime_config(&resolved.home),
        );
        let report_sink = crate::tools::report::ReportSink::new(&resolved.home);
        let pricing = crate::pricing::PricingService::load(&resolved.home);
        let inner = Arc::new(CoreInner {
            config: RwLock::new(resolved),
            boot: config.clone(),
            config_write: Mutex::new(()),
            config_epoch: tokio::sync::RwLock::new(()),
            provider_gates: RwLock::new(HashMap::new()),
            client: config.client,
            model_observer: Default::default(),
            context_views: parking_lot::Mutex::new(context::Views::default()),
            history_transfers: parking_lot::Mutex::new(history::Transfers::default()),
            sessions,
            tools: ToolRegistry::new(),
            next_connection: std::sync::atomic::AtomicU64::new(1),
            capabilities: RwLock::new(HashMap::new()),
            clients: RwLock::new(HashMap::new()),
            global_sinks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            session_hubs: parking_lot::Mutex::new(HashMap::new()),
            session_epochs: parking_lot::Mutex::new(HashMap::new()),
            next_status_version: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            operations: Arc::new(super::operation::OperationRegistry::default()),
            interactions: Arc::new(super::interactions::InteractionRegistry::default()),
            skills_compact: parking_lot::Mutex::new(None),
            runtimes: Mutex::new(HashMap::new()),
            project_configs: RwLock::new(HashMap::new()),
            mcp_managers: Mutex::new(HashMap::new()),
            mcp_config_errors: RwLock::new(HashMap::new()),
            mcp_status_sinks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            mcp_watchers: Mutex::new(tokio::task::JoinSet::new()),
            skill_indexes: Arc::new(RwLock::new(HashMap::new())),
            skill_watch_roots: parking_lot::Mutex::new(std::collections::HashSet::new()),
            skill_watcher: parking_lot::Mutex::new(None),
            plugin_hosts: Mutex::new(HashMap::new()),
            ptc_host: Mutex::new(None),
            agents: Mutex::new(crate::agents::AgentRegistry::default()),
            supervisor: Arc::new(crate::agents::AgentSupervisor::new()),
            agent_presets: crate::agents::PresetRegistry::with_builtins(),
            agent_tasks: Mutex::new(tokio::task::JoinSet::new()),
            prompts: Mutex::new(tokio::task::JoinSet::new()),
            shutdown: tokio_util::sync::CancellationToken::new(),
            hibernating: std::sync::atomic::AtomicBool::new(false),
            hibernating_sessions: RwLock::new(std::collections::HashSet::new()),
            user_cancelled_sessions: RwLock::new(std::collections::HashSet::new()),
            sandbox_support,
            web_state_sinks: parking_lot::Mutex::new(HashMap::new()),
            git_switch_lock: Mutex::new(()),
            browser,
            browser_fanout_started: std::sync::atomic::AtomicBool::new(false),
            maintenance_started: std::sync::atomic::AtomicBool::new(false),
            cwd_last_used: parking_lot::Mutex::new(HashMap::new()),
            report_sink,
            pricing,
            pricing_sync_started: std::sync::atomic::AtomicBool::new(false),
        });
        inner.ensure_maintenance();
        let weak_inner = Arc::downgrade(&inner);
        inner
            .sessions
            .set_commit_hook(Arc::new(move |session_id, state, event| {
                let Some(inner) = weak_inner.upgrade() else {
                    return;
                };
                let Some(hub) = inner.session_hub_if_present(session_id) else {
                    return;
                };
                let pending_plans = state
                    .plans
                    .iter()
                    .filter(|plan| plan.status == moc_protocol::methods::PlanStatus::Submitted)
                    .count() as u32;
                hub.sync_metadata(
                    Some(state.session.title.clone()),
                    Some(state.session.updated_at_ms),
                    pending_plans,
                    state.last_finish_reason.clone(),
                );
                let active_op = inner.active_main_operation_id(session_id);
                match event {
                    crate::session::SessionCommitEvent::Appended(entry) => {
                        if matches!(entry, Entry::Compaction { .. }) {
                            hub.publish(
                                active_op,
                                SessionUpdate::HistoryReset {
                                    reason: moc_protocol::methods::HistoryResetReason::Compacted,
                                },
                            );
                        } else if let Some(te) = entry.transcript_entry() {
                            match te.message.role {
                                moc_llm::Role::User
                                    if te.bash.is_none()
                                        && te.agent.is_none()
                                        && te.goal_round.is_none()
                                        && te.reminder.is_none()
                                        && te.job_notice.is_none()
                                        && te.swarm_wake.is_none() =>
                                {
                                    hub.publish(
                                        active_op,
                                        SessionUpdate::UserMessageCommitted {
                                            entry: Box::new(te),
                                        },
                                    );
                                }
                                moc_llm::Role::Assistant => {
                                    hub.publish(
                                        active_op,
                                        SessionUpdate::AssistantResponseCommitted {
                                            prompt_id: crate::ids::prompt_id(state.prompt_sequence),
                                            entry: Box::new(te),
                                        },
                                    );
                                }
                                _ => {}
                            }
                        } else if let Entry::TitleChange { title, .. } = entry {
                            // 和 HistoryReset 在同一提交点排序，避免已回退的标题通知迟到。
                            hub.publish(None, SessionUpdate::TitleChanged { title });
                        }
                    }
                    crate::session::SessionCommitEvent::Rewritten(Some(reason)) => {
                        hub.publish(active_op, SessionUpdate::HistoryReset { reason });
                    }
                    crate::session::SessionCommitEvent::Rewritten(None) => {}
                }
            }));
        Ok(Arc::new(Self { inner }))
    }

    /// 优雅休眠并等待所有提示与子代理保存状态，终止后台进程组和 MCP 连接，释放运行时状态。
    pub async fn shutdown(&self) {
        // 先置进程级休眠标志再发 shutdown 取消：所有在途提示与子代理将按可恢复 `Suspended` 保存。
        self.inner
            .hibernating
            .store(true, std::sync::atomic::Ordering::Release);
        self.inner.supervisor.clear_all();
        let loaded_ids: Vec<String> = self.inner.runtimes.lock().await.keys().cloned().collect();
        for id in &loaded_ids {
            if let Err(error) = crate::swarm::pause(&self.inner, id).await {
                tracing::warn!(%id, %error, "保存蜂群休眠状态失败");
            }
        }
        let mut running_jobs = super::pause::snapshot_running_jobs(&self.inner, &loaded_ids).await;
        // 正在自动恢复队列中的子代理也记录 ProcessHibernate，方便下次开机展示明确原因。
        let auto_recovering_ids: Vec<String> = {
            let mut registry = self.inner.agents.lock().await;
            let mut ids = Vec::new();
            for (id, runtime) in registry.items.iter_mut() {
                if runtime.info.status == moc_protocol::methods::AgentStatus::Suspended
                    && runtime.info.auto_recovering
                {
                    runtime.info.auto_recovering = false;
                    runtime.info.retry_at_ms = None;
                    runtime.info.suspend_reason =
                        Some(moc_protocol::methods::SuspendReasonKind::ProcessHibernate);
                    runtime.notify.notify_waiters();
                    ids.push(id.clone());
                }
            }
            ids
        };
        for id in auto_recovering_ids {
            let _ = self
                .inner
                .sessions
                .append(
                    &id,
                    crate::session::entries::EntryPayload::SessionSuspend {
                        reason: moc_protocol::methods::SuspendReasonKind::ProcessHibernate,
                        detail: None,
                        terminated_jobs: Vec::new(),
                    },
                )
                .await;
        }
        self.inner.shutdown.cancel();
        let hubs: Vec<_> = self.inner.session_hubs.lock().keys().cloned().collect();
        for sid in &hubs {
            self.inner.interactions.cancel_all_for_session(sid);
        }
        let mut agents = std::mem::take(&mut *self.inner.agent_tasks.lock().await);
        while let Some(result) = agents.join_next().await {
            if let Err(error) = result {
                tracing::error!(%error, "子代理任务异常退出");
            }
        }
        let mut prompts = std::mem::take(&mut *self.inner.prompts.lock().await);
        while let Some(result) = prompts.join_next().await {
            if let Err(error) = result {
                tracing::error!(%error, "提示任务异常退出");
            }
        }
        let managers: Vec<_> = std::mem::take(&mut *self.inner.mcp_managers.lock().await)
            .into_values()
            .collect();
        futures_util::future::join_all(managers.into_iter().map(|manager| async move {
            manager.shutdown().await;
        }))
        .await;
        let mut watchers = std::mem::take(&mut *self.inner.mcp_watchers.lock().await);
        while let Some(result) = watchers.join_next().await {
            if let Err(error) = result {
                tracing::error!(%error, "MCP 状态监听任务异常退出");
            }
        }
        let extra_jobs = super::pause::snapshot_running_jobs(&self.inner, &loaded_ids).await;
        for (sid, cmds) in extra_jobs {
            let list = running_jobs.entry(sid).or_default();
            for cmd in cmds {
                if !list.contains(&cmd) {
                    list.push(cmd);
                }
            }
        }
        let runtimes: Vec<_> = self.inner.runtimes.lock().await.values().cloned().collect();
        for runtime in runtimes {
            runtime.jobs.kill_all().await;
        }
        for (sid, cmds) in running_jobs {
            let _ = self
                .inner
                .sessions
                .append(
                    &sid,
                    crate::session::entries::EntryPayload::SessionSuspend {
                        reason: moc_protocol::methods::SuspendReasonKind::ProcessHibernate,
                        detail: None,
                        terminated_jobs: cmds,
                    },
                )
                .await;
        }
        if let Some(host) = self.inner.ptc_host.lock().await.take() {
            host.shutdown().await;
        }
        self.inner.browser.shutdown().await;
        self.inner.report_sink.shutdown().await;
        self.inner.runtimes.lock().await.clear();
        self.inner.session_hubs.lock().clear();
        self.inner.global_sinks.lock().clear();
        // 丢掉宿主句柄：插件线程收到退出信号后自己走 deactivate 并释放 Runtime。
        self.inner.plugin_hosts.lock().await.clear();
        self.inner.sessions.clear_history_views();
    }

    /// 返回配置中的语言设置（`auto`/`zh`/`en`），供前端入口初始化进程 locale。
    pub fn language(&self) -> String {
        self.inner.config.read().language.clone()
    }

    /// 返回配置中的模型列表，供 CLI 展示与诊断。
    pub fn models(config: &CoreConfig) -> anyhow::Result<Vec<crate::ResolvedModel>> {
        resolve_models(config)
    }
    /// 撤销当前会话最近一次文件编辑。
    pub async fn undo(&self, session_id: &str) -> anyhow::Result<String> {
        let record = self.inner.sessions.get(session_id).await?;
        let _prompt = record.try_prompt_lock()?;
        self.inner
            .sessions
            .ensure_write_lease(session_id, &record, "moc-cli")
            .await?;
        let cwd = record.state.lock().await.session.cwd.clone();
        let config = self.inner.project_config(Path::new(&cwd))?;
        let runtime = self.inner.runtime(session_id).await;
        let path = runtime
            .anchors
            .latest_undo_path()
            .ok_or_else(|| anyhow::anyhow!("{}", t!("core.err.no_undo")))?;
        let output = crate::hashline::apply::undo(
            &path,
            &runtime.anchors,
            config.tools.output.max_file_bytes,
        )
        .await?;
        runtime.anchors.flush().await?;
        Ok(output)
    }
    /// 把 Core 托管的长操作挂在 `CoreInner.prompts` 上运行：
    /// 发起 RPC 的连接断开只会丢弃结果接收端，操作本身继续完成直至终态或显式取消 / `Core::shutdown`。
    pub(super) async fn run_operation<T: Send + 'static>(
        &self,
        cancel: tokio_util::sync::CancellationToken,
        running: impl Future<Output = Result<T, RpcError>> + Send + 'static,
    ) -> Result<T, RpcError> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let inner = Arc::clone(&self.inner);
        {
            let mut prompts = self.inner.prompts.lock().await;
            if self.inner.shutdown.is_cancelled() {
                return Err(RpcError::of(RpcErrorCode::RequestCancelled));
            }
            while let Some(result) = prompts.try_join_next() {
                if let Err(error) = result {
                    tracing::error!(%error, "会话操作任务失败");
                }
            }
            prompts.spawn(async move {
                tokio::pin!(running);
                let result = tokio::select! {
                    biased;
                    _ = inner.shutdown.cancelled() => { cancel.cancel(); running.await },
                    result = &mut running => result,
                };
                let _ = sender.send(result);
            });
        }
        receiver.await.map_err(protocol_to_rpc)?
    }
}
