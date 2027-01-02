use super::Core;
use super::CoreInner;
use super::CoreServer;
use super::context;
use super::history;
use super::mode;
use super::operation::{OperationAdmission, OperationContext, OperationGuard};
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

    fn probe_browser(&self) -> moc_protocol::methods::BrowserProbeResult {
        moc_web_host::browser_dto::probe_report()
    }

    fn personal_browser(
        &self,
        session: String,
        mut input: tokio::sync::mpsc::Receiver<serde_json::Value>,
        output: tokio::sync::mpsc::Sender<serde_json::Value>,
    ) -> bool {
        let core = self.clone();
        moc_shared::task::spawn(async move {
            let root = core.inner.root_session_id(&session).await;
            if root != session || core.inner.sessions.get(&root).await.is_err() {
                return;
            }
            let cfg = core.session_browser_config(&root).await;
            let mut control = core
                .browser_manager()
                .borrow_control(&root, cfg.clone(), None);
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(700));
            // 终端关闭时即使还在等待 CDP，也立即失效；不能继续消费积压的授权命令。
            let worker = async {
                loop {
                    let reply = tokio::select! {
                        msg = input.recv() => {
                            let Some(v) = msg else { break };
                            if cfg != core.session_browser_config(&root).await
                                || core.inner.sessions.get(&root).await.is_err()
                            {
                                break;
                            }
                            control.command(v).await.map(Some)
                        },
                        _ = tick.tick() => control.poll().await,
                    };
                    let value = match reply {
                        Ok(Some(v)) => v,
                        Ok(None) => continue,
                        Err(e) => serde_json::json!({"type":"error","code":e.code()}),
                    };
                    if output.send(value).await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! { biased; _ = output.closed() => {}, _ = worker => {} }
            control.disconnect().await;
        });
        true
    }

    fn server(&self, options: moc_protocol::ServerOptions) -> moc_shared::host::CoreServerHandle {
        Core::server(self, options).into_handle()
    }
}

impl moc_web_host::WebHost for Core {
    fn config_home(&self) -> PathBuf {
        Core::config_home(self)
    }

    fn terminal_proxy(&self) -> moc_network::Route {
        self.inner.config().network.terminal.clone()
    }

    fn features(&self) -> moc_protocol::features::FeatureStates {
        Core::features(self)
    }

    fn sandbox_support(&self) -> crate::sandbox::SandboxSupport {
        Core::sandbox_support(self)
    }

    fn browser_manager(&self) -> Arc<moc_browser::BrowserManager> {
        Core::browser_manager(self)
    }

    fn server(&self, options: moc_protocol::ServerOptions) -> moc_shared::host::CoreServerHandle {
        Core::server(self, options).into_handle()
    }

    fn restart_activity(
        &self,
        confirmed_jobs: Option<usize>,
    ) -> moc_shared::host::BoxFuture<'_, (usize, usize)> {
        Box::pin(async move {
            let runtimes = self.inner.runtimes.lock().await;
            let jobs = runtimes
                .values()
                .map(|rt| rt.jobs.running_count())
                .sum::<usize>();
            let reserve = confirmed_jobs.is_some_and(|n| jobs <= n);
            let mut lifecycle = self.inner.frontends.lifecycle.lock();
            if self.frontend.is_some() && (lifecycle.0 != 1 || lifecycle.1) {
                return (1, jobs);
            }
            let active = self.inner.operations.restart_activity(reserve);
            if reserve && active == 0 {
                lifecycle.1 = true;
            }
            (active, jobs)
        })
    }

    fn session_uploads_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, String>> {
        Box::pin(async move {
            Core::session_uploads_dir(self, session_id)
                .await
                .map_err(|error| error.to_string())
        })
    }
    fn read_access<'a>(
        &'a self,
        sid: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<moc_web_host::FileAccess, String>> {
        Box::pin(async move {
            let record = self
                .inner
                .sessions
                .get(sid)
                .await
                .map_err(|e| e.to_string())?;
            let files = record.files.clone().read_owned().await;
            self.inner
                .sessions
                .check_record(sid, &record)
                .map_err(|e| e.to_string())?;
            Ok(Box::new((files, record)) as moc_web_host::FileAccess)
        })
    }
    fn upload_ticket<'a>(
        &'a self,
        sid: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<moc_web_host::UploadTicket, String>> {
        Box::pin(async move {
            let record = self
                .inner
                .sessions
                .get(sid)
                .await
                .map_err(|e| e.to_string())?;
            let weak = Arc::downgrade(&record);
            let sid = sid.to_owned();
            let core = self.clone();
            let ticket: moc_web_host::UploadTicket =
                Box::new(move || {
                    Box::pin(async move {
                        let record = weak.upgrade().ok_or_else(|| "SESSION_LOCKED".to_owned())?;
                        let files = record.files.clone().read_owned().await;
                        core.inner
                            .sessions
                            .check_record(&sid, &record)
                            .map_err(|e| e.to_string())?;
                        if core.frontend.as_ref().is_some_and(|reg| {
                            !reg.active.load(std::sync::atomic::Ordering::Acquire)
                        }) || !core.inner.sessions.holds_write_lease(&sid)
                        {
                            return Err("SESSION_LOCKED".into());
                        }
                        Ok(Box::new((files, record)) as moc_web_host::FileAccess)
                    })
                });
            Ok(ticket)
        })
    }

    fn session_browser_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, String>> {
        Box::pin(async move {
            Core::session_browser_dir(self, session_id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn stop_browser_agent<'a>(
        &'a self,
        session_id: &'a str,
    ) -> moc_shared::host::BoxFuture<'a, Result<usize, String>> {
        Box::pin(async move {
            Core::stop_browser_agent(self, session_id)
                .await
                .map_err(|error| error.to_string())
        })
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

    fn available_image_models(&self) -> Vec<moc_web_host::WebImageModel> {
        self.config_snapshot()
            .available_image_models()
            .into_iter()
            .map(|m| moc_web_host::WebImageModel {
                id: m.id,
                provider_id: m.provider_id,
                model_id: m.model_id,
                protocol: m.llm.protocol,
            })
            .collect()
    }

    fn prepare_image_request(
        &self,
        selector: &str,
    ) -> Result<(moc_llm::Protocol, moc_web_host::WebImageRequest), String> {
        let model = self
            .config_snapshot()
            .resolve_image_model(selector)
            .map_err(|error| error.to_string())?;
        let inner = Arc::clone(&self.inner);
        Ok((
            model.llm.protocol,
            Box::new(move |prompt, inputs, params| {
                Box::pin(async move {
                    inner
                        .request_images(
                            &model,
                            crate::concurrency::RequestPriority::Interactive,
                            prompt,
                            inputs,
                            params,
                        )
                        .await
                })
            }),
        ))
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
    ) -> moc_shared::host::BoxFuture<'a, Result<PathBuf, String>> {
        Box::pin(async move {
            Core::swarm_screenshot_path(self, session_id, swarm_id, seq)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn worktree_env(&self, cwd: &std::path::Path) -> Vec<(String, String)> {
        let config = self
            .inner
            .project_config(cwd)
            .unwrap_or_else(|_| self.inner.config());
        crate::worktree::hydrate::resolve_worktree_env(cwd, &config)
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
        let mut support = self.inner.sandbox_support.clone();
        let config = self.inner.config();
        if let Ok((sandbox, _, _)) = config.preview_policy(&config.cwd) {
            support.policy_notes.push(
                moc_i18n::t!(
                    "core.sandbox.policy",
                    mode = sandbox.default_mode.as_str(),
                    network = sandbox.shell_network().label()
                )
                .into_owned(),
            );
            support.policy_notes.push(
                moc_i18n::t!(
                    "core.sandbox.sharing",
                    tmp = sandbox.host.tmp.is_some(),
                    tools = sandbox.host.tools
                )
                .into_owned(),
            );
            if !sandbox.default_mode.is_unsandboxed() {
                let policy = crate::sandbox::SandboxPolicy::new(
                    sandbox.default_mode,
                    config.cwd.clone(),
                    &sandbox,
                    &Default::default(),
                    &Default::default(),
                    None,
                );
                support.policy_notes.push(policy.cache_diagnostics());
            }
            for dir in sandbox.allowed_read_dirs.iter().filter(|dir| !dir.active()) {
                support.policy_notes.push(
                    moc_i18n::t!(
                        "core.sandbox.inactive",
                        path = dir.path.display().to_string()
                    )
                    .into_owned(),
                );
            }
        }
        support
    }

    /// 会话的上传目录（[`crate::session::store::SessionPaths::uploads`]）；会话不存在时报错。
    pub async fn session_uploads_dir(&self, session_id: &str) -> Result<PathBuf, crate::CoreError> {
        Ok(self.inner.sessions.get(session_id).await?.paths.uploads())
    }

    /// 会话共享的浏览器产物目录（保存截图、下载与超长结果）；会话不存在时报错。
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
        let skills = self
            .inner
            .session_skills_async(&cwd, flags)
            .await
            .map_err(to_rpc)?;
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
                Some(&plugins),
                metadata.session.agent_preset.as_deref(),
            ),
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
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let sandbox_support = {
            let mut support = sandbox_support;
            if !config
                .ptc_worker
                .as_ref()
                .is_some_and(crate::PtcWorkerCommand::is_builtin)
            {
                support.worker_abi = 0;
                support.worker = moc_shared::sandbox::WorkerIsolation::Unchecked;
                support.failures.retain(|(key, _)| *key != "worker");
            }
            support
        };
        let mut resolved = ResolvedConfig::load_with_settings(&config, settings.clone())?;
        // 进程级语言初始化由前端入口（moc-cli）在启动 Core 后调用，避免库构造在并发测试中竞争全局 locale。
        if let Some(session_dir) = &config.session_dir {
            resolved.session.dir = session_dir.clone();
        }
        config.client.set_proxy(resolved.network.models.clone());
        let resolved = Arc::new(resolved);
        std::fs::create_dir_all(&resolved.session.dir)?;
        let sessions = Arc::new(SessionTable::new(resolved.session.dir.clone(), true));
        let browser = moc_browser::BrowserManager::new(resolved.browser_config());
        let report_sink = crate::tools::report::ReportSink::new(&resolved.home);
        let pricing = crate::pricing::PricingService::load(&resolved.home);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let workspace_files = Arc::new(crate::resources::workspace_index::WorkspaceFileIndex::new(
            shutdown.child_token(),
        ));
        let inner = Arc::new(CoreInner {
            frontends: Default::default(),
            config: RwLock::new(resolved),
            boot: config.clone(),
            injected_settings: settings,
            config_write: Mutex::new(()),
            config_epoch: tokio::sync::RwLock::new(()),
            policy_epoch: RwLock::new(0),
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
            project_configs: Arc::new(RwLock::new(HashMap::new())),
            mcp_managers: Mutex::new(HashMap::new()),
            mcp_config_errors: RwLock::new(HashMap::new()),
            mcp_status_sinks: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            mcp_watchers: Mutex::new(tokio::task::JoinSet::new()),
            skill_indexes: Arc::new(RwLock::new(HashMap::new())),
            session_skill_indexes: Arc::new(RwLock::new(HashMap::new())),
            skill_description_cache: Default::default(),
            skill_watcher: Default::default(),
            workspace_files,
            plugin_hosts: Mutex::new(HashMap::new()),
            ptc_host: Mutex::new(None),
            agents: Mutex::new(crate::agents::AgentRegistry::default()),
            supervisor: Arc::new(crate::agents::AgentSupervisor::new()),
            agent_presets: crate::agents::PresetRegistry::with_builtins(),
            agent_tasks: Mutex::new(tokio::task::JoinSet::new()),
            prompts: Mutex::new(tokio::task::JoinSet::new()),
            shutdown,
            hibernating: std::sync::atomic::AtomicBool::new(false),
            hibernating_sessions: RwLock::new(std::collections::HashSet::new()),
            user_cancelled_sessions: RwLock::new(std::collections::HashSet::new()),
            sandbox_support,
            web_state_sinks: parking_lot::Mutex::new(HashMap::new()),
            web_session_meta_sinks: parking_lot::Mutex::new(HashMap::new()),
            git_switch_lock: Mutex::new(()),
            browser,
            browser_fanout_started: std::sync::atomic::AtomicBool::new(false),
            maintenance_started: std::sync::atomic::AtomicBool::new(false),
            cwd_last_used: parking_lot::Mutex::new(HashMap::new()),
            report_sink,
            pricing,
            pricing_sync_started: std::sync::atomic::AtomicBool::new(false),
            last_worktree_gc_ms: std::sync::atomic::AtomicU64::new(0),
            worktree_report: Default::default(),
            swarm_cleanup: Default::default(),
            worktree_departures: Default::default(),
        });
        let _ = inner.operations.core.set(Arc::downgrade(&inner));
        inner.ensure_maintenance();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let startup_inner = Arc::clone(&inner);
            handle.spawn(async move {
                crate::worktree::gc::reconcile_on_startup(&startup_inner).await;
            });
        }
        let weak_inner = Arc::downgrade(&inner);
        inner
            .sessions
            .set_commit_hook(Arc::new(move |session_id, state, event| {
                let Some(inner) = weak_inner.upgrade() else {
                    return;
                };
                if matches!(
                    &event,
                    crate::session::SessionCommitEvent::Appended(Entry::PermissionChange { .. })
                ) {
                    inner.publish_permission_change(session_id, state.permission);
                }
                let Some(hub) = inner.session_hub_if_present(session_id) else {
                    return;
                };
                let pending_plans = state
                    .plans
                    .iter()
                    .filter(|plan| plan.status == moc_protocol::methods::PlanStatus::Submitted)
                    .count() as u32;
                let cold_swarm = super::events::cold_swarm_status(
                    crate::session::root_swarm_status(state),
                    false,
                );
                hub.sync_metadata(
                    Some(state.session.title.clone()),
                    Some(state.session.updated_at_ms),
                    pending_plans,
                    state.last_finish_reason.clone(),
                    state.last_finish_at_ms,
                    cold_swarm,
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
                        } else if let Some(te) =
                            state.entries.last().and_then(|e| e.message_entry())
                        {
                            match te.message.role {
                                moc_llm::Role::User if te.is_user_bubble() => {
                                    hub.publish(
                                        active_op,
                                        SessionUpdate::UserMessageCommitted {
                                            entry: Box::new(te.clone()),
                                        },
                                    );
                                }
                                moc_llm::Role::Assistant => {
                                    hub.publish(
                                        active_op,
                                        SessionUpdate::AssistantResponseCommitted {
                                            prompt_id: crate::ids::prompt_id(state.prompt_sequence),
                                            entry: Box::new(te.clone()),
                                        },
                                    );
                                }
                                _ => {}
                            }
                        } else if let Entry::TitleChange { title, .. } = entry {
                            // 和 HistoryReset 在同一提交点排序，避免已回退的标题通知迟到。
                            hub.publish(None, SessionUpdate::TitleChanged { title });
                        } else if let Entry::WorktreeChange { cwd, worktree, .. } = entry {
                            hub.publish(None, SessionUpdate::WorktreeChanged { cwd, worktree });
                        }
                    }
                    crate::session::SessionCommitEvent::QueueChanged(queue) => {
                        hub.publish(None, SessionUpdate::QueueChanged { queue });
                    }
                    crate::session::SessionCommitEvent::Rewritten(Some(reason)) => {
                        hub.publish(active_op, SessionUpdate::HistoryReset { reason });
                    }
                    crate::session::SessionCommitEvent::Rewritten(None) => {}
                }
            }));
        Ok(Arc::new(Self {
            inner,
            frontend: None,
        }))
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
        #[cfg(target_os = "linux")]
        crate::limits::shared::shutdown().await;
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
        self.inner.workspace_files.shutdown().await;
        self.inner.report_sink.shutdown().await;
        crate::worktree::gc::cleanup_on_shutdown(&self.inner).await;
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
    /// 为已授权的会话 RPC 完成槽位准入、能力快照/记录并构造连接无关的 `OperationContext`。
    pub(super) async fn admit_operation_context(
        &self,
        ctx: &RequestContext,
        session_id: &str,
        admission: OperationAdmission,
    ) -> Result<(OperationGuard, OperationContext), RpcError> {
        let (guard, remember_control_caps) = match admission {
            OperationAdmission::Main => {
                let guard = match ctx.take_admitted() {
                    Some(admitted) => OperationGuard::from_admitted(admitted),
                    None => self
                        .inner
                        .operations
                        .try_admit_main_internal(session_id.to_owned(), &self.inner.shutdown)?,
                };
                (guard, true)
            }
            OperationAdmission::Btw { request_id } => {
                let guard = match ctx.take_admitted() {
                    Some(admitted) => OperationGuard::from_admitted(admitted),
                    None => self.inner.operations.try_admit_btw_internal(
                        session_id.to_owned(),
                        request_id,
                        &self.inner.shutdown,
                    )?,
                };
                (guard, false)
            }
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        if remember_control_caps {
            self.inner
                .remember_control_capabilities(session_id, caps.clone())
                .await;
        }
        let hub = self.inner.session_hub(session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            session_id.to_owned(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        Ok((guard, op))
    }

    /// 统一完成操作准入、上下文构造，并将操作 future 挂入 `Core::run_operation` 托管执行。
    pub(super) async fn run_admitted_operation<T, F, Fut>(
        &self,
        ctx: &RequestContext,
        session_id: &str,
        admission: OperationAdmission,
        run: F,
    ) -> Result<T, RpcError>
    where
        T: Send + 'static,
        F: FnOnce(OperationContext, OperationGuard) -> Fut,
        Fut: Future<Output = Result<T, RpcError>> + Send + 'static,
    {
        let (guard, op) = self
            .admit_operation_context(ctx, session_id, admission)
            .await?;
        let cancel = guard.cancel.clone();
        let result = self.run_operation(cancel, run(op, guard)).await;
        self.inner
            .flush_session_updates_for_connection(session_id, ctx.connection_id())
            .await;
        result
    }

    /// 把 Core 托管的长操作挂在 `CoreInner.prompts` 上运行：
    /// 发起 RPC 的连接断开只会丢弃结果接收端，操作本身继续完成直至终态或显式取消 / `Core::shutdown`。
    pub(super) async fn run_operation<T: Send + 'static>(
        &self,
        cancel: tokio_util::sync::CancellationToken,
        running: impl Future<Output = Result<T, RpcError>> + Send + 'static,
    ) -> Result<T, RpcError> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task = async move {
            let _ = sender.send(running.await);
        };
        if !self.inner.spawn_operation(cancel, Box::pin(task)).await {
            return Err(RpcError::of(RpcErrorCode::RequestCancelled));
        }
        receiver.await.map_err(protocol_to_rpc)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::methods::{
        ClientCapabilities, ClientInfo, InitializeParams, InitializeResult, ServerCapabilities,
        ServerInfo, SessionList, SessionListParams, SessionListResult,
    };
    use moc_protocol::{
        Admission, AdmittedOperation, AgentService, ClientBuilder, Method, Server, ServiceFuture,
        transport,
    };

    struct CaptureService {
        admitted: Arc<parking_lot::Mutex<Option<AdmittedOperation>>>,
        captured: Arc<parking_lot::Mutex<Option<RequestContext>>>,
    }

    impl AgentService for CaptureService {
        fn admit_operation(
            &self,
            _connection_id: u64,
            method: &str,
            _params: Option<&serde_json::Value>,
        ) -> Admission {
            if method == SessionList::NAME
                && let Some(op) = self.admitted.lock().take()
            {
                return Admission::Admitted(op);
            }
            Admission::NotOperation
        }

        fn initialize(
            &self,
            ctx: RequestContext,
            params: InitializeParams,
        ) -> ServiceFuture<'_, Result<InitializeResult, RpcError>> {
            *self.captured.lock() = Some(ctx);
            Box::pin(std::future::ready(Ok(InitializeResult {
                protocol_version: params.protocol_version,
                server: ServerInfo {
                    name: "capture".into(),
                    version: "0".into(),
                },
                capabilities: ServerCapabilities::default(),
                tips: Vec::new(),
                startup_tip: None,
            })))
        }

        fn session_list(
            &self,
            ctx: RequestContext,
            _params: SessionListParams,
        ) -> ServiceFuture<'_, Result<SessionListResult, RpcError>> {
            *self.captured.lock() = Some(ctx);
            Box::pin(std::future::ready(Ok(SessionListResult {
                sessions: Vec::new(),
                statuses: Default::default(),
            })))
        }

        fn config_get(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::ConfigGetParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::ConfigGetResult, RpcError>> {
            unreachable!()
        }

        fn plugin_list(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::PluginListParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::PluginListResult, RpcError>> {
            unreachable!()
        }

        fn plugin_run_command(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::PluginRunCommandParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::PluginRunCommandResult, RpcError>>
        {
            unreachable!()
        }

        fn session_new(
            &self,
            _: RequestContext,
            _: moc_protocol::SessionNewParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_load(
            &self,
            _: RequestContext,
            _: moc_protocol::SessionLoadParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionLoadResult, RpcError>> {
            unreachable!()
        }

        fn session_unload(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionUnloadParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::Empty, RpcError>> {
            unreachable!()
        }

        fn session_rename(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionRenameParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_regenerate_title(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionRegenerateTitleParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::Empty, RpcError>> {
            unreachable!()
        }

        fn session_delete(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionDeleteParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::Empty, RpcError>> {
            unreachable!()
        }

        fn session_unlock(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionUnlockParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::Empty, RpcError>> {
            unreachable!()
        }

        fn session_set_engine(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetEngineParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_set_autonomy(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetAutonomyParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_plan_mode(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionPlanModeParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_set_grill(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetGrillParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_set_permission(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetPermissionParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_set_model(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetModelParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionSetModelResult, RpcError>>
        {
            unreachable!()
        }

        fn session_set_fast_mode(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionSetFastModeParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::SessionInfo, RpcError>> {
            unreachable!()
        }

        fn session_dismiss_degradation(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionDismissDegradationParams,
        ) -> ServiceFuture<
            '_,
            Result<moc_protocol::methods::SessionDismissDegradationResult, RpcError>,
        > {
            unreachable!()
        }

        fn session_goal(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionGoalParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionGoalResult, RpcError>> {
            unreachable!()
        }

        fn session_plan_approve(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionPlanApproveParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionPlanApproveResult, RpcError>>
        {
            unreachable!()
        }

        fn session_plan_revise(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionPlanReviseParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionPlanReviseResult, RpcError>>
        {
            unreachable!()
        }

        fn session_plan_diff(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionPlanDiffParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionPlanDiffResult, RpcError>>
        {
            unreachable!()
        }

        fn session_compact(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionCompactParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::methods::CompactResult, RpcError>> {
            unreachable!()
        }

        fn session_context(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionContextParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::ContextUsageResult, RpcError>> {
            unreachable!()
        }

        fn session_context_content(
            &self,
            _: RequestContext,
            _: moc_protocol::methods::SessionContextContentParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::ContextContentResult, RpcError>> {
            unreachable!()
        }

        fn session_prompt(
            &self,
            _: RequestContext,
            _: moc_protocol::PromptParams,
        ) -> ServiceFuture<'_, Result<moc_protocol::PromptResult, RpcError>> {
            unreachable!()
        }
    }

    fn test_core() -> (tempfile::TempDir, Core) {
        let root = tempfile::tempdir().expect("临时目录");
        let home = root.path().join("home");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let core = Core::new_with_sandbox_support(
            CoreConfig {
                home,
                cwd,
                session_dir: Some(root.path().join("sessions")),
                ..Default::default()
            },
            crate::sandbox::SandboxSupport::full_only(),
        )
        .expect("创建测试 Core");
        (root, (*core).clone())
    }

    async fn make_request_context(
        frontend: &str,
        admitted: Option<AdmittedOperation>,
    ) -> RequestContext {
        let captured = Arc::new(parking_lot::Mutex::new(None));
        let service = CaptureService {
            admitted: Arc::new(parking_lot::Mutex::new(admitted)),
            captured: Arc::clone(&captured),
        };
        let server = Server::new(service);
        let (server_side, client_side) = transport::duplex(16384);
        let conn = server.spawn(server_side);
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "test-client".into(),
            version: "1".into(),
            frontend: frontend.into(),
        })
        .connect(client_side)
        .await
        .expect("连接测试服务");
        if captured.lock().is_some() {
            let _ = client
                .call::<SessionList>(SessionListParams::default())
                .await
                .expect("调用 session/list 捕获上下文");
        }
        let ctx = captured.lock().take().expect("应捕获 RequestContext");
        drop(client);
        server.shutdown();
        drop(conn);
        ctx
    }

    #[tokio::test]
    async fn run_admitted_main_records_capabilities_and_holds_guard_until_done() {
        let (_dir, core) = test_core();
        let ctx = make_request_context("webui", None).await;
        core.inner.capabilities.write().insert(
            ctx.connection_id(),
            ClientCapabilities {
                ask_requests: true,
                permission_requests: true,
            },
        );

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let core_for_task = core.clone();
        let ctx_for_task = ctx.clone();

        let task = tokio::spawn(async move {
            core_for_task
                .run_admitted_operation(
                    &ctx_for_task,
                    "ses_main",
                    OperationAdmission::Main,
                    |op, guard| async move {
                        let _guard = guard;
                        let _ = entered_tx.send(op.capabilities.clone());
                        let _ = release_rx.await;
                        Ok("ok")
                    },
                )
                .await
        });

        let caps = entered_rx.await.expect("操作应已启动");
        assert!(caps.ask_requests);
        assert!(caps.permission_requests);
        assert!(caps.web_widgets);
        assert_eq!(caps.frontend, "webui");

        let remembered = core
            .inner
            .runtime("ses_main")
            .await
            .last_control_caps
            .lock()
            .clone();
        assert_eq!(remembered, Some(caps));

        // 守卫仍由运行中的任务持有，同会话主操作应被拒绝为 SessionBusy。
        let busy_err = core
            .admit_operation_context(&ctx, "ses_main", OperationAdmission::Main)
            .await
            .err()
            .expect("运行中时应报 SessionBusy");
        assert_eq!(busy_err.code, RpcErrorCode::SessionBusy.code());

        let _ = release_tx.send(());
        let outcome = task.await.expect("任务不 panic").expect("主操作应成功");
        assert_eq!(outcome, "ok");

        // 操作完成后守卫已释放，可再次准入。
        let (guard, _op) = core
            .admit_operation_context(&ctx, "ses_main", OperationAdmission::Main)
            .await
            .expect("完成后应释放主操作槽");
        drop(guard);
    }

    #[tokio::test]
    async fn run_admitted_btw_skips_control_capability_recording_and_releases_slot() {
        let (_dir, core) = test_core();
        let ctx = make_request_context("webui", None).await;
        core.inner.capabilities.write().insert(
            ctx.connection_id(),
            ClientCapabilities {
                ask_requests: true,
                ..Default::default()
            },
        );

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let core_for_task = core.clone();
        let ctx_for_task = ctx.clone();

        let task = tokio::spawn(async move {
            core_for_task
                .run_admitted_operation(
                    &ctx_for_task,
                    "ses_btw",
                    OperationAdmission::Btw { request_id: 42 },
                    |op, guard| async move {
                        let _guard = guard;
                        let _ = entered_tx.send(op.capabilities.clone());
                        let _ = release_rx.await;
                        Ok(42u64)
                    },
                )
                .await
        });

        let caps = entered_rx.await.expect("btw 操作应已启动");
        assert!(caps.ask_requests);
        assert!(caps.web_widgets);

        // Btw 绝不记录 control 能力快照。
        let remembered = core
            .inner
            .runtime("ses_btw")
            .await
            .last_control_caps
            .lock()
            .clone();
        assert_eq!(remembered, None);

        // 同会话并发 Btw 应报 SessionBusy，但主通道不受阻塞。
        let btw_busy = core
            .admit_operation_context(&ctx, "ses_btw", OperationAdmission::Btw { request_id: 43 })
            .await
            .err()
            .expect("并发 btw 应报 SessionBusy");
        assert_eq!(btw_busy.code, RpcErrorCode::SessionBusy.code());

        let (main_guard, _main_op) = core
            .admit_operation_context(&ctx, "ses_btw", OperationAdmission::Main)
            .await
            .expect("btw 不应阻塞主通道");
        drop(main_guard);

        let _ = release_tx.send(());
        let outcome = task.await.expect("任务不 panic").expect("btw 应成功");
        assert_eq!(outcome, 42);

        // Btw 完成后槽位释放。
        let (btw_guard, _btw_op) = core
            .admit_operation_context(&ctx, "ses_btw", OperationAdmission::Btw { request_id: 43 })
            .await
            .expect("btw 完成后应释放槽位");
        drop(btw_guard);
    }

    #[tokio::test]
    async fn admit_reuses_preadmitted_guard_and_propagates_shutdown_cancellation() {
        let (_dir, core) = test_core();
        let pre_guard = core
            .inner
            .operations
            .try_admit_main_internal("ses_pre".into(), &core.inner.shutdown)
            .expect("预准入成功");
        let expected_id = pre_guard.operation_id.clone();

        let ctx = make_request_context("tui", Some(pre_guard.into_admitted())).await;
        let (guard, op) = core
            .admit_operation_context(&ctx, "ses_pre", OperationAdmission::Main)
            .await
            .expect("应复用预准入守卫");
        assert_eq!(guard.operation_id, expected_id);
        assert_eq!(op.operation_id, expected_id);
        drop(guard);

        // 关闭后准入应返回 RequestCancelled。
        core.inner.shutdown.cancel();
        let cancelled = core
            .admit_operation_context(&ctx, "ses_pre", OperationAdmission::Main)
            .await
            .err()
            .expect("关闭后应拒绝准入");
        assert_eq!(cancelled.code, RpcErrorCode::RequestCancelled.code());
    }

    #[tokio::test]
    async fn disconnected_operation_still_drains_on_shutdown() {
        let (_dir, core) = test_core();
        // 独立令牌模拟预准入操作，不能依靠 shutdown 的子令牌自动传播取消。
        let cancel = tokio_util::sync::CancellationToken::new();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (finished, drained) = tokio::sync::oneshot::channel();
        let operation = core.run_operation(cancel.clone(), async move {
            started.send(()).unwrap();
            cancel.cancelled().await;
            finished.send(()).unwrap();
            Ok(())
        });
        tokio::select! {
            result = operation => panic!("未停机就结束了操作：{result:?}"),
            result = ready => result.unwrap(),
        }
        // select 已丢弃 RPC 等待端；停机仍须取消并等待托管任务收尾。
        tokio::time::timeout(std::time::Duration::from_secs(5), core.shutdown())
            .await
            .expect("停机未能排空操作");
        drained.await.expect("操作在收尾前被丢弃");
    }
    #[tokio::test]
    async fn run_admitted_operation_cancels_on_shutdown_and_releases_guard() {
        let (_dir, core) = test_core();
        let ctx = make_request_context("tui", None).await;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let core_for_task = core.clone();
        let ctx_for_task = ctx.clone();

        let task = tokio::spawn(async move {
            core_for_task
                .run_admitted_operation(
                    &ctx_for_task,
                    "ses_shutdown",
                    OperationAdmission::Main,
                    |op, guard| async move {
                        let _guard = guard;
                        let _ = entered_tx.send(());
                        op.cancel.cancelled().await;
                        Err::<(), RpcError>(RpcError::of(RpcErrorCode::RequestCancelled))
                    },
                )
                .await
        });

        entered_rx.await.expect("操作应已启动");
        core.inner.shutdown.cancel();

        let err = task
            .await
            .expect("任务不 panic")
            .expect_err("关闭应取消运行中操作");
        assert_eq!(err.code, RpcErrorCode::RequestCancelled.code());
        assert!(
            !core.inner.operations.is_session_busy("ses_shutdown"),
            "取消结束后应释放主操作槽"
        );
    }

    #[tokio::test]
    async fn session_list_backfills_unhydrated_live_hub_from_persisted_summary() {
        let (_dir, core) = test_core();
        let info = core
            .inner
            .sessions
            .create(
                "/tmp/project",
                "p/m",
                moc_protocol::methods::SessionEngine::Standard,
                moc_protocol::methods::SessionPermission::Full,
                Some("并发附着竞态测试"),
                crate::session::entries::SessionOrigin::root(),
                false,
            )
            .await
            .expect("创建会话");
        core.inner
            .sessions
            .append(
                &info.id,
                crate::session::entries::EntryPayload::Message {
                    message: moc_llm::Message::user_text("开始"),
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
            )
            .await
            .expect("追加用户消息");
        core.inner
            .sessions
            .append(
                &info.id,
                crate::session::entries::EntryPayload::PromptEnd {
                    finish_reason: moc_llm::FinishReason::Other("error".into()),
                    failure: None,
                    error: Some("boom".into()),
                },
            )
            .await
            .expect("追加失败终态");
        let commit: crate::swarm::Commit = serde_json::from_value(serde_json::json!({
            "summary": moc_protocol::methods::SwarmSummary {
                root_id: info.id.clone(),
                swarm_id: "00000000-0000-0000-0000-000000000001".into(),
                phase: moc_protocol::methods::SwarmPhase::Running,
                title: "暂停蜂群".into(),
                revision: 1,
                version: 1,
                head: 0,
                paused: true,
                automatic: false,
                pulse: moc_protocol::methods::SwarmPulse {
                    members: 3,
                    working: 0,
                    queued: 0,
                    interrupted: 0,
                    workers: Some(2),
                },
            },
            "position": { "start": 0, "snapshot": 0, "end": 0 },
            "previous": null,
            "sessions": [],
        }))
        .expect("构造蜂群提交");
        core.inner
            .sessions
            .append(
                &info.id,
                crate::session::entries::EntryPayload::SwarmCommit {
                    commit: Box::new(commit),
                },
            )
            .await
            .expect("追加蜂群提交");

        // 模拟重启重连时 session/attach 刚建出空壳 SessionEventHub、尚未完成 sync_swarm 的窗口。
        let _unhydrated = core.inner.session_hub(&info.id);
        let ctx = make_request_context("webui", None).await;
        let listed = moc_protocol::AgentService::session_list(
            &core,
            ctx,
            moc_protocol::methods::SessionListParams::default(),
        )
        .await
        .expect("列出会话");

        let status = listed
            .statuses
            .iter()
            .find(|s| s.session_id == info.id)
            .expect("应返回该会话状态摘要");
        let swarm = status.swarm.as_ref().expect("未预热 hub 不得丢失蜂群状态");
        assert!(swarm.paused);
        assert_eq!(swarm.pulse.workers, Some(2));
        assert_eq!(
            status
                .last_outcome
                .as_ref()
                .and_then(|o| o.finish_reason.clone()),
            Some(moc_llm::FinishReason::Other("error".into()))
        );
    }
}
