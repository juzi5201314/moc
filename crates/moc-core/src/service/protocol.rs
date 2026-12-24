//! JSON-RPC 协议适配器：保持单一 trait 实现，业务操作委派给各领域模块。

use super::control::{self, GoalMutation, SessionAction};
use super::errors::{invalid_params, job_error, to_rpc, write_lease_error};
use super::operation::{OperationContext, OperationGuard};
use super::{
    Core, bash, browser_api, btw, config_api, context, debug_info, export, git, history, inspect,
    management, mcp_api, mode, plugin_api, prompt, resource_api, session_api, session_config,
    usage,
};
use crate::compact;
use crate::session::store::now_ms;
use moc_protocol::methods::{
    AgentListParams, AgentListResult, AgentMessageParams, AgentMessageResult, AgentRetryParams,
    AgentRetryResult, AgentSpawnParams, AgentSpawnResult, AgentStopParams, AgentStopResult,
    AgentWaitParams, AgentWaitResult, BtwCancelParams, BtwCancelResult, ChartAnalyzeParams,
    ChartAnalyzeResult, ClientUpdateCapabilitiesParams, CompactResult, ConfigGetParams,
    ConfigGetResult, ContextContentResult, ContextUsageResult, Empty, EmptyParams,
    FsCreateDirParams, FsCreateDirResult, FsCreateFileParams, FsCreateFileResult, FsDeleteParams,
    FsFileEncoding, FsListDirBatchItem, FsListDirParams, FsListDirResult, FsListDirsParams,
    FsListDirsResult, FsReadFileParams, FsReadFileResult, FsRenameParams, FsRenameResult,
    FsStatItem, FsStatParams, FsStatResult, FsWriteFileParams, FsWriteFileResult, GoalAction,
    InitializeParams, InitializeResult, JobListParams, JobListResult, JobOutputParams,
    JobOutputResult, JobResult, JobTarget, McpListParams, McpReconnectParams, McpStatusSnapshot,
    OperationKind, OperationOutcomeSummary, OperationPhase, PluginListParams, PluginListResult,
    PluginReloadParams, PluginReloadResult, PluginRunCommand, PluginRunCommandParams,
    PluginRunCommandResult, PromptResult, ResourceCompleteParams, ResourceCompleteResult,
    ResourceInspectParams, ResourceInspectResult, ResourceListBatchParams, ResourceListBatchResult,
    ResourceListParams, ResourceListResult, ResourceReadParams, ResourceReadResult,
    ResourceWriteParams, ResourceWriteResult,
    ServerCapabilities, ServerInfo, SessionAttachParams, SessionAttachResult, SessionBash,
    SessionBtw, SessionCancelParams, SessionCancelResult, SessionCompact, SessionCompactParams,
    SessionContextContentParams, SessionContextParams, SessionContinuationHoldParams,
    SessionDeleteParams, SessionDetachParams, SessionGoalParams, SessionGoalResult, SessionInfo,
    SessionInteractionReplyParams, SessionInteractionReplyResult, SessionListParams,
    SessionListResult, SessionLoadPageParams, SessionLoadPageResult, SessionLoadParams,
    SessionLoadResult, SessionNewParams, SessionPlanApprove, SessionPlanApproveParams,
    SessionPlanApproveResult, SessionPlanDiffParams, SessionPlanDiffResult,
    SessionPlanReviseParams, SessionPlanReviseResult, SessionPrompt, SessionReask,
    SessionReaskParams, SessionRedoParams, SessionRegenerateTitleParams, SessionRenameParams,
    SessionRetry, SessionRetryParams, SessionRewindParams, SessionSearchParams,
    SessionSearchResult, SessionSetAutonomyParams, SessionSetEngineParams,
    SessionSetFastModeParams, SessionSetGrillParams, SessionSetModelParams, SessionSetModelResult,
    SessionSetPermissionParams, SessionSteer, SessionUnloadParams, SessionUnlockParams,
    SessionUpdate, SessionUsageParams, SessionUsageResult, SkillsCompact, SwarmControlParams,
    SwarmMessagesParams, SwarmMessagesResult, SwarmStart, SwarmStartParams, SwarmViewParams,
    SwarmViewResult, UnsteerParams, UnsteerResult, WebStateDocument, WebStateGetParams,
    WebStateSaveParams, WorkspaceGitBranchParams, WorkspaceGitBranchResult,
    WorkspaceGitBranchesParams, WorkspaceGitBranchesResult, WorkspaceGitSwitchParams,
    WorkspaceGitSwitchResult,
};
use moc_protocol::{Admission, AgentService, Method, RequestContext, RpcError, RpcErrorCode};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn str_field<'a>(params: Option<&'a Value>, key: &str) -> Option<&'a str> {
    params.and_then(|v| v.get(key)).and_then(Value::as_str)
}

fn u64_field(params: Option<&Value>, key: &str) -> Option<u64> {
    params.and_then(|v| v.get(key)).and_then(Value::as_u64)
}

impl AgentService for Core {
    fn alloc_connection_id(&self) -> Option<u64> {
        Some(self.inner.next_connection.fetch_add(1, Ordering::Relaxed))
    }

    fn on_connection_closed(&self, connection_id: u64) {
        let released = self.inner.on_connection_closed(connection_id);
        if released.is_empty() || self.inner.shutdown.is_cancelled() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            for session_id in released {
                let caps = inner
                    .effective_session_capabilities(&session_id, &Default::default())
                    .await;
                control::after_non_prompt_op(&inner, &caps, &session_id).await;
            }
        });
    }

    fn admit_operation(
        &self,
        connection_id: u64,
        method: &str,
        params: Option<&Value>,
    ) -> Admission {
        if self.inner.shutdown.is_cancelled() {
            return Admission::NotOperation;
        }
        let main_kind = match method {
            <SessionPrompt as Method>::NAME | <SwarmStart as Method>::NAME => {
                Some(OperationKind::Prompt)
            }
            <SessionRetry as Method>::NAME => Some(OperationKind::Retry),
            <SessionBash as Method>::NAME => Some(OperationKind::Bash),
            <SessionCompact as Method>::NAME => Some(OperationKind::Compact),
            <SessionReask as Method>::NAME => Some(OperationKind::Reask),
            <SessionPlanApprove as Method>::NAME => Some(OperationKind::PlanApprove),
            <PluginRunCommand as Method>::NAME => Some(OperationKind::PluginCommand),
            _ => None,
        };
        if let Some(kind) = main_kind {
            let Some(session_id) = str_field(params, "session_id") else {
                return Admission::NotOperation;
            };
            // 纯 observe 订阅不抢占操作槽，交由 handler 返回明确只读错误。
            if self
                .inner
                .ensure_control_allowed(connection_id, session_id)
                .is_err()
            {
                return Admission::NotOperation;
            }
            return self.inner.operations.admit_main_rpc(
                session_id.to_owned(),
                kind,
                &self.inner.shutdown,
            );
        }
        match method {
            <SessionBtw as Method>::NAME => {
                let Some(session_id) = str_field(params, "session_id") else {
                    return Admission::NotOperation;
                };
                let Some(request_id) = u64_field(params, "request_id") else {
                    return Admission::NotOperation;
                };
                self.inner.operations.admit_btw_rpc(
                    session_id.to_owned(),
                    request_id,
                    &self.inner.shutdown,
                )
            }
            <SkillsCompact as Method>::NAME => {
                let session_id = str_field(params, "session_id").map(str::to_owned);
                if let Some(sid) = session_id.as_deref()
                    && self
                        .inner
                        .ensure_control_allowed(connection_id, sid)
                        .is_err()
                {
                    return Admission::NotOperation;
                }
                self.inner
                    .operations
                    .admit_skills_rpc(session_id, &self.inner.shutdown)
            }
            <SessionSteer as Method>::NAME => {
                let Some(session_id) = str_field(params, "session_id") else {
                    return Admission::NotOperation;
                };
                if self
                    .inner
                    .ensure_control_allowed(connection_id, session_id)
                    .is_err()
                {
                    return Admission::NotOperation;
                }
                self.inner.operations.check_steer(session_id)
            }
            _ => Admission::NotOperation,
        }
    }

    async fn initialize(
        &self,
        ctx: RequestContext,
        params: InitializeParams,
    ) -> Result<InitializeResult, RpcError> {
        self.inner
            .capabilities
            .write()
            .insert(ctx.connection_id(), params.capabilities);
        self.inner
            .clients
            .write()
            .insert(ctx.connection_id(), params.client);
        // 登记全局状态与 MCP 扇出并预热启动目录的 MCP；其它目录在新建/打开会话或查询 `mcp/list` 时预热。
        self.inner
            .register_connection_sinks(ctx.connection_id(), ctx.updates());
        self.inner.ensure_browser_fanout();
        let config = self.inner.config();
        // 先定语言再生成 tips 等握手回执，Web 的 `auto` 与浏览器语言保持一致。
        if let Some(locale) = &params.locale {
            crate::i18n::set_client_locale(locale, &config.language);
        }
        let cwd = config.cwd.clone();
        self.inner.warm_mcp(&cwd).await;
        Ok(InitializeResult {
            protocol_version: moc_protocol::PROTOCOL_VERSION.into(),
            server: ServerInfo {
                name: "moc-core".into(),
                version: crate::version().into(),
            },
            capabilities: ServerCapabilities {
                permission_requests: true,
                session_locking: self.inner.sessions.locking_enabled(),
                ask_requests: true,
            },
            tips: crate::tips::tips(),
        })
    }

    async fn client_update_capabilities(
        &self,
        ctx: RequestContext,
        params: ClientUpdateCapabilitiesParams,
    ) -> Result<Empty, RpcError> {
        let conn_id = ctx.connection_id();
        self.inner
            .capabilities
            .write()
            .insert(conn_id, params.capabilities);
        let caps = self
            .inner
            .capability_snapshot_for_connection(conn_id, &ctx.client().frontend);
        let controlled_sessions: Vec<String> = {
            let hubs = self.inner.session_hubs.lock();
            hubs.iter()
                .filter_map(|(sid, hub)| {
                    hub.active_control_connections()
                        .contains(&conn_id)
                        .then(|| sid.clone())
                })
                .collect()
        };
        for sid in controlled_sessions {
            self.inner
                .remember_control_capabilities(&sid, caps.clone())
                .await;
        }
        Ok(Empty {})
    }

    async fn session_attach(
        &self,
        ctx: RequestContext,
        params: SessionAttachParams,
    ) -> Result<SessionAttachResult, RpcError> {
        session_api::session_attach(self, ctx, params, |snapshot, _| Ok(Box::new(snapshot))).await
    }

    async fn session_attach_wire(
        &self,
        ctx: RequestContext,
        params: SessionAttachParams,
    ) -> Result<moc_protocol::service::AttachReply, RpcError> {
        session_api::session_attach(self, ctx, params, history::inline_json)
            .await
            .map(moc_protocol::service::AttachReply::Frozen)
    }

    async fn session_detach(
        &self,
        ctx: RequestContext,
        params: SessionDetachParams,
    ) -> Result<Empty, RpcError> {
        session_api::session_detach(self, ctx, params).await
    }

    async fn session_interaction_reply(
        &self,
        ctx: RequestContext,
        params: SessionInteractionReplyParams,
    ) -> Result<SessionInteractionReplyResult, RpcError> {
        session_api::session_interaction_reply(self, ctx, params).await
    }

    async fn session_cancel(
        &self,
        ctx: RequestContext,
        params: SessionCancelParams,
    ) -> Result<SessionCancelResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        self.inner
            .user_cancelled_sessions
            .write()
            .insert(params.session_id.clone());
        let cancelled = self
            .inner
            .operations
            .cancel_main(&params.session_id, params.operation_id.as_deref());
        if !cancelled {
            self.inner
                .user_cancelled_sessions
                .write()
                .remove(&params.session_id);
        }
        Ok(SessionCancelResult { cancelled })
    }

    async fn session_continuation_hold(
        &self,
        ctx: RequestContext,
        params: SessionContinuationHoldParams,
    ) -> Result<Empty, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let released = self.inner.operations.set_continuation_hold(
            &params.session_id,
            ctx.connection_id(),
            params.held,
        );
        if released {
            let caps = self
                .inner
                .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
            let effective_caps = self
                .inner
                .effective_session_capabilities(&params.session_id, &caps)
                .await;
            control::after_non_prompt_op(&self.inner, &effective_caps, &params.session_id).await;
        }
        Ok(Empty {})
    }

    async fn session_pause(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionPauseParams,
    ) -> Result<moc_protocol::methods::SessionPauseResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Pause)
            .await?;
        let record = self
            .inner
            .sessions
            .get(&params.session_id)
            .await
            .map_err(to_rpc)?;
        self.inner
            .sessions
            .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
            .await
            .map_err(|error| write_lease_error(self, &params.session_id, &record, error))?;
        super::pause::pause_session_tree(
            &self.inner,
            &params.session_id,
            moc_protocol::methods::SuspendReasonKind::UserPaused,
            crate::fusion_view::unified(&ctx.client().frontend),
        )
        .await
        .map_err(to_rpc)
    }

    async fn session_btw_cancel(
        &self,
        _ctx: RequestContext,
        params: BtwCancelParams,
    ) -> Result<BtwCancelResult, RpcError> {
        let cancelled = self.inner.operations.cancel_btw(
            &params.session_id,
            params.operation_id.as_deref(),
            params.request_id,
        );
        Ok(BtwCancelResult { cancelled })
    }

    async fn skills_cancel(
        &self,
        _ctx: RequestContext,
        _params: EmptyParams,
    ) -> Result<SessionCancelResult, RpcError> {
        let cancelled = self.inner.operations.cancel_skills();
        Ok(SessionCancelResult { cancelled })
    }

    async fn config_manage(
        &self,
        ctx: RequestContext,
        params: moc_protocol::ConfigAction,
    ) -> Result<moc_protocol::ConfigReply, RpcError> {
        management::manage(&self.inner, ctx, params)
            .await
            .map_err(to_rpc)
    }

    async fn skills_list(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SkillsListParams,
    ) -> Result<moc_protocol::SkillsListResult, RpcError> {
        super::skills_api::list(self, &ctx, params).await
    }
    async fn skills_compact(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SkillsCompactParams,
    ) -> Result<moc_protocol::SkillsCompactResult, RpcError> {
        if let Some(sid) = params.session_id.as_deref() {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), sid)?;
        }
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self
                .inner
                .operations
                .try_admit_skills_internal(params.session_id.clone(), &self.inner.shutdown)?,
        };
        let cancel = guard.cancel.clone();
        let inner = Arc::clone(&self.inner);
        self.run_operation(cancel, async move {
            crate::skills::compact::run(inner, guard, params)
                .await
                .map_err(to_rpc)
        })
        .await
    }

    async fn web_state(
        &self,
        ctx: RequestContext,
        _params: WebStateGetParams,
    ) -> Result<WebStateDocument, RpcError> {
        management::web_state(&self.inner, &ctx)
            .await
            .map_err(to_rpc)
    }

    async fn web_state_save(
        &self,
        ctx: RequestContext,
        params: WebStateSaveParams,
    ) -> Result<WebStateDocument, RpcError> {
        management::web_state_save(&self.inner, &ctx, params)
            .await
            .map_err(to_rpc)
    }

    async fn session_steer(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SteerParams,
    ) -> Result<moc_protocol::SteerResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Steer)
            .await?;
        management::steer(&self.inner, params).await.map_err(to_rpc)
    }

    async fn session_unsteer(
        &self,
        ctx: RequestContext,
        params: UnsteerParams,
    ) -> Result<UnsteerResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        management::unsteer(&self.inner, params)
            .await
            .map_err(to_rpc)
    }

    async fn agent_spawn(
        &self,
        ctx: RequestContext,
        params: AgentSpawnParams,
    ) -> Result<AgentSpawnResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        crate::agents::spawn(
            Arc::clone(&self.inner),
            caps,
            params.session_id,
            crate::agents::SpawnSpec {
                task: params.task,
                title: params.title,
                profile: crate::agents::SpawnProfile::FixedRole(params.role),
            },
        )
        .await
        .map_err(to_rpc)
    }

    async fn agent_list(
        &self,
        ctx: RequestContext,
        params: AgentListParams,
    ) -> Result<AgentListResult, RpcError> {
        let mut result = crate::agents::list(&self.inner, params.session_id)
            .await
            .map_err(to_rpc)?;
        if crate::fusion_view::unified(&ctx.client().frontend) {
            result.agents.retain(crate::fusion_view::visible_agent);
        }
        Ok(result)
    }

    async fn agent_message(
        &self,
        ctx: RequestContext,
        params: AgentMessageParams,
    ) -> Result<AgentMessageResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        crate::agents::message(
            Arc::clone(&self.inner),
            caps,
            params.session_id,
            params.target,
            params.message,
            params.from_user,
        )
        .await
        .map_err(to_rpc)
    }

    async fn agent_stop(
        &self,
        ctx: RequestContext,
        params: AgentStopParams,
    ) -> Result<AgentStopResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        crate::agents::stop(
            &self.inner,
            params.session_id,
            params.agent_id,
            params.reason,
        )
        .await
        .map_err(to_rpc)
    }

    async fn agent_retry(
        &self,
        ctx: RequestContext,
        params: AgentRetryParams,
    ) -> Result<AgentRetryResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        let agent = crate::agents::retry_agent(
            Arc::clone(&self.inner),
            caps,
            params.session_id,
            params.agent_id,
            false,
        )
        .await
        .map_err(to_rpc)?;
        Ok(AgentRetryResult { agent })
    }

    async fn agent_wait(
        &self,
        ctx: RequestContext,
        params: AgentWaitParams,
    ) -> Result<AgentWaitResult, RpcError> {
        control::check_session_action(&self.inner, &params.session_id, SessionAction::AgentWait)
            .await?;
        crate::agents::wait(
            &self.inner,
            &params.session_id,
            params.agent_ids,
            params.timeout_secs,
            None,
            &ctx.cancel(),
        )
        .await
        .map_err(to_rpc)
    }

    async fn job_list(
        &self,
        ctx: RequestContext,
        params: JobListParams,
    ) -> Result<JobListResult, RpcError> {
        Ok(self
            .inner
            .visible_jobs(
                &params.session_id,
                crate::fusion_view::unified(&ctx.client().frontend),
                params.tail_lines,
            )
            .await)
    }

    async fn job_output(
        &self,
        ctx: RequestContext,
        params: JobOutputParams,
    ) -> Result<JobOutputResult, RpcError> {
        let (jobs, id, source) = self
            .inner
            .job_target(&params.session_id, &ctx.client().frontend, &params.job_id)
            .await;
        let lines = params.tail_lines.unwrap_or(200).min(2000);
        let (mut job, text, _path) = jobs.output(id, lines).map_err(job_error)?;
        if let Some(source) = source {
            crate::fusion_view::jobs::project_job(&source, &mut job);
        }
        Ok(JobOutputResult { job, text })
    }

    async fn job_kill(
        &self,
        ctx: RequestContext,
        params: JobTarget,
    ) -> Result<JobResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let (jobs, id, source) = self
            .inner
            .job_target(&params.session_id, &ctx.client().frontend, &params.job_id)
            .await;
        let mut job = jobs.kill_by_user(id).await.map_err(job_error)?;
        if let Some(source) = source {
            crate::fusion_view::jobs::project_job(&source, &mut job);
        }
        Ok(JobResult { job })
    }

    async fn job_background(
        &self,
        ctx: RequestContext,
        params: JobTarget,
    ) -> Result<JobResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        let (jobs, id, source) = self
            .inner
            .job_target(&params.session_id, &ctx.client().frontend, &params.job_id)
            .await;
        let mut job = jobs.background_by_user(id).await.map_err(job_error)?;
        if let Some(source) = source {
            crate::fusion_view::jobs::project_job(&source, &mut job);
        }
        Ok(JobResult { job })
    }

    async fn config_get(
        &self,
        _ctx: RequestContext,
        _params: ConfigGetParams,
    ) -> Result<ConfigGetResult, RpcError> {
        config_api::config_get(self, _ctx, _params).await
    }
    async fn plugin_list(
        &self,
        _ctx: RequestContext,
        params: PluginListParams,
    ) -> Result<PluginListResult, RpcError> {
        plugin_api::plugin_list(self, _ctx, params).await
    }

    async fn plugin_reload(
        &self,
        _ctx: RequestContext,
        params: PluginReloadParams,
    ) -> Result<PluginReloadResult, RpcError> {
        plugin_api::plugin_reload(self, _ctx, params).await
    }

    async fn plugin_run_command(
        &self,
        ctx: RequestContext,
        params: PluginRunCommandParams,
    ) -> Result<PluginRunCommandResult, RpcError> {
        plugin_api::plugin_run_command(self, ctx, params).await
    }

    async fn mcp_list(
        &self,
        ctx: RequestContext,
        params: McpListParams,
    ) -> Result<McpStatusSnapshot, RpcError> {
        mcp_api::mcp_list(self, ctx, params).await
    }

    async fn mcp_reconnect(
        &self,
        ctx: RequestContext,
        params: McpReconnectParams,
    ) -> Result<McpStatusSnapshot, RpcError> {
        mcp_api::mcp_reconnect(self, ctx, params).await
    }

    async fn resource_complete(
        &self,
        ctx: RequestContext,
        params: ResourceCompleteParams,
    ) -> Result<ResourceCompleteResult, RpcError> {
        resource_api::resource_complete(self, ctx, params).await
    }

    async fn resource_inspect(
        &self,
        ctx: RequestContext,
        params: ResourceInspectParams,
    ) -> Result<ResourceInspectResult, RpcError> {
        resource_api::resource_inspect(self, ctx, params).await
    }

    async fn resource_list(
        &self,
        ctx: RequestContext,
        params: ResourceListParams,
    ) -> Result<ResourceListResult, RpcError> {
        resource_api::resource_list(self, ctx, params).await
    }

    async fn resource_list_batch(
        &self,
        ctx: RequestContext,
        params: ResourceListBatchParams,
    ) -> Result<ResourceListBatchResult, RpcError> {
        resource_api::resource_list_batch(self, ctx, params).await
    }

    async fn resource_read(
        &self,
        ctx: RequestContext,
        params: ResourceReadParams,
    ) -> Result<ResourceReadResult, RpcError> {
        resource_api::resource_read(self, ctx, params).await
    }

    async fn resource_write(
        &self,
        ctx: RequestContext,
        params: ResourceWriteParams,
    ) -> Result<ResourceWriteResult, RpcError> {
        resource_api::resource_write(self, ctx, params).await
    }

    async fn fs_list_dir(
        &self,
        _ctx: RequestContext,
        params: FsListDirParams,
    ) -> Result<FsListDirResult, RpcError> {
        let default_cwd = self.inner.config().cwd.clone();
        tokio::task::spawn_blocking(move || {
            crate::fs::list_dir(
                params.path.as_deref(),
                &default_cwd,
                params.show_hidden,
                params.include_files,
            )
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
        .map_err(|error| invalid_params(error.to_string()))
    }

    async fn fs_list_dirs(
        &self,
        _ctx: RequestContext,
        params: FsListDirsParams,
    ) -> Result<FsListDirsResult, RpcError> {
        if params.paths.len() > moc_protocol::FS_BATCH_MAX_ITEMS {
            return Err(invalid_params(format!(
                "too many paths in batch (max {})",
                moc_protocol::FS_BATCH_MAX_ITEMS
            )));
        }
        if params.paths.is_empty() {
            return Ok(FsListDirsResult { items: Vec::new() });
        }
        let default_cwd = self.inner.config().cwd.clone();
        let items = tokio::task::spawn_blocking(move || {
            params
                .paths
                .into_iter()
                .map(|path| {
                    match crate::fs::list_dir(
                        Some(&path),
                        &default_cwd,
                        params.show_hidden,
                        params.include_files,
                    ) {
                        Ok(result) => FsListDirBatchItem {
                            path,
                            result: Some(result),
                            error: None,
                        },
                        Err(error) => FsListDirBatchItem {
                            path,
                            result: None,
                            error: Some(error.to_string()),
                        },
                    }
                })
                .collect()
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?;
        Ok(FsListDirsResult { items })
    }

    async fn fs_stat(
        &self,
        _ctx: RequestContext,
        params: FsStatParams,
    ) -> Result<FsStatResult, RpcError> {
        if params.paths.len() > moc_protocol::FS_BATCH_MAX_ITEMS {
            return Err(invalid_params(format!(
                "too many paths in batch (max {})",
                moc_protocol::FS_BATCH_MAX_ITEMS
            )));
        }
        if params.paths.is_empty() {
            return Ok(FsStatResult { items: Vec::new() });
        }
        let items = tokio::task::spawn_blocking(move || {
            params
                .paths
                .into_iter()
                .map(|path| match crate::fs::stat_path(&path) {
                    Ok((size, modified_ms)) => FsStatItem {
                        path,
                        size: Some(size),
                        modified_ms,
                        error: None,
                    },
                    Err(error) => FsStatItem {
                        path,
                        size: None,
                        modified_ms: None,
                        error: Some(error.to_string()),
                    },
                })
                .collect()
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?;
        Ok(FsStatResult { items })
    }

    async fn fs_create_dir(
        &self,
        _ctx: RequestContext,
        params: FsCreateDirParams,
    ) -> Result<FsCreateDirResult, RpcError> {
        tokio::task::spawn_blocking(move || crate::fs::create_dir(&params.parent, &params.name))
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))
    }

    async fn fs_read_file(
        &self,
        _ctx: RequestContext,
        params: FsReadFileParams,
    ) -> Result<FsReadFileResult, RpcError> {
        tokio::task::spawn_blocking(move || crate::fs::read_file(&params.path, params.max_bytes))
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map(|read| FsReadFileResult {
                path: read.path.to_string_lossy().into_owned(),
                size: read.size,
                modified_ms: read.modified_ms,
                encoding: if read.binary {
                    FsFileEncoding::Binary
                } else {
                    FsFileEncoding::Utf8
                },
                content: read.content,
                truncated: read.truncated,
            })
            .map_err(|error| invalid_params(error.to_string()))
    }

    async fn fs_write_file(
        &self,
        _ctx: RequestContext,
        params: FsWriteFileParams,
    ) -> Result<FsWriteFileResult, RpcError> {
        tokio::task::spawn_blocking(move || {
            crate::fs::write_file(&params.path, &params.content, params.expected_modified_ms)
        })
        .await
        .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
        .map(|write| FsWriteFileResult {
            path: write.path.to_string_lossy().into_owned(),
            size: write.size,
            modified_ms: write.modified_ms,
        })
        .map_err(|error| match error {
            crate::fs::WriteFileError::Conflict { modified_ms } => {
                RpcError::of(RpcErrorCode::FileConflict).with_data(json!({
                    "modified_ms": modified_ms,
                }))
            }
            other => invalid_params(other.to_string()),
        })
    }

    async fn fs_create_file(
        &self,
        _ctx: RequestContext,
        params: FsCreateFileParams,
    ) -> Result<FsCreateFileResult, RpcError> {
        tokio::task::spawn_blocking(move || crate::fs::create_file(&params.parent, &params.name))
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))
    }

    async fn fs_rename(
        &self,
        _ctx: RequestContext,
        params: FsRenameParams,
    ) -> Result<FsRenameResult, RpcError> {
        tokio::task::spawn_blocking(move || crate::fs::rename(&params.from, &params.to))
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))
    }

    async fn fs_delete(
        &self,
        _ctx: RequestContext,
        params: FsDeleteParams,
    ) -> Result<Empty, RpcError> {
        tokio::task::spawn_blocking(move || crate::fs::delete(&params.path))
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))?;
        Ok(Empty {})
    }

    async fn chart_analyze(
        &self,
        _ctx: RequestContext,
        params: ChartAnalyzeParams,
    ) -> Result<ChartAnalyzeResult, RpcError> {
        resource_api::chart_analyze(_ctx, params).await
    }

    async fn workspace_git_branch(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitBranchParams,
    ) -> Result<WorkspaceGitBranchResult, RpcError> {
        Ok(git::git_branch(&params.cwd).await)
    }

    async fn workspace_git_branches(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitBranchesParams,
    ) -> Result<WorkspaceGitBranchesResult, RpcError> {
        Ok(git::git_branches(&self.inner, &params.cwd).await)
    }

    async fn workspace_git_switch(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitSwitchParams,
    ) -> Result<WorkspaceGitSwitchResult, RpcError> {
        Ok(git::git_switch(&self.inner, params).await)
    }

    async fn session_new(
        &self,
        ctx: RequestContext,
        params: SessionNewParams,
    ) -> Result<SessionInfo, RpcError> {
        session_api::session_new(self, ctx, params).await
    }

    async fn session_list(
        &self,
        _ctx: RequestContext,
        _params: SessionListParams,
    ) -> Result<SessionListResult, RpcError> {
        let listed = self
            .inner
            .sessions
            .list_with_finish_reasons()
            .await
            .map_err(to_rpc)?;
        let mut sessions = Vec::with_capacity(listed.len());
        let mut statuses = self.inner.all_session_statuses();
        let live_ids: std::collections::HashSet<String> = statuses
            .iter()
            .map(|summary| summary.session_id.clone())
            .collect();
        for (mut session, last_finish_reason) in listed {
            session.permission = self.inner.effective_permission(session.permission);
            if !live_ids.contains(&session.id) {
                let last_outcome = last_finish_reason.as_ref().and_then(|reason| {
                    super::events::persisted_outcome_status(reason, Some(session.updated_at_ms))
                });
                let waiting_kind = (session.pending_plans > 0)
                    .then_some(moc_protocol::methods::SessionWaitingKind::Plan);
                if last_outcome.is_some() || waiting_kind.is_some() {
                    statuses.push(moc_protocol::methods::SessionStatusSummary {
                        session_id: session.id.clone(),
                        version: 0,
                        state: moc_protocol::methods::SessionRunState::Idle,
                        active_operation_id: None,
                        active_operation_kind: None,
                        pending_interactions: 0,
                        pending_plans: session.pending_plans,
                        waiting_kind,
                        browser_waiting: false,
                        activity_kind: None,
                        retry_attempt: None,
                        retry_max_attempts: None,
                        last_outcome,
                        swarm: None,
                        title: Some(session.title.clone()),
                        updated_at_ms: Some(session.updated_at_ms),
                    });
                }
            }
            sessions.push(session);
        }
        Ok(SessionListResult { sessions, statuses })
    }

    async fn session_search(
        &self,
        _ctx: RequestContext,
        params: SessionSearchParams,
    ) -> Result<SessionSearchResult, RpcError> {
        let limit = params.limit.unwrap_or(20).clamp(1, 100) as usize;
        let (mut matches, truncated) = self
            .inner
            .sessions
            .search(&params.query, params.cwd.as_deref(), limit)
            .await
            .map_err(to_rpc)?;
        for hit in &mut matches {
            hit.session.permission = self.inner.effective_permission(hit.session.permission);
        }
        Ok(SessionSearchResult { matches, truncated })
    }

    async fn session_load(
        &self,
        ctx: RequestContext,
        params: SessionLoadParams,
    ) -> Result<SessionLoadResult, RpcError> {
        session_api::session_load(self, ctx, params).await
    }

    fn session_history(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionHistoryParams,
    ) -> impl std::future::Future<
        Output = Result<moc_protocol::methods::SessionHistoryResult, RpcError>,
    > + Send {
        history::handle(self, ctx, params)
    }

    async fn session_load_page(
        &self,
        _ctx: RequestContext,
        params: SessionLoadPageParams,
    ) -> Result<SessionLoadPageResult, RpcError> {
        session_api::session_load_page(self, _ctx, params).await
    }
    async fn session_rewind(
        &self,
        ctx: RequestContext,
        params: SessionRewindParams,
    ) -> Result<SessionLoadResult, RpcError> {
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::HistoryRewrite,
        )
        .await?;
        session_api::session_rewind(self, ctx, params).await
    }

    async fn session_reask(
        &self,
        ctx: RequestContext,
        params: SessionReaskParams,
    ) -> Result<SessionLoadResult, RpcError> {
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::HistoryRewrite,
        )
        .await?;
        session_api::session_reask(self, ctx, params).await
    }

    async fn session_redo(
        &self,
        ctx: RequestContext,
        params: SessionRedoParams,
    ) -> Result<SessionLoadResult, RpcError> {
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::HistoryRewrite,
        )
        .await?;
        session_api::session_redo(self, ctx, params).await
    }

    async fn session_unload(
        &self,
        _ctx: RequestContext,
        params: SessionUnloadParams,
    ) -> Result<Empty, RpcError> {
        session_api::session_unload(self, _ctx, params).await
    }

    async fn session_rename(
        &self,
        ctx: RequestContext,
        params: SessionRenameParams,
    ) -> Result<SessionInfo, RpcError> {
        session_api::session_rename(self, ctx, params).await
    }

    async fn session_regenerate_title(
        &self,
        ctx: RequestContext,
        params: SessionRegenerateTitleParams,
    ) -> Result<Empty, RpcError> {
        session_api::session_regenerate_title(self, ctx, params).await
    }

    async fn session_delete(
        &self,
        _ctx: RequestContext,
        params: SessionDeleteParams,
    ) -> Result<Empty, RpcError> {
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Delete)
            .await?;
        session_api::session_delete(self, _ctx, params).await
    }

    async fn session_unlock(
        &self,
        _ctx: RequestContext,
        params: SessionUnlockParams,
    ) -> Result<Empty, RpcError> {
        session_api::session_unlock(self, _ctx, params).await
    }

    async fn session_set_permission(
        &self,
        ctx: RequestContext,
        params: SessionSetPermissionParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::ConfigChange)
            .await?;
        session_config::session_set_permission(self, ctx, params).await
    }

    async fn session_set_engine(
        &self,
        ctx: RequestContext,
        params: SessionSetEngineParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::ConfigChange)
            .await?;
        session_config::session_set_engine(self, ctx, params).await
    }

    async fn session_set_autonomy(
        &self,
        ctx: RequestContext,
        params: SessionSetAutonomyParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::ConfigChange)
            .await?;
        session_config::session_set_autonomy(self, ctx, params).await
    }

    async fn session_set_fast_mode(
        &self,
        ctx: RequestContext,
        params: SessionSetFastModeParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::ConfigChange)
            .await?;
        session_config::session_set_fast_mode(self, ctx, params).await
    }

    async fn session_goal(
        &self,
        ctx: RequestContext,
        params: SessionGoalParams,
    ) -> Result<SessionGoalResult, RpcError> {
        let mutation = match &params.action {
            GoalAction::Show => None,
            GoalAction::Create { .. } => Some(GoalMutation::Create),
            GoalAction::Edit { .. } => Some(GoalMutation::Edit),
            GoalAction::Pause => Some(GoalMutation::Pause),
            GoalAction::Resume => Some(GoalMutation::Resume),
            GoalAction::Unset => Some(GoalMutation::Clear),
        };
        if let Some(mutation) = mutation {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::Goal(mutation),
            )
            .await?;
        }
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        crate::goal::apply_action(&self.inner, &caps, &params.session_id, params.action)
            .await
            .map(|goal| SessionGoalResult { goal })
    }

    async fn session_plan_mode(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionPlanModeParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::PlanMode {
                active: params.active,
            },
        )
        .await?;
        mode::plan_mode(&self.inner, ctx, params).await
    }

    async fn session_set_grill(
        &self,
        ctx: RequestContext,
        params: SessionSetGrillParams,
    ) -> Result<SessionInfo, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::Grill {
                intensity: params.intensity,
            },
        )
        .await?;
        session_config::session_set_grill(self, ctx, params).await
    }

    async fn session_set_model(
        &self,
        ctx: RequestContext,
        params: SessionSetModelParams,
    ) -> Result<SessionSetModelResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::ConfigChange)
            .await?;
        session_config::session_set_model(self, ctx, params).await
    }

    async fn session_plan_approve(
        &self,
        ctx: RequestContext,
        params: SessionPlanApproveParams,
    ) -> Result<SessionPlanApproveResult, RpcError> {
        control::check_session_action(&self.inner, &params.session_id, SessionAction::PlanApprove)
            .await?;
        session_api::session_plan_approve(self, ctx, params).await
    }

    async fn session_plan_revise(
        &self,
        ctx: RequestContext,
        params: SessionPlanReviseParams,
    ) -> Result<SessionPlanReviseResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::PlanRevise)
            .await?;
        mode::revise_plan(&self.inner, ctx, params).await
    }

    async fn session_plan_diff(
        &self,
        _ctx: RequestContext,
        params: SessionPlanDiffParams,
    ) -> Result<SessionPlanDiffResult, RpcError> {
        mode::plan_diff(&self.inner, params).await
    }

    async fn session_compact(
        &self,
        ctx: RequestContext,
        params: SessionCompactParams,
    ) -> Result<CompactResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Compact)
            .await?;
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_main_internal(
                params.session_id.clone(),
                OperationKind::Compact,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.inner
            .remember_control_capabilities(&params.session_id, caps.clone())
            .await;
        let hub = self.inner.session_hub(&params.session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        let cancel = guard.cancel.clone();
        let core_cloned = self.clone();
        self.run_operation(cancel, async move {
            let inner = Arc::clone(&core_cloned.inner);
            let session_id = params.session_id.clone();
            let (result, should_continue) = {
                let _guard = guard;
                let record = inner.sessions.get(&session_id).await.map_err(to_rpc)?;
                let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
                inner
                    .sessions
                    .ensure_write_lease(&session_id, &record, &op.capabilities.frontend)
                    .await
                    .map_err(|error| {
                        write_lease_error(&core_cloned, &session_id, &record, error)
                    })?;
                let (cwd, noop) = {
                    let state = record.state.lock().await;
                    let noop = state.summary.is_none()
                        && !state
                            .transcript
                            .iter()
                            .skip(state.context_start)
                            .any(|entry| entry.context_message().is_some());
                    (state.session.cwd.clone(), noop)
                };
                let requested_model = params
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                if let Some(selector) = requested_model {
                    let config = inner
                        .project_config(std::path::Path::new(&cwd))
                        .map_err(to_rpc)?;
                    compact::resolve_compaction_model(&config, selector).map_err(to_rpc)?;
                }
                if noop {
                    (
                        Ok(CompactResult {
                            entry_id: None,
                            duration_ms: None,
                            method: "noop".into(),
                            model: None,
                            tokens_before: 0,
                            tokens_after: 0,
                            full: false,
                            summary_chars: 0,
                            stages: Vec::new(),
                        }),
                        true,
                    )
                } else {
                    op.emit(SessionUpdate::OperationStarted {
                        operation_id: op.operation_id.clone(),
                        kind: OperationKind::Compact,
                        prompt_id: None,
                        started_at_ms: now_ms(),
                    });
                    let result = compact::manual(
                        &inner,
                        &op,
                        &session_id,
                        None,
                        requested_model,
                        None,
                    )
                    .await
                    .map_err(to_rpc);
                    let (phase, error) = match &result {
                        Ok(_) => (OperationPhase::Completed, None),
                        Err(err) if op.cancel.is_cancelled() => {
                            (OperationPhase::Cancelled, Some(err.message.clone()))
                        }
                        Err(err) => (OperationPhase::Failed, Some(err.message.clone())),
                    };
                    op.emit(SessionUpdate::OperationFinished {
                        outcome: OperationOutcomeSummary {
                            operation_id: op.operation_id.clone(),
                            kind: OperationKind::Compact,
                            phase,
                            prompt_id: None,
                            finish_reason: None,
                            error,
                            finished_at_ms: now_ms(),
                        },
                    });
                    let should_continue = result.is_ok() && !op.cancel.is_cancelled();
                    (result, should_continue)
                }
            };
            if should_continue {
                let effective_caps = inner
                    .effective_session_capabilities(&session_id, &op.capabilities)
                    .await;
                control::after_non_prompt_op(&inner, &effective_caps, &session_id).await;
            }
            result
        })
        .await
    }

    fn session_tools(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionToolsParams,
    ) -> impl std::future::Future<Output = Result<Vec<moc_llm::ToolDef>, RpcError>> + Send {
        context::tools(&self.inner, ctx, params)
    }

    fn session_context(
        &self,
        ctx: RequestContext,
        params: SessionContextParams,
    ) -> impl std::future::Future<Output = Result<ContextUsageResult, RpcError>> + Send {
        context::usage(&self.inner, ctx, params)
    }

    fn session_context_content(
        &self,
        ctx: RequestContext,
        params: SessionContextContentParams,
    ) -> impl std::future::Future<Output = Result<ContextContentResult, RpcError>> + Send {
        context::content(&self.inner, ctx, params)
    }
    fn session_context_read(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionContextReadParams,
    ) -> impl std::future::Future<
        Output = Result<moc_protocol::methods::ContextReadResult, RpcError>,
    > + Send {
        context::read(&self.inner, ctx, params)
    }
    fn session_context_close(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionContextCloseParams,
    ) -> impl std::future::Future<Output = Result<Empty, RpcError>> + Send {
        context::close(&self.inner, ctx, params)
    }
    async fn session_usage(
        &self,
        _ctx: RequestContext,
        params: SessionUsageParams,
    ) -> Result<SessionUsageResult, RpcError> {
        usage::session_usage(self, _ctx, params).await
    }

    async fn session_debug_info(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionDebugInfoParams,
    ) -> Result<moc_protocol::SessionDebugInfoResult, RpcError> {
        debug_info::report(&self.inner, &params.session_id).await
    }

    async fn session_export(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionExportParams,
    ) -> Result<moc_protocol::SessionExportResult, RpcError> {
        export::run(&self.inner, params).await
    }

    async fn session_inspect(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionInspectParams,
    ) -> Result<moc_protocol::SessionInspectResult, RpcError> {
        inspect::report(&self.inner, &params.session_id).await
    }

    async fn session_bash(
        &self,
        ctx: RequestContext,
        params: moc_protocol::BashParams,
    ) -> Result<moc_protocol::BashResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Bash).await?;
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_main_internal(
                params.session_id.clone(),
                OperationKind::Bash,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.inner
            .remember_control_capabilities(&params.session_id, caps.clone())
            .await;
        let hub = self.inner.session_hub(&params.session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        let cancel = guard.cancel.clone();
        self.run_operation(
            cancel,
            bash::run(Arc::clone(&self.inner), op, guard, params),
        )
        .await
    }

    async fn session_btw(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::BtwParams,
    ) -> Result<moc_protocol::methods::BtwResult, RpcError> {
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_btw_internal(
                params.session_id.clone(),
                params.request_id,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        let hub = self.inner.session_hub(&params.session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        let cancel = guard.cancel.clone();
        self.run_operation(cancel, btw::run(Arc::clone(&self.inner), op, guard, params))
            .await
    }

    async fn swarm_start(
        &self,
        ctx: RequestContext,
        params: SwarmStartParams,
    ) -> Result<PromptResult, RpcError> {
        crate::swarm::controller(&self.inner, &ctx, &params.session_id)?;
        if params.input.is_empty() || params.input.iter().all(|part| matches!(part, moc_protocol::methods::InputPart::Text { text } if text.trim().is_empty())) {
            return Err(invalid_params("Use swarm/view to open the board without starting a task."));
        }
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_main_internal(
                params.session_id.clone(),
                OperationKind::Prompt,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.inner
            .remember_control_capabilities(&params.session_id, caps.clone())
            .await;
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            self.inner.session_hub(&params.session_id),
        );
        let prompt = moc_protocol::methods::PromptParams {
            session_id: params.session_id,
            input: params.input,
            mode: None,
            enter_plan: false,
            grill: None,
            max_turns: None,
            agent_message: None,
            goal_round: None,
        };
        self.run_operation(
            guard.cancel.clone(),
            prompt::run_prompt_entry(
                self.inner.clone(),
                op,
                guard,
                prompt,
                prompt::PromptRun::Swarm,
            ),
        )
        .await
    }

    async fn swarm_view(
        &self,
        ctx: RequestContext,
        params: SwarmViewParams,
    ) -> Result<SwarmViewResult, RpcError> {
        crate::swarm::view(&self.inner, &ctx, &params.session_id).await
    }

    async fn swarm_messages(
        &self,
        ctx: RequestContext,
        params: SwarmMessagesParams,
    ) -> Result<SwarmMessagesResult, RpcError> {
        crate::swarm::messages(&self.inner, &ctx, params).await
    }

    async fn swarm_control(
        &self,
        ctx: RequestContext,
        params: SwarmControlParams,
    ) -> Result<SwarmViewResult, RpcError> {
        crate::swarm::control(&self.inner, &ctx, params).await
    }
    async fn session_prompt(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::PromptParams,
    ) -> Result<PromptResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(
            &self.inner,
            &params.session_id,
            SessionAction::Prompt {
                enter_plan: params.enter_plan,
                ask: params.mode.is_some(),
            },
        )
        .await?;
        if let Some(intensity) = params.grill {
            if intensity.is_active() && params.mode.is_some() {
                return Err(control::ControlConflict::PromptModeConflict.into_rpc());
            }
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::Grill { intensity },
            )
            .await?;
        }
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_main_internal(
                params.session_id.clone(),
                OperationKind::Prompt,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.inner
            .remember_control_capabilities(&params.session_id, caps.clone())
            .await;
        let hub = self.inner.session_hub(&params.session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        let cancel = guard.cancel.clone();
        self.run_operation(
            cancel,
            prompt::run_prompt(Arc::clone(&self.inner), op, guard, params),
        )
        .await
    }

    async fn session_retry(
        &self,
        ctx: RequestContext,
        params: SessionRetryParams,
    ) -> Result<PromptResult, RpcError> {
        self.inner
            .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
        control::check_session_action(&self.inner, &params.session_id, SessionAction::Retry)
            .await?;
        let guard = match ctx.take_admitted() {
            Some(admitted) => OperationGuard::from_admitted(admitted),
            None => self.inner.operations.try_admit_main_internal(
                params.session_id.clone(),
                OperationKind::Retry,
                &self.inner.shutdown,
            )?,
        };
        let caps = self
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        self.inner
            .remember_control_capabilities(&params.session_id, caps.clone())
            .await;
        let hub = self.inner.session_hub(&params.session_id);
        let op = OperationContext::new(
            guard.operation_id.clone(),
            params.session_id.clone(),
            guard.cancel.clone(),
            caps,
            hub,
        );
        let cancel = guard.cancel.clone();
        self.run_operation(
            cancel,
            prompt::run_retry(Arc::clone(&self.inner), op, guard, params),
        )
        .await
    }

    async fn browser_probe(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserProbeParams,
    ) -> Result<moc_protocol::BrowserProbeResult, RpcError> {
        browser_api::probe(params).await
    }

    async fn browser_test(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserTestParams,
    ) -> Result<moc_protocol::BrowserTestResult, RpcError> {
        browser_api::test(params).await
    }

    async fn browser_reset_profile(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserResetProfileParams,
    ) -> Result<moc_protocol::BrowserResetProfileResult, RpcError> {
        browser_api::reset_profile(&self.inner, params).await
    }

    async fn browser_control(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserControlParams,
    ) -> Result<moc_protocol::BrowserControlResult, RpcError> {
        browser_api::control(&self.inner, params).await
    }
}
