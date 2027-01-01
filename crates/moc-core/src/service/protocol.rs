//! JSON-RPC 协议适配器：保持单一 trait 实现，业务操作委派给各领域模块。

use super::control::{self, GoalMutation, SessionAction};
use super::errors::{invalid_params, job_error, to_rpc, write_lease_error};
use super::operation::{OperationAdmission, OperationGuard};
use super::{
    Core, bash, browser_api, btw, config_api, context, debug_info, export, git, history, inspect,
    management, mcp_api, mode, plugin_api, prompt, resource_api, session_api, session_config,
    usage, worktree_api,
};
use crate::compact;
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
    PluginListParams, PluginListResult, PluginReloadParams, PluginReloadResult, PluginRunCommand,
    PluginRunCommandParams, PluginRunCommandResult, PromptResult, ResourceCompleteParams,
    ResourceCompleteResult, ResourceInspectParams, ResourceInspectResult, ResourceListBatchParams,
    ResourceListBatchResult, ResourceListParams, ResourceListResult, ResourceReadParams,
    ResourceReadResult, ResourceWriteParams, ResourceWriteResult, ServerCapabilities, ServerInfo,
    SessionAttachParams, SessionAttachResult, SessionBash, SessionBtw, SessionCancelParams,
    SessionCancelResult, SessionCompact, SessionCompactParams, SessionContextContentParams,
    SessionContextParams, SessionContinuationHoldParams, SessionDeleteParams, SessionDetachParams,
    SessionDismissDegradationParams, SessionDismissDegradationResult, SessionForkParams,
    SessionForkResult, SessionGoalParams, SessionGoalResult, SessionInfo,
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
    SessionUsageParams, SessionUsageResult, SkillsCompact, SwarmControlParams, SwarmMessagesParams,
    SwarmMessagesResult, SwarmStart, SwarmStartParams, SwarmViewParams, SwarmViewResult,
    UnsteerParams, UnsteerResult, WebSessionMetaDocument, WebSessionMetaGetParams,
    WebSessionMetaPatchParams, WebStateDocument, WebStateGetParams, WebStateSaveParams,
    WorkspaceGitBranchParams, WorkspaceGitBranchResult, WorkspaceGitBranchesParams,
    WorkspaceGitBranchesResult, WorkspaceGitSwitchParams, WorkspaceGitSwitchResult,
    WorkspaceWorktreeCleanParams, WorkspaceWorktreeCleanResult, WorkspaceWorktreeGcParams,
    WorkspaceWorktreeGcResult, WorkspaceWorktreeListParams, WorkspaceWorktreeListResult,
    WorkspaceWorktreeOpenParams, WorkspaceWorktreeOpenResult, WorkspaceWorktreePrepareActionParams,
    WorkspaceWorktreePrepareActionResult, WorkspaceWorktreeRecreateParams,
    WorkspaceWorktreeRecreateResult, WorkspaceWorktreeRemoveParams, WorkspaceWorktreeRemoveResult,
};
use moc_protocol::{
    Admission, AgentService, Method, RequestContext, RpcError, RpcErrorCode, ServiceFuture,
};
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
    fn scope_request(
        &self,
        _method: &str,
        session: Option<&Value>,
        task: ServiceFuture<'static, ()>,
    ) -> ServiceFuture<'static, ()> {
        if self.frontend.is_none() {
            return task;
        }
        Box::pin(moc_shared::environment::run(
            self.request_environment(session.and_then(Value::as_str)),
            task,
        ))
    }
    fn alloc_connection_id(&self) -> Option<u64> {
        Some(self.inner.next_connection.fetch_add(1, Ordering::Relaxed))
    }

    fn on_connection_closed(&self, connection_id: u64) {
        let released = self.inner.on_connection_closed(connection_id);
        if released.is_empty() || self.inner.shutdown.is_cancelled() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        moc_shared::task::spawn(async move {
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
        if self
            .frontend
            .as_ref()
            .is_some_and(|reg| !reg.active.load(Ordering::Acquire))
        {
            return Admission::Busy;
        }
        let worker = str_field(params, "session_id")
            .is_some_and(|id| id.starts_with(crate::ids::BOOST_PREFIX));
        if worker
            || str_field(params, "session_id")
                .is_some_and(|id| id.starts_with(crate::ids::REVIEW_PREFIX))
        {
            // 审查者允许前端跟随事件和翻阅历史，控制权始终归父操作。
            return match method {
                <moc_protocol::SessionInteractionReply as Method>::NAME if worker => {
                    Admission::NotOperation
                }
                <moc_protocol::SessionAttach as Method>::NAME
                    if str_field(params, "mode") == Some("observe") =>
                {
                    Admission::NotOperation
                }
                <moc_protocol::SessionLoad as Method>::NAME
                    if params
                        .and_then(|v| v.get("read_only"))
                        .and_then(Value::as_bool)
                        == Some(true) =>
                {
                    Admission::NotOperation
                }
                <moc_protocol::SessionDetach as Method>::NAME
                | <moc_protocol::SessionLoadPage as Method>::NAME
                | <moc_protocol::SessionHistory as Method>::NAME
                | <moc_protocol::SessionUsage as Method>::NAME => Admission::NotOperation,
                _ => Admission::Busy,
            };
        }
        if self.inner.shutdown.is_cancelled() {
            return Admission::NotOperation;
        }
        let is_main_op = matches!(
            method,
            <SessionPrompt as Method>::NAME
                | <SwarmStart as Method>::NAME
                | <moc_protocol::BoostStart as Method>::NAME
                | <moc_protocol::TurboStart as Method>::NAME
                | <moc_protocol::BoostAbandon as Method>::NAME
                | <SessionRetry as Method>::NAME
                | <SessionBash as Method>::NAME
                | <SessionCompact as Method>::NAME
                | <moc_protocol::SessionShakeMedia as Method>::NAME
                | <SessionReask as Method>::NAME
                | <SessionPlanApprove as Method>::NAME
                | <PluginRunCommand as Method>::NAME
        );
        if is_main_op {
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
            if self.frontend.is_some()
                && self
                    .inner
                    .sessions
                    .get_loaded(session_id)
                    .is_none_or(|record| record.environment.read().is_none())
            {
                return Admission::Rejected(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    "请先执行 /session env，使用本端启动环境".to_owned(),
                ));
            }
            return self
                .inner
                .operations
                .admit_main_rpc(session_id.to_owned(), &self.inner.shutdown);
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

    fn initialize(
        &self,
        ctx: RequestContext,
        params: InitializeParams,
    ) -> ServiceFuture<'_, Result<InitializeResult, RpcError>> {
        Box::pin(async move {
            let mut params = params;
            if let Some(reg) = &self.frontend {
                params.client.frontend = reg.kind.to_owned();
            }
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
                    session_queue: self.inner.sessions.locking_enabled(),
                },
                tips: crate::tips::tips(),
                startup_tip: crate::tips::startup(params.request_startup_tip, &config).await,
            })
        })
    }

    fn client_update_capabilities(
        &self,
        ctx: RequestContext,
        params: ClientUpdateCapabilitiesParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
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
                    .filter(|(_, hub)| hub.active_control_connections().contains(&conn_id))
                    .map(|(sid, _)| sid.clone())
                    .collect()
            };
            for sid in controlled_sessions {
                self.inner
                    .remember_control_capabilities(&sid, caps.clone())
                    .await;
            }
            Ok(Empty {})
        })
    }

    fn session_attach(
        &self,
        ctx: RequestContext,
        params: SessionAttachParams,
    ) -> ServiceFuture<'_, Result<SessionAttachResult, RpcError>> {
        Box::pin(async move {
            session_api::session_attach(self, ctx, params, |snapshot, _| Ok(Box::new(snapshot)))
                .await
        })
    }

    fn session_attach_wire(
        &self,
        ctx: RequestContext,
        params: SessionAttachParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::service::AttachReply, RpcError>> {
        Box::pin(async move {
            session_api::session_attach(self, ctx, params, history::inline_json)
                .await
                .map(moc_protocol::service::AttachReply::Frozen)
        })
    }

    fn session_detach(
        &self,
        ctx: RequestContext,
        params: SessionDetachParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move { session_api::session_detach(self, ctx, params).await })
    }

    fn session_interaction_reply(
        &self,
        ctx: RequestContext,
        params: SessionInteractionReplyParams,
    ) -> ServiceFuture<'_, Result<SessionInteractionReplyResult, RpcError>> {
        Box::pin(async move { session_api::session_interaction_reply(self, ctx, params).await })
    }

    fn session_cancel(
        &self,
        ctx: RequestContext,
        params: SessionCancelParams,
    ) -> ServiceFuture<'_, Result<SessionCancelResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn session_queue(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SessionQueueParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionQueueResult, RpcError>> {
        Box::pin(super::queue::handle(self.inner.clone(), ctx, params))
    }

    fn session_continuation_hold(
        &self,
        ctx: RequestContext,
        params: SessionContinuationHoldParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            let released = self.inner.operations.set_continuation_hold(
                &params.session_id,
                ctx.connection_id(),
                params.held,
            );
            if released {
                let caps = self.inner.capability_snapshot_for_connection(
                    ctx.connection_id(),
                    &ctx.client().frontend,
                );
                let effective_caps = self
                    .inner
                    .effective_session_capabilities(&params.session_id, &caps)
                    .await;
                control::after_non_prompt_op(&self.inner, &effective_caps, &params.session_id)
                    .await;
            }
            Ok(Empty {})
        })
    }

    fn session_pause(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionPauseParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionPauseResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn session_btw_cancel(
        &self,
        _ctx: RequestContext,
        params: BtwCancelParams,
    ) -> ServiceFuture<'_, Result<BtwCancelResult, RpcError>> {
        Box::pin(async move {
            let cancelled = self.inner.operations.cancel_btw(
                &params.session_id,
                params.operation_id.as_deref(),
                params.request_id,
            );
            Ok(BtwCancelResult { cancelled })
        })
    }

    fn skills_cancel(
        &self,
        _ctx: RequestContext,
        _params: EmptyParams,
    ) -> ServiceFuture<'_, Result<SessionCancelResult, RpcError>> {
        Box::pin(async move {
            let cancelled = self.inner.operations.cancel_skills();
            Ok(SessionCancelResult { cancelled })
        })
    }

    fn config_manage(
        &self,
        ctx: RequestContext,
        params: moc_protocol::ConfigAction,
    ) -> ServiceFuture<'_, Result<moc_protocol::ConfigReply, RpcError>> {
        Box::pin(async move {
            management::manage(&self.inner, ctx, params)
                .await
                .map_err(to_rpc)
        })
    }

    fn skills_list(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SkillsListParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SkillsListResult, RpcError>> {
        Box::pin(async move { super::skills_api::list(self, &ctx, params).await })
    }
    fn skills_compact(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SkillsCompactParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SkillsCompactResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn web_state(
        &self,
        ctx: RequestContext,
        _params: WebStateGetParams,
    ) -> ServiceFuture<'_, Result<WebStateDocument, RpcError>> {
        Box::pin(async move {
            management::web_state(&self.inner, &ctx)
                .await
                .map_err(to_rpc)
        })
    }

    fn web_state_save(
        &self,
        ctx: RequestContext,
        params: WebStateSaveParams,
    ) -> ServiceFuture<'_, Result<WebStateDocument, RpcError>> {
        Box::pin(async move {
            management::web_state_save(&self.inner, &ctx, params)
                .await
                .map_err(to_rpc)
        })
    }

    fn web_session_meta(
        &self,
        ctx: RequestContext,
        _params: WebSessionMetaGetParams,
    ) -> ServiceFuture<'_, Result<WebSessionMetaDocument, RpcError>> {
        Box::pin(async move {
            management::web_session_meta(&self.inner, &ctx)
                .await
                .map_err(to_rpc)
        })
    }

    fn web_session_meta_patch(
        &self,
        ctx: RequestContext,
        params: WebSessionMetaPatchParams,
    ) -> ServiceFuture<'_, Result<WebSessionMetaDocument, RpcError>> {
        Box::pin(async move {
            management::web_session_meta_patch(&self.inner, &ctx, params)
                .await
                .map_err(to_rpc)
        })
    }

    fn session_steer(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SteerParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SteerResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(&self.inner, &params.session_id, SessionAction::Steer)
                .await?;
            management::steer(&self.inner, params).await.map_err(to_rpc)
        })
    }

    fn session_unsteer(
        &self,
        ctx: RequestContext,
        params: UnsteerParams,
    ) -> ServiceFuture<'_, Result<UnsteerResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            management::unsteer(&self.inner, params)
                .await
                .map_err(to_rpc)
        })
    }

    fn agent_spawn(
        &self,
        ctx: RequestContext,
        params: AgentSpawnParams,
    ) -> ServiceFuture<'_, Result<AgentSpawnResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn agent_list(
        &self,
        ctx: RequestContext,
        params: AgentListParams,
    ) -> ServiceFuture<'_, Result<AgentListResult, RpcError>> {
        Box::pin(async move {
            let mut result = crate::agents::list(&self.inner, params.session_id)
                .await
                .map_err(to_rpc)?;
            if crate::fusion_view::unified(&ctx.client().frontend) {
                result.agents.retain(crate::fusion_view::visible_agent);
            }
            Ok(result)
        })
    }

    fn agent_message(
        &self,
        ctx: RequestContext,
        params: AgentMessageParams,
    ) -> ServiceFuture<'_, Result<AgentMessageResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn agent_stop(
        &self,
        ctx: RequestContext,
        params: AgentStopParams,
    ) -> ServiceFuture<'_, Result<AgentStopResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn agent_retry(
        &self,
        ctx: RequestContext,
        params: AgentRetryParams,
    ) -> ServiceFuture<'_, Result<AgentRetryResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn agent_wait(
        &self,
        ctx: RequestContext,
        params: AgentWaitParams,
    ) -> ServiceFuture<'_, Result<AgentWaitResult, RpcError>> {
        Box::pin(async move {
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::AgentWait,
            )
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
        })
    }

    fn job_list(
        &self,
        ctx: RequestContext,
        params: JobListParams,
    ) -> ServiceFuture<'_, Result<JobListResult, RpcError>> {
        Box::pin(async move {
            Ok(self
                .inner
                .visible_jobs(
                    &params.session_id,
                    crate::fusion_view::unified(&ctx.client().frontend),
                    params.tail_lines,
                )
                .await)
        })
    }

    fn job_output(
        &self,
        ctx: RequestContext,
        params: JobOutputParams,
    ) -> ServiceFuture<'_, Result<JobOutputResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn job_kill(
        &self,
        ctx: RequestContext,
        params: JobTarget,
    ) -> ServiceFuture<'_, Result<JobResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn job_background(
        &self,
        ctx: RequestContext,
        params: JobTarget,
    ) -> ServiceFuture<'_, Result<JobResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn config_get(
        &self,
        _ctx: RequestContext,
        _params: ConfigGetParams,
    ) -> ServiceFuture<'_, Result<ConfigGetResult, RpcError>> {
        Box::pin(async move { config_api::config_get(self, _ctx, _params).await })
    }
    #[cfg(windows)]
    fn shell_check(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::ShellCheckParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::ShellCheckResult, RpcError>> {
        let config = self.inner.config();
        let support = self.inner.sandbox_support.clone();
        Box::pin(async move {
            let report = moc_shared::task::spawn_blocking(move || {
                crate::sandbox::windows::shell_check::check(&config, &support, params)
            })
            .await
            .map_err(|_| RpcError::of(moc_protocol::RpcErrorCode::InternalError))?;
            Ok(moc_protocol::ShellCheckResult { report })
        })
    }
    fn plugin_list(
        &self,
        _ctx: RequestContext,
        params: PluginListParams,
    ) -> ServiceFuture<'_, Result<PluginListResult, RpcError>> {
        Box::pin(async move { plugin_api::plugin_list(self, _ctx, params).await })
    }

    fn plugin_reload(
        &self,
        _ctx: RequestContext,
        params: PluginReloadParams,
    ) -> ServiceFuture<'_, Result<PluginReloadResult, RpcError>> {
        Box::pin(async move { plugin_api::plugin_reload(self, _ctx, params).await })
    }

    fn plugin_run_command(
        &self,
        ctx: RequestContext,
        params: PluginRunCommandParams,
    ) -> ServiceFuture<'_, Result<PluginRunCommandResult, RpcError>> {
        Box::pin(async move { plugin_api::plugin_run_command(self, ctx, params).await })
    }

    fn mcp_list(
        &self,
        ctx: RequestContext,
        params: McpListParams,
    ) -> ServiceFuture<'_, Result<McpStatusSnapshot, RpcError>> {
        Box::pin(async move { mcp_api::mcp_list(self, ctx, params).await })
    }

    fn mcp_reconnect(
        &self,
        ctx: RequestContext,
        params: McpReconnectParams,
    ) -> ServiceFuture<'_, Result<McpStatusSnapshot, RpcError>> {
        Box::pin(async move { mcp_api::mcp_reconnect(self, ctx, params).await })
    }

    fn resource_complete(
        &self,
        ctx: RequestContext,
        params: ResourceCompleteParams,
    ) -> ServiceFuture<'_, Result<ResourceCompleteResult, RpcError>> {
        Box::pin(async move { resource_api::resource_complete(self, ctx, params).await })
    }

    fn resource_inspect(
        &self,
        ctx: RequestContext,
        params: ResourceInspectParams,
    ) -> ServiceFuture<'_, Result<ResourceInspectResult, RpcError>> {
        Box::pin(async move { resource_api::resource_inspect(self, ctx, params).await })
    }

    fn resource_list(
        &self,
        ctx: RequestContext,
        params: ResourceListParams,
    ) -> ServiceFuture<'_, Result<ResourceListResult, RpcError>> {
        Box::pin(async move { resource_api::resource_list(self, ctx, params).await })
    }

    fn resource_list_batch(
        &self,
        ctx: RequestContext,
        params: ResourceListBatchParams,
    ) -> ServiceFuture<'_, Result<ResourceListBatchResult, RpcError>> {
        Box::pin(async move { resource_api::resource_list_batch(self, ctx, params).await })
    }

    fn resource_read(
        &self,
        ctx: RequestContext,
        params: ResourceReadParams,
    ) -> ServiceFuture<'_, Result<ResourceReadResult, RpcError>> {
        Box::pin(async move { resource_api::resource_read(self, ctx, params).await })
    }

    fn resource_write(
        &self,
        ctx: RequestContext,
        params: ResourceWriteParams,
    ) -> ServiceFuture<'_, Result<ResourceWriteResult, RpcError>> {
        Box::pin(async move { resource_api::resource_write(self, ctx, params).await })
    }

    fn fs_list_dir(
        &self,
        _ctx: RequestContext,
        params: FsListDirParams,
    ) -> ServiceFuture<'_, Result<FsListDirResult, RpcError>> {
        Box::pin(async move {
            let default_cwd = self.inner.config().cwd.clone();
            moc_shared::task::spawn_blocking(move || {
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
        })
    }

    fn fs_list_dirs(
        &self,
        _ctx: RequestContext,
        params: FsListDirsParams,
    ) -> ServiceFuture<'_, Result<FsListDirsResult, RpcError>> {
        Box::pin(async move {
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
            let items = moc_shared::task::spawn_blocking(move || {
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
            .map_err(|error| {
                RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
            })?;
            Ok(FsListDirsResult { items })
        })
    }

    fn fs_stat(
        &self,
        _ctx: RequestContext,
        params: FsStatParams,
    ) -> ServiceFuture<'_, Result<FsStatResult, RpcError>> {
        Box::pin(async move {
            if params.paths.len() > moc_protocol::FS_BATCH_MAX_ITEMS {
                return Err(invalid_params(format!(
                    "too many paths in batch (max {})",
                    moc_protocol::FS_BATCH_MAX_ITEMS
                )));
            }
            if params.paths.is_empty() {
                return Ok(FsStatResult { items: Vec::new() });
            }
            let items = moc_shared::task::spawn_blocking(move || {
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
            .map_err(|error| {
                RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
            })?;
            Ok(FsStatResult { items })
        })
    }

    fn fs_create_dir(
        &self,
        _ctx: RequestContext,
        params: FsCreateDirParams,
    ) -> ServiceFuture<'_, Result<FsCreateDirResult, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || {
                crate::fs::create_dir(&params.parent, &params.name)
            })
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))
        })
    }

    fn fs_read_file(
        &self,
        _ctx: RequestContext,
        params: FsReadFileParams,
    ) -> ServiceFuture<'_, Result<FsReadFileResult, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || {
                crate::fs::read_file(&params.path, params.max_bytes)
            })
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
        })
    }

    fn fs_write_file(
        &self,
        _ctx: RequestContext,
        params: FsWriteFileParams,
    ) -> ServiceFuture<'_, Result<FsWriteFileResult, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || {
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
        })
    }

    fn fs_create_file(
        &self,
        _ctx: RequestContext,
        params: FsCreateFileParams,
    ) -> ServiceFuture<'_, Result<FsCreateFileResult, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || {
                crate::fs::create_file(&params.parent, &params.name)
            })
            .await
            .map_err(|error| RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()))?
            .map_err(|error| invalid_params(error.to_string()))
        })
    }

    fn fs_rename(
        &self,
        _ctx: RequestContext,
        params: FsRenameParams,
    ) -> ServiceFuture<'_, Result<FsRenameResult, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || crate::fs::rename(&params.from, &params.to))
                .await
                .map_err(|error| {
                    RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
                })?
                .map_err(|error| invalid_params(error.to_string()))
        })
    }

    fn fs_delete(
        &self,
        _ctx: RequestContext,
        params: FsDeleteParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            moc_shared::task::spawn_blocking(move || crate::fs::delete(&params.path))
                .await
                .map_err(|error| {
                    RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
                })?
                .map_err(|error| invalid_params(error.to_string()))?;
            Ok(Empty {})
        })
    }

    fn chart_analyze(
        &self,
        _ctx: RequestContext,
        params: ChartAnalyzeParams,
    ) -> ServiceFuture<'_, Result<ChartAnalyzeResult, RpcError>> {
        Box::pin(async move { resource_api::chart_analyze(_ctx, params).await })
    }

    fn workspace_git_branch(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitBranchParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitBranchResult, RpcError>> {
        Box::pin(async move { Ok(git::git_branch(&params.cwd).await) })
    }

    fn workspace_git_branches(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitBranchesParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitBranchesResult, RpcError>> {
        Box::pin(async move { Ok(git::git_branches(&self.inner, &params.cwd).await) })
    }

    fn workspace_git_switch(
        &self,
        _ctx: RequestContext,
        params: WorkspaceGitSwitchParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitSwitchResult, RpcError>> {
        Box::pin(async move { Ok(git::git_switch(&self.inner, params).await) })
    }

    fn workspace_worktree_list(
        &self,
        _ctx: RequestContext,
        params: WorkspaceWorktreeListParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeListResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_list(self, params).await })
    }

    fn workspace_worktree_open(
        &self,
        ctx: RequestContext,
        params: WorkspaceWorktreeOpenParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeOpenResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_open(self, ctx, params).await })
    }

    fn workspace_worktree_prepare_action(
        &self,
        ctx: RequestContext,
        params: WorkspaceWorktreePrepareActionParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreePrepareActionResult, RpcError>> {
        Box::pin(
            async move { worktree_api::workspace_worktree_prepare_action(self, ctx, params).await },
        )
    }

    fn workspace_worktree_clean(
        &self,
        ctx: RequestContext,
        params: WorkspaceWorktreeCleanParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeCleanResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_clean(self, ctx, params).await })
    }

    fn workspace_worktree_recreate(
        &self,
        ctx: RequestContext,
        params: WorkspaceWorktreeRecreateParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeRecreateResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_recreate(self, ctx, params).await })
    }

    fn workspace_worktree_remove(
        &self,
        _ctx: RequestContext,
        params: WorkspaceWorktreeRemoveParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeRemoveResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_remove(self, params).await })
    }

    fn workspace_swarm_cleanup(
        &self,
        ctx: RequestContext,
        params: moc_protocol::WorkspaceSwarmCleanupParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::WorkspaceSwarmCleanupResult, RpcError>> {
        Box::pin(
            async move { crate::worktree::swarm::cleanup::run(&self.inner, ctx, params).await },
        )
    }

    fn workspace_worktree_gc(
        &self,
        _ctx: RequestContext,
        params: WorkspaceWorktreeGcParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeGcResult, RpcError>> {
        Box::pin(async move { worktree_api::workspace_worktree_gc(self, params).await })
    }

    fn session_new(
        &self,
        ctx: RequestContext,
        params: SessionNewParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move { session_api::session_new(self, ctx, params).await })
    }

    fn session_list(
        &self,
        _ctx: RequestContext,
        _params: SessionListParams,
    ) -> ServiceFuture<'_, Result<SessionListResult, RpcError>> {
        Box::pin(async move {
            let listed = self
                .inner
                .sessions
                .list_root_summaries()
                .await
                .map_err(to_rpc)?;
            let mut sessions = Vec::with_capacity(listed.len());
            let mut live_entries = self.inner.all_session_statuses_with_hydration();
            live_entries.retain(|entry| {
                !entry
                    .summary
                    .session_id
                    .starts_with(crate::ids::REVIEW_PREFIX)
            });
            let live_index: std::collections::HashMap<String, usize> = live_entries
                .iter()
                .enumerate()
                .map(|(idx, entry)| (entry.summary.session_id.clone(), idx))
                .collect();
            let mut cold_statuses = Vec::new();
            for summary in listed {
                let session = summary.info;
                if session.agent_preset.as_deref() == Some(crate::agents::preset::PLAN_REVIEWER) {
                    continue;
                }
                let persisted_outcome = || {
                    summary.last_finish_reason.as_ref().and_then(|reason| {
                        super::events::persisted_outcome_status(
                            reason,
                            summary.last_finish_at_ms.or(Some(session.updated_at_ms)),
                        )
                    })
                };
                let cold_swarm = || {
                    super::events::cold_swarm_status(summary.swarm.clone(), session.lock.is_some())
                };
                if let Some(&idx) = live_index.get(&session.id) {
                    let live = &mut live_entries[idx];
                    if !live.metadata_synced {
                        if live.summary.title.is_none() {
                            live.summary.title = Some(session.title.clone());
                        }
                        if live.summary.updated_at_ms.is_none() {
                            live.summary.updated_at_ms = Some(session.updated_at_ms);
                        }
                        if live.summary.pending_plans == 0 && session.pending_plans > 0 {
                            live.summary.pending_plans = session.pending_plans;
                            if live.summary.waiting_kind.is_none() {
                                live.summary.waiting_kind =
                                    Some(moc_protocol::methods::SessionWaitingKind::Plan);
                            }
                        }
                    }
                    if !live.outcome_synced
                        && live.summary.state != moc_protocol::methods::SessionRunState::Running
                        && live.summary.active_operation_id.is_none()
                        && live.summary.last_outcome.is_none()
                    {
                        live.summary.last_outcome = persisted_outcome();
                    }
                    if !live.swarm_synced && live.summary.swarm.is_none() {
                        live.summary.swarm = cold_swarm();
                    }
                } else {
                    let last_outcome = persisted_outcome();
                    let waiting_kind = (session.pending_plans > 0)
                        .then_some(moc_protocol::methods::SessionWaitingKind::Plan);
                    let swarm = cold_swarm();
                    if last_outcome.is_some() || waiting_kind.is_some() || swarm.is_some() {
                        cold_statuses.push(moc_protocol::methods::SessionStatusSummary {
                            session_id: session.id.clone(),
                            version: 0,
                            state: moc_protocol::methods::SessionRunState::Idle,
                            active_operation_id: None,
                            active_operation_kind: None,
                            active_operation_started_at_ms: None,
                            pending_interactions: 0,
                            pending_plans: session.pending_plans,
                            waiting_kind,
                            browser_waiting: false,
                            activity_kind: None,
                            retry_attempt: None,
                            retry_max_attempts: None,
                            last_outcome,
                            swarm,
                            title: Some(session.title.clone()),
                            updated_at_ms: Some(session.updated_at_ms),
                        });
                    }
                }
                sessions.push(session);
            }
            let mut statuses: Vec<_> = live_entries
                .into_iter()
                .map(|entry| entry.summary)
                .collect();
            statuses.extend(cold_statuses);
            Ok(SessionListResult { sessions, statuses })
        })
    }

    fn session_search(
        &self,
        _ctx: RequestContext,
        params: SessionSearchParams,
    ) -> ServiceFuture<'_, Result<SessionSearchResult, RpcError>> {
        Box::pin(async move {
            let limit = params.limit.unwrap_or(20).clamp(1, 100) as usize;
            let (matches, truncated) = self
                .inner
                .sessions
                .search(&params.query, params.cwd.as_deref(), limit)
                .await
                .map_err(to_rpc)?;
            Ok(SessionSearchResult { matches, truncated })
        })
    }

    fn session_load(
        &self,
        ctx: RequestContext,
        params: SessionLoadParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        Box::pin(async move { session_api::session_load(self, ctx, params).await })
    }

    fn session_history(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionHistoryParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::methods::SessionHistoryResult, RpcError>> {
        Box::pin(history::handle(self, ctx, params))
    }

    fn session_load_page(
        &self,
        _ctx: RequestContext,
        params: SessionLoadPageParams,
    ) -> ServiceFuture<'_, Result<SessionLoadPageResult, RpcError>> {
        Box::pin(async move { session_api::session_load_page(self, _ctx, params).await })
    }
    fn session_rewind(
        &self,
        ctx: RequestContext,
        params: SessionRewindParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        Box::pin(async move {
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::HistoryRewrite,
            )
            .await?;
            session_api::session_rewind(self, ctx, params).await
        })
    }

    fn session_fork(
        &self,
        ctx: RequestContext,
        params: SessionForkParams,
    ) -> ServiceFuture<'_, Result<SessionForkResult, RpcError>> {
        Box::pin(async move { session_api::session_fork(self, ctx, params).await })
    }

    fn session_reask(
        &self,
        ctx: RequestContext,
        params: SessionReaskParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        Box::pin(async move {
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::HistoryRewrite,
            )
            .await?;
            session_api::session_reask(self, ctx, params).await
        })
    }

    fn session_redo(
        &self,
        ctx: RequestContext,
        params: SessionRedoParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        Box::pin(async move {
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::HistoryRewrite,
            )
            .await?;
            session_api::session_redo(self, ctx, params).await
        })
    }

    fn session_unload(
        &self,
        _ctx: RequestContext,
        params: SessionUnloadParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move { session_api::session_unload(self, _ctx, params).await })
    }

    fn session_rename(
        &self,
        ctx: RequestContext,
        params: SessionRenameParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move { session_api::session_rename(self, ctx, params).await })
    }

    fn session_regenerate_title(
        &self,
        ctx: RequestContext,
        params: SessionRegenerateTitleParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move { session_api::session_regenerate_title(self, ctx, params).await })
    }

    fn session_delete(
        &self,
        _ctx: RequestContext,
        params: SessionDeleteParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            control::check_session_action(&self.inner, &params.session_id, SessionAction::Delete)
                .await?;
            session_api::session_delete(self, _ctx, params).await
        })
    }

    fn session_unlock(
        &self,
        _ctx: RequestContext,
        params: SessionUnlockParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move { session_api::session_unlock(self, _ctx, params).await })
    }
    fn session_environment(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SessionEnvironmentParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionEnvironmentResult, RpcError>> {
        Box::pin(async move {
            let registration = self
                .frontend
                .as_ref()
                .ok_or_else(|| RpcError::of(RpcErrorCode::NotSupported))?;
            let sid = &params.session_id;
            let record = self
                .inner
                .sessions
                .get(sid)
                .await
                .map_err(super::errors::to_rpc)?;
            let hub = self
                .inner
                .session_hub_if_present(sid)
                .ok_or_else(|| RpcError::of(RpcErrorCode::SessionLocked))?;
            if !hub
                .active_control_connections()
                .contains(&ctx.connection_id())
            {
                return Err(RpcError::of(RpcErrorCode::SessionLocked));
            }
            if let Some(expected) = params.bind_generation {
                let _prompt = record.try_prompt_lock().map_err(super::errors::to_rpc)?;
                let _closing = self.inner.operations.close_idle(sid)?;
                let gate = record.lease_gate.lock().await;
                self.inner
                    .sessions
                    .check_record(sid, &record)
                    .map_err(super::errors::to_rpc)?;
                if gate.disk.claim.is_some()
                    || hub.has_pending_interactions()
                    || self.inner.live_agent_protected_ids().await.contains(sid)
                    || self.inner.runtime(sid).await.jobs.running_count() != 0
                {
                    return Err(RpcError::of(RpcErrorCode::SessionBusy));
                }
                let mut binding = record.binding.lock();
                let mut environment = record.environment.write();
                if binding.0 != expected
                    || (environment.is_some() && !gate.disk.items.is_empty())
                    || !registration.active.load(Ordering::Acquire)
                {
                    return Err(RpcError::of(RpcErrorCode::SessionBusy));
                }
                *environment = Some(registration.environment.clone());
                binding.0 += 1;
                binding.1 = Some(crate::session::store::now_ms());
                // 已订阅的旧环境诊断不再送达。刷新时按新代次重新订阅。
                let mut sinks = self.inner.mcp_status_sinks.lock();
                for id in hub.active_control_connections() {
                    sinks.remove(&id);
                }
            }
            let binding = record.binding.lock();
            Ok(moc_protocol::SessionEnvironmentResult {
                generation: binding.0,
                source: record
                    .environment
                    .read()
                    .as_ref()
                    .map(|env| format!("local-{}", env.id)),
                bound_at_ms: binding.1,
            })
        })
    }

    fn session_permission_options(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionPermissionOptionsParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionPermissionOptionsResult, RpcError>> {
        Box::pin(async move { self.inner.query_permissions(params).await })
    }
    fn session_set_permission(
        &self,
        ctx: RequestContext,
        params: SessionSetPermissionParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::ConfigChange,
            )
            .await?;
            session_config::session_set_permission(self, ctx, params).await
        })
    }

    fn session_set_engine(
        &self,
        ctx: RequestContext,
        params: SessionSetEngineParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::ConfigChange,
            )
            .await?;
            session_config::session_set_engine(self, ctx, params).await
        })
    }

    fn session_set_autonomy(
        &self,
        ctx: RequestContext,
        params: SessionSetAutonomyParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::ConfigChange,
            )
            .await?;
            session_config::session_set_autonomy(self, ctx, params).await
        })
    }

    fn session_set_fast_mode(
        &self,
        ctx: RequestContext,
        params: SessionSetFastModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::ConfigChange,
            )
            .await?;
            session_config::session_set_fast_mode(self, ctx, params).await
        })
    }

    fn session_dismiss_degradation(
        &self,
        ctx: RequestContext,
        params: SessionDismissDegradationParams,
    ) -> ServiceFuture<'_, Result<SessionDismissDegradationResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            session_config::session_dismiss_degradation(self, ctx, params).await
        })
    }

    fn session_goal(
        &self,
        ctx: RequestContext,
        params: SessionGoalParams,
    ) -> ServiceFuture<'_, Result<SessionGoalResult, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn session_plan_mode(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionPlanModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn session_set_grill(
        &self,
        ctx: RequestContext,
        params: SessionSetGrillParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>> {
        Box::pin(async move {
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
        })
    }

    fn session_set_model(
        &self,
        ctx: RequestContext,
        params: SessionSetModelParams,
    ) -> ServiceFuture<'_, Result<SessionSetModelResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::ConfigChange,
            )
            .await?;
            session_config::session_set_model(self, ctx, params).await
        })
    }

    fn session_plan_approve(
        &self,
        ctx: RequestContext,
        params: SessionPlanApproveParams,
    ) -> ServiceFuture<'_, Result<SessionPlanApproveResult, RpcError>> {
        Box::pin(async move {
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::PlanApprove,
            )
            .await?;
            session_api::session_plan_approve(self, ctx, params).await
        })
    }

    fn session_plan_revise(
        &self,
        ctx: RequestContext,
        params: SessionPlanReviseParams,
    ) -> ServiceFuture<'_, Result<SessionPlanReviseResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::PlanRevise,
            )
            .await?;
            mode::revise_plan(&self.inner, ctx, params).await
        })
    }

    fn session_plan_review(
        &self,
        ctx: RequestContext,
        p: moc_protocol::SessionPlanReviewParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::PlanReviewSummary, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &p.session_id)?;
            control::check_session_action(&self.inner, &p.session_id, SessionAction::PlanRevise)
                .await?;
            super::prompt::review::start(&self.inner, ctx, p).await
        })
    }

    fn session_plan_review_cancel(
        &self,
        ctx: RequestContext,
        p: moc_protocol::SessionPlanReviewCancelParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &p.session_id)?;
            super::prompt::review::cancel(&self.inner, p).await
        })
    }

    fn session_plan_reviews(
        &self,
        _ctx: RequestContext,
        p: moc_protocol::SessionPlanReviewsParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionPlanReviewsResult, RpcError>> {
        Box::pin(async move {
            let record = self
                .inner
                .sessions
                .get(&p.session_id)
                .await
                .map_err(to_rpc)?;
            let state = record.state.lock().await.clone();
            let mut reviews =
                super::prompt::review::details(&self.inner, &state, p.plan_id.as_deref()).await;
            if !self.inner.operations.is_session_busy(&p.session_id) {
                for review in &mut reviews {
                    if review.summary.phase.running() {
                        review.summary.phase = moc_protocol::PlanReviewPhase::Suspended;
                        review.can_resume = true;
                    }
                }
            } else if let Some(last) = reviews.last_mut()
                && last.summary.phase.running()
                && let Some(live) = self
                    .inner
                    .session_hub_if_present(&p.session_id)
                    .and_then(|hub| hub.live_review())
                && last.summary.review_id == live.review_id
            {
                last.summary = *live;
            }
            // 项目配置不可用时仍可查阅历史。
            let reviewer_model = self
                .inner
                .project_config(std::path::Path::new(&state.session.cwd))
                .ok()
                .and_then(|config| {
                    let role = &config.roles.plan_reviewer;
                    if role == crate::config::ROLE_INHERIT {
                        Some(role.clone())
                    } else {
                        Some(config.resolve_model(role).ok()?.selector)
                    }
                });
            Ok(moc_protocol::SessionPlanReviewsResult {
                reviews,
                reviewer_model,
            })
        })
    }

    fn session_plan_diff(
        &self,
        _ctx: RequestContext,
        params: SessionPlanDiffParams,
    ) -> ServiceFuture<'_, Result<SessionPlanDiffResult, RpcError>> {
        Box::pin(async move { mode::plan_diff(&self.inner, params).await })
    }
    fn session_plan_contract(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionPlanContractParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionPlanContractResult, RpcError>> {
        Box::pin(super::contract::query(&self.inner, params))
    }

    fn session_shake_media(
        &self,
        ctx: RequestContext,
        params: moc_protocol::SessionShakeMediaParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionShakeMediaResult, RpcError>> {
        Box::pin(async move {
            let id = params.session_id;
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &id)?;
            control::check_session_action(&self.inner, &id, SessionAction::Compact).await?;
            let core = self.clone();
            self.run_admitted_operation(
                &ctx,
                &id,
                OperationAdmission::Main,
                |op, guard| async move {
                    let _guard = guard;
                    let sessions = &core.inner.sessions;
                    let id = &op.session_id;
                    let record = sessions.get(id).await.map_err(to_rpc)?;
                    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
                    sessions
                        .ensure_write_lease(id, &record, &op.capabilities.frontend)
                        .await
                        .map_err(|error| write_lease_error(&core, id, &record, error))?;
                    let removed = prompt::boost::shake(&core.inner, &op, &record).await?;
                    Ok(moc_protocol::SessionShakeMediaResult { removed })
                },
            )
            .await
        })
    }
    fn session_compact(
        &self,
        ctx: RequestContext,
        params: SessionCompactParams,
    ) -> ServiceFuture<'_, Result<CompactResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(&self.inner, &params.session_id, SessionAction::Compact)
                .await?;
            let session_id = params.session_id.clone();
            let core_cloned = self.clone();
            self.run_admitted_operation(
                &ctx,
                &session_id,
                OperationAdmission::Main,
                |op, guard| async move {
                    let inner = Arc::clone(&core_cloned.inner);
                    let session_id = params.session_id.clone();
                    let (result, should_continue) = {
                        let record = inner.sessions.get(&session_id).await.map_err(to_rpc)?;
                        let prompt_lock = record.try_prompt_lock().map_err(to_rpc)?;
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
                            drop(guard);
                            (
                                CompactResult {
                                    entry_id: None,
                                    duration_ms: None,
                                    method: "noop".into(),
                                    model: None,
                                    tokens_before: 0,
                                    tokens_after: 0,
                                    full: false,
                                    summary_chars: 0,
                                    stages: Vec::new(),
                                },
                                true,
                            )
                        } else {
                            super::model::run_compact(
                                &inner,
                                &record,
                                &op,
                                guard,
                                prompt_lock,
                                compact::CompactReason::Manual,
                                requested_model,
                            )
                            .await?
                        }
                    };
                    if should_continue {
                        let effective_caps = inner
                            .effective_session_capabilities(&session_id, &op.capabilities)
                            .await;
                        control::after_non_prompt_op(&inner, &effective_caps, &session_id).await;
                    }
                    Ok(result)
                },
            )
            .await
        })
    }

    fn session_tools(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionToolsParams,
    ) -> ServiceFuture<'_, Result<Vec<moc_llm::ToolDef>, RpcError>> {
        Box::pin(context::tools(&self.inner, ctx, params))
    }

    fn session_context(
        &self,
        ctx: RequestContext,
        params: SessionContextParams,
    ) -> ServiceFuture<'_, Result<ContextUsageResult, RpcError>> {
        Box::pin(context::usage(&self.inner, ctx, params))
    }

    fn session_context_content(
        &self,
        ctx: RequestContext,
        params: SessionContextContentParams,
    ) -> ServiceFuture<'_, Result<ContextContentResult, RpcError>> {
        Box::pin(context::content(&self.inner, ctx, params))
    }
    fn session_context_read(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionContextReadParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::methods::ContextReadResult, RpcError>> {
        Box::pin(context::read(&self.inner, ctx, params))
    }
    fn session_context_close(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::SessionContextCloseParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(context::close(&self.inner, ctx, params))
    }
    fn session_usage(
        &self,
        _ctx: RequestContext,
        params: SessionUsageParams,
    ) -> ServiceFuture<'_, Result<SessionUsageResult, RpcError>> {
        Box::pin(async move { usage::session_usage(self, _ctx, params).await })
    }

    fn session_debug_info(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionDebugInfoParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionDebugInfoResult, RpcError>> {
        Box::pin(async move { debug_info::report(&self.inner, &params.session_id).await })
    }

    fn session_export(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionExportParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionExportResult, RpcError>> {
        Box::pin(async move { export::run(&self.inner, params).await })
    }

    fn session_inspect(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::SessionInspectParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::SessionInspectResult, RpcError>> {
        Box::pin(async move { inspect::report(&self.inner, &params.session_id).await })
    }

    fn session_bash(
        &self,
        ctx: RequestContext,
        params: moc_protocol::BashParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::BashResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(&self.inner, &params.session_id, SessionAction::Bash)
                .await?;
            let session_id = params.session_id.clone();
            self.run_admitted_operation(&ctx, &session_id, OperationAdmission::Main, |op, guard| {
                bash::run(Arc::clone(&self.inner), op, guard, params)
            })
            .await
        })
    }

    fn session_btw(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::BtwParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::methods::BtwResult, RpcError>> {
        Box::pin(async move {
            let session_id = params.session_id.clone();
            let request_id = params.request_id;
            self.run_admitted_operation(
                &ctx,
                &session_id,
                OperationAdmission::Btw { request_id },
                |op, guard| btw::run(Arc::clone(&self.inner), op, guard, params),
            )
            .await
        })
    }

    fn turbo_start(
        &self,
        ctx: RequestContext,
        params: moc_protocol::TurboStartParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        Box::pin(async move {
            let sid = params.session_id.clone();
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &sid)?;
            control::check_session_action(&self.inner, &sid, SessionAction::TurboStart).await?;
            crate::turbo::validate_input(&params.input)?;
            self.run_admitted_operation(&ctx, &sid, OperationAdmission::Main, |op, guard| {
                prompt::run_prompt_entry(
                    self.inner.clone(),
                    op,
                    guard,
                    moc_protocol::PromptParams {
                        session_id: params.session_id,
                        input: params.input,
                        mode: None,
                        enter_plan: false,
                        enter_goal: false,
                        grill: None,
                        max_turns: None,
                        agent_message: None,
                        goal_round: None,
                    },
                    prompt::PromptRun::Turbo,
                )
            })
            .await
        })
    }

    fn turbo_view(
        &self,
        ctx: RequestContext,
        params: moc_protocol::TurboViewParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::TurboViewResult, RpcError>> {
        Box::pin(async move { crate::turbo::view(&self.inner, &ctx, params).await })
    }

    fn turbo_control(
        &self,
        ctx: RequestContext,
        params: moc_protocol::TurboControlParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            crate::turbo::control(&self.inner, params).await?;
            Ok(Empty {})
        })
    }
    fn boost_start(
        &self,
        ctx: RequestContext,
        params: moc_protocol::BoostStartParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        Box::pin(async move {
            let sid = params.session_id.clone();
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &sid)?;
            control::check_session_action(&self.inner, &sid, SessionAction::BoostStart).await?;
            prompt::boost::validate_input(&params.input)?;
            self.run_admitted_operation(&ctx, &sid, OperationAdmission::Main, |op, guard| {
                prompt::run_prompt_entry(
                    self.inner.clone(),
                    op,
                    guard,
                    moc_protocol::PromptParams {
                        session_id: params.session_id,
                        input: params.input,
                        mode: None,
                        enter_plan: false,
                        enter_goal: false,
                        grill: None,
                        max_turns: None,
                        agent_message: None,
                        goal_round: None,
                    },
                    prompt::PromptRun::Boost,
                )
            })
            .await
        })
    }

    fn boost_abandon(
        &self,
        ctx: RequestContext,
        params: moc_protocol::BoostAbandonParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            let inner = self.inner.clone();
            self.run_admitted_operation(
                &ctx,
                &params.session_id,
                OperationAdmission::Main,
                |op, guard| async move {
                    let _guard = guard;
                    prompt::boost::abandon(&inner, &op, &params.task_id).await?;
                    Ok(Empty {})
                },
            )
            .await
        })
    }
    fn swarm_start(
        &self,
        ctx: RequestContext,
        params: SwarmStartParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        Box::pin(async move {
            crate::swarm::controller(&self.inner, &ctx, &params.session_id)?;
            if params.input.is_empty() || params.input.iter().all(|part| matches!(part, moc_protocol::methods::InputPart::Text { text } if text.trim().is_empty())) {
            return Err(invalid_params("Use swarm/view to open the board without starting a task."));
        }
            let session_id = params.session_id.clone();
            let prompt = moc_protocol::methods::PromptParams {
                session_id: params.session_id,
                input: params.input,
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                max_turns: None,
                agent_message: None,
                goal_round: None,
            };
            self.run_admitted_operation(&ctx, &session_id, OperationAdmission::Main, |op, guard| {
                prompt::run_prompt_entry(
                    self.inner.clone(),
                    op,
                    guard,
                    prompt,
                    prompt::PromptRun::Swarm,
                )
            })
            .await
        })
    }

    fn swarm_view(
        &self,
        ctx: RequestContext,
        params: SwarmViewParams,
    ) -> ServiceFuture<'_, Result<SwarmViewResult, RpcError>> {
        Box::pin(async move { crate::swarm::view(&self.inner, &ctx, &params.session_id).await })
    }

    fn swarm_messages(
        &self,
        ctx: RequestContext,
        params: SwarmMessagesParams,
    ) -> ServiceFuture<'_, Result<SwarmMessagesResult, RpcError>> {
        Box::pin(async move { crate::swarm::messages(&self.inner, &ctx, params).await })
    }

    fn swarm_control(
        &self,
        ctx: RequestContext,
        params: SwarmControlParams,
    ) -> ServiceFuture<'_, Result<SwarmViewResult, RpcError>> {
        Box::pin(async move { crate::swarm::control(&self.inner, &ctx, params).await })
    }
    fn session_prompt(
        &self,
        ctx: RequestContext,
        params: moc_protocol::methods::PromptParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(
                &self.inner,
                &params.session_id,
                SessionAction::Prompt {
                    enter_plan: params.enter_plan,
                    enter_goal: params.enter_goal,
                    ask: params.mode.is_some(),
                },
            )
            .await?;
            if let Some(intensity) = params.grill {
                if intensity.is_active() && (params.mode.is_some() || params.enter_goal) {
                    return Err(control::ControlConflict::PromptModeConflict.into_rpc());
                }
                control::check_session_action(
                    &self.inner,
                    &params.session_id,
                    SessionAction::Grill { intensity },
                )
                .await?;
            }
            let session_id = params.session_id.clone();
            self.run_admitted_operation(&ctx, &session_id, OperationAdmission::Main, |op, guard| {
                prompt::run_prompt(Arc::clone(&self.inner), op, guard, params)
            })
            .await
        })
    }

    fn session_retry(
        &self,
        ctx: RequestContext,
        params: SessionRetryParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        Box::pin(async move {
            self.inner
                .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
            control::check_session_action(&self.inner, &params.session_id, SessionAction::Retry)
                .await?;
            let session_id = params.session_id.clone();
            self.run_admitted_operation(&ctx, &session_id, OperationAdmission::Main, |op, guard| {
                prompt::run_retry(Arc::clone(&self.inner), op, guard, params)
            })
            .await
        })
    }

    fn browser_probe(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserProbeParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::BrowserProbeResult, RpcError>> {
        Box::pin(async move { browser_api::probe(params).await })
    }

    fn browser_test(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserTestParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::BrowserTestResult, RpcError>> {
        Box::pin(async move { browser_api::test(params).await })
    }

    fn browser_reset_profile(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserResetProfileParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::BrowserResetProfileResult, RpcError>> {
        Box::pin(async move { browser_api::reset_profile(&self.inner, params).await })
    }

    fn browser_control(
        &self,
        _ctx: RequestContext,
        params: moc_protocol::BrowserControlParams,
    ) -> ServiceFuture<'_, Result<moc_protocol::BrowserControlResult, RpcError>> {
        Box::pin(async move { browser_api::control(&self.inner, params).await })
    }
}
