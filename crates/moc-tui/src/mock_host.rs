//! 纯内存 `TuiHost` 测试替身：实现 `moc_protocol::AgentService`、`CoreServerOps` 与 `TuiHost`，
//! 使 `moc-tui` 单元测试无需依赖 `moc-core` 即可完成握手与轻量会话操作。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use moc_protocol::methods::{
    CompactResult, ConfigGetParams, ConfigGetResult, ContextContentResult, ContextUsageResult,
    Empty, InitializeParams, InitializeResult, ModelInfo, PluginListParams, PluginListResult,
    PluginRunCommandParams, PluginRunCommandResult, PromptParams, PromptResult,
    SessionAttachParams, SessionAttachResult, SessionAttachSnapshotPayload, SessionCompactParams,
    SessionContextContentParams, SessionContextParams, SessionDeleteParams,
    SessionDismissDegradationParams, SessionDismissDegradationResult, SessionGoalParams,
    SessionGoalResult, SessionInfo, SessionListParams, SessionListResult, SessionLoadPageParams,
    SessionLoadPageResult, SessionLoadParams, SessionLoadResult, SessionNewParams,
    SessionPermission, SessionPlanApproveParams, SessionPlanApproveResult, SessionPlanDiffParams,
    SessionPlanDiffResult, SessionPlanModeParams, SessionPlanReviseParams,
    SessionPlanReviseResult, SessionRegenerateTitleParams, SessionRenameParams,
    SessionSetAutonomyParams, SessionSetEngineParams, SessionSetFastModeParams,
    SessionSetGrillParams, SessionSetModelParams, SessionSetModelResult,
    SessionSetPermissionParams, SessionSnapshot, SessionUnloadParams, SessionUnlockParams,
};
use moc_protocol::{
    AgentService, PROTOCOL_VERSION, RequestContext, RpcError, RpcErrorCode, Server,
    ServerCapabilities, ServerConnection, ServerInfo, ServerOptions, ServiceFuture,
};
use moc_shared::host::{CoreServerHandle, CoreServerOps, TuiHost};
use moc_shared::sandbox::SandboxSupport;

fn not_supported<'a, T: Send + 'a>() -> ServiceFuture<'a, Result<T, RpcError>> {
    Box::pin(std::future::ready(Err(RpcError::of(
        RpcErrorCode::NotSupported,
    ))))
}

fn ready_ok<'a, T: Send + 'a>(value: T) -> ServiceFuture<'a, Result<T, RpcError>> {
    Box::pin(std::future::ready(Ok(value)))
}

struct MockAgentService {
    cwd: String,
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, SessionInfo>>,
}

impl MockAgentService {
    fn new(cwd: String) -> Self {
        Self {
            cwd,
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    fn get_session(&self, id: &str) -> Result<SessionInfo, RpcError> {
        self.sessions
            .lock()
            .expect("mock 会话表未中毒")
            .get(id)
            .cloned()
            .ok_or_else(|| RpcError::of(RpcErrorCode::SessionNotFound))
    }
}

impl AgentService for MockAgentService {
    fn initialize(
        &self,
        _ctx: RequestContext,
        _params: InitializeParams,
    ) -> ServiceFuture<'_, Result<InitializeResult, RpcError>> {
        ready_ok(InitializeResult {
            protocol_version: PROTOCOL_VERSION.into(),
            server: ServerInfo {
                name: "moc-core".into(),
                version: moc_shared::version().into(),
            },
            capabilities: ServerCapabilities {
                session_queue: true,
                ..ServerCapabilities::default()
            },
            tips: Vec::new(),
            startup_tip: None,
        })
    }

    fn config_get(
        &self,
        _ctx: RequestContext,
        _params: ConfigGetParams,
    ) -> ServiceFuture<'_, Result<ConfigGetResult, RpcError>> {
        ready_ok(ConfigGetResult {
            models: vec![ModelInfo {
                id: "test/model".into(),
                display_name: "test/model".into(),
                thinking_levels: Some(vec![
                    "off".into(),
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                ]),
                context_window: Some(200_000),
                max_output_tokens: Some(4096),
                pricing: None,
                pricing_origin: None,
                auto_pricing: None,
                auto_pricing_origin: None,
                inputs: Vec::new(),
                fast_mode: false,
            }],
            default_model: Some("test/model".into()),
            recent_models: Vec::new(),
            pinned_models: Vec::new(),
            unpinned_recent_models: None,
            model_levels: BTreeMap::new(),
            agents: Vec::new(),
            default_agent: None,
            cwd: self.cwd.clone(),
            default_workspace: None,
            fusion: None,
            features: Default::default(),
            language: Some("zh".into()),
        })
    }

    fn plugin_list(
        &self,
        _ctx: RequestContext,
        _params: PluginListParams,
    ) -> ServiceFuture<'_, Result<PluginListResult, RpcError>> {
        not_supported()
    }

    fn plugin_run_command(
        &self,
        _ctx: RequestContext,
        _params: PluginRunCommandParams,
    ) -> ServiceFuture<'_, Result<PluginRunCommandResult, RpcError>> {
        not_supported()
    }

    fn session_new(
        &self,
        _ctx: RequestContext,
        params: SessionNewParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("ses_mock_{seq}");
        let info = SessionInfo {
            id: id.clone(),
            title: params.title.unwrap_or_default(),
            model: params.model.unwrap_or_else(|| "test/model".into()),
            permission: SessionPermission::Full,
            engine: params.engine,
            autonomy: moc_protocol::SessionAutonomy::Default,
            plan_active: params.plan_active,
            grill: params.grill,
            pending_plans: 0,
            fast_mode: params.fast_mode,
            engine_locked: false,
            parent_session_id: None,
            forked_from: None,
            agent_preset: None,
            delegation_depth: 0,
            cwd: params.cwd.unwrap_or_else(|| self.cwd.clone()),
            created_at_ms: seq,
            updated_at_ms: seq,
            lock: None,
            worktree: None,
        };
        self.sessions
            .lock()
            .expect("mock 会话表未中毒")
            .insert(id, info.clone());
        ready_ok(info)
    }

    fn session_list(
        &self,
        _ctx: RequestContext,
        _params: SessionListParams,
    ) -> ServiceFuture<'_, Result<SessionListResult, RpcError>> {
        let sessions = self
            .sessions
            .lock()
            .expect("mock 会话表未中毒")
            .values()
            .cloned()
            .collect();
        ready_ok(SessionListResult {
            sessions,
            statuses: Vec::new(),
        })
    }

    fn session_load(
        &self,
        _ctx: RequestContext,
        params: SessionLoadParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        let result = self.get_session(&params.session_id).map(|session| SessionLoadResult {
            session,
            entries: Vec::new(),
            truncated: false,
            todos: Vec::new(),
            plans: Vec::new(),
            child_calls: Vec::new(),
            goal: None,
            grill_decisions: Vec::new(),
            user_image_count: 0,
        });
        Box::pin(std::future::ready(result))
    }

    fn session_load_page(
        &self,
        _ctx: RequestContext,
        params: SessionLoadPageParams,
    ) -> ServiceFuture<'_, Result<SessionLoadPageResult, RpcError>> {
        let result = self
            .get_session(&params.session_id)
            .map(|session| SessionLoadPageResult {
                session,
                entries: Vec::new(),
                has_more: false,
                todos: Vec::new(),
                plans: Vec::new(),
                child_calls: Vec::new(),
                chat: None,
                content_truncated: false,
                redo_entries: Vec::new(),
                redo_has_more: false,
                redo_tip_entry_id: None,
                plans_before: None,
                goal: None,
                grill_decisions: Vec::new(),
                partial_user: None,
                user_image_count: 0,
            });
        Box::pin(std::future::ready(result))
    }

    fn session_attach(
        &self,
        _ctx: RequestContext,
        params: SessionAttachParams,
    ) -> ServiceFuture<'_, Result<SessionAttachResult, RpcError>> {
        let result = self.get_session(&params.session_id).map(|session| {
            let read_only = params.mode == moc_protocol::SessionAttachMode::Observe;
            let snapshot = SessionSnapshot {
                session,
                read_only,
                history: None,
                active_operation: None,
                main_operation_id: None,
                queue: Default::default(),
                last_outcome: None,
                btw_turns: Vec::new(),
                pending_interactions: Vec::new(),
                jobs: Vec::new(),
                job_outputs: Default::default(),
                agents: Vec::new(),
                skills_compact: None,
                recoverable: None,
                swarm: None,
                boost: None,
                turbo: None,
                fusion_pending: false,
                grill_decisions: Vec::new(),
                context_usage: None,
                plugins: None,
                mcp_status: None,
                plan_reviews: Vec::new(),
            };
            SessionAttachResult {
                subscription_id: format!("sub_{}", params.session_id),
                epoch: 1,
                seq: 0,
                read_only,
                snapshot: SessionAttachSnapshotPayload::Inline {
                    snapshot: Box::new(snapshot),
                },
            }
        });
        Box::pin(std::future::ready(result))
    }

    fn session_unload(
        &self,
        _ctx: RequestContext,
        _params: SessionUnloadParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        ready_ok(Empty {})
    }

    fn session_rename(
        &self,
        _ctx: RequestContext,
        _params: SessionRenameParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_regenerate_title(
        &self,
        _ctx: RequestContext,
        _params: SessionRegenerateTitleParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    fn session_delete(
        &self,
        _ctx: RequestContext,
        _params: SessionDeleteParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    fn session_dismiss_degradation(
        &self,
        _ctx: RequestContext,
        _params: SessionDismissDegradationParams,
    ) -> ServiceFuture<'_, Result<SessionDismissDegradationResult, RpcError>> {
        not_supported()
    }

    fn session_unlock(
        &self,
        _ctx: RequestContext,
        _params: SessionUnlockParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    fn session_set_engine(
        &self,
        _ctx: RequestContext,
        _params: SessionSetEngineParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_set_autonomy(
        &self,
        _ctx: RequestContext,
        _params: SessionSetAutonomyParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_plan_mode(
        &self,
        _ctx: RequestContext,
        _params: SessionPlanModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_set_grill(
        &self,
        _ctx: RequestContext,
        _params: SessionSetGrillParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_set_permission(
        &self,
        _ctx: RequestContext,
        _params: SessionSetPermissionParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_set_model(
        &self,
        _ctx: RequestContext,
        _params: SessionSetModelParams,
    ) -> ServiceFuture<'_, Result<SessionSetModelResult, RpcError>> {
        not_supported()
    }

    fn session_set_fast_mode(
        &self,
        _ctx: RequestContext,
        _params: SessionSetFastModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        not_supported()
    }

    fn session_goal(
        &self,
        _ctx: RequestContext,
        _params: SessionGoalParams,
    ) -> ServiceFuture<'_, Result<SessionGoalResult, RpcError>> {
        not_supported()
    }

    fn session_plan_approve(
        &self,
        _ctx: RequestContext,
        _params: SessionPlanApproveParams,
    ) -> ServiceFuture<'_, Result<SessionPlanApproveResult, RpcError>> {
        not_supported()
    }

    fn session_plan_revise(
        &self,
        _ctx: RequestContext,
        _params: SessionPlanReviseParams,
    ) -> ServiceFuture<'_, Result<SessionPlanReviseResult, RpcError>> {
        not_supported()
    }

    fn session_plan_diff(
        &self,
        _ctx: RequestContext,
        _params: SessionPlanDiffParams,
    ) -> ServiceFuture<'_, Result<SessionPlanDiffResult, RpcError>> {
        not_supported()
    }

    fn session_compact(
        &self,
        _ctx: RequestContext,
        _params: SessionCompactParams,
    ) -> ServiceFuture<'_, Result<CompactResult, RpcError>> {
        not_supported()
    }

    fn session_context(
        &self,
        _ctx: RequestContext,
        _params: SessionContextParams,
    ) -> ServiceFuture<'_, Result<ContextUsageResult, RpcError>> {
        not_supported()
    }

    fn session_context_content(
        &self,
        _ctx: RequestContext,
        _params: SessionContextContentParams,
    ) -> ServiceFuture<'_, Result<ContextContentResult, RpcError>> {
        not_supported()
    }

    fn session_prompt(
        &self,
        _ctx: RequestContext,
        _params: PromptParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        not_supported()
    }
}

struct MockCoreServer {
    server: Arc<Server>,
}

impl CoreServerOps for MockCoreServer {
    fn connect(&self, capacity: usize) -> (tokio::io::DuplexStream, ServerConnection) {
        let (core_side, frontend_side) = moc_protocol::transport::duplex(capacity);
        let connection = self.server.spawn(core_side);
        (frontend_side, connection)
    }

    fn shutdown(&self) {
        self.server.shutdown();
    }
}

/// 纯内存 TUI 宿主：提供 `moc-core` 握手与轻量内存会话存储，无磁盘与内核依赖。
pub(crate) struct MockTuiHost {
    config_home: PathBuf,
    servers: Mutex<Vec<Arc<Server>>>,
}

impl MockTuiHost {
    pub(crate) fn new(config_home: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            config_home,
            servers: Mutex::new(Vec::new()),
        })
    }

    pub(crate) async fn shutdown(&self) {
        let servers = std::mem::take(&mut *self.servers.lock().expect("mock 服务器列表未中毒"));
        for server in servers {
            server.shutdown();
        }
    }
}

impl TuiHost for MockTuiHost {
    fn config_home(&self) -> PathBuf {
        self.config_home.clone()
    }

    fn sandbox_support(&self) -> SandboxSupport {
        SandboxSupport::full_only()
    }

    fn probe_browser(&self) -> moc_protocol::methods::BrowserProbeResult {
        moc_protocol::methods::BrowserProbeResult {
            platform: std::env::consts::OS.into(),
            wsl_mode: moc_protocol::methods::BrowserWslMode::NotWsl,
            candidates: Vec::new(),
            resolved: None,
            guidance: None,
        }
    }

    fn server(&self, options: ServerOptions) -> CoreServerHandle {
        let cwd = self.config_home.to_string_lossy().into_owned();
        let server = Server::with_options(MockAgentService::new(cwd), options);
        self.servers
            .lock()
            .expect("mock 服务器列表未中毒")
            .push(Arc::clone(&server));
        CoreServerHandle::new(Arc::new(MockCoreServer { server }))
    }
}
