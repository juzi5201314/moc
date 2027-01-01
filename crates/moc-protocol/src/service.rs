//! 服务端（core）契约：`AgentService` 与请求上下文。
//!
//! core 实现 [`AgentService`]，协议层负责报文、分帧、并发门禁、取消传播与方法分发。
//! 职责边界只有一条：**协议层不持有任何会话状态**——状态机、上下文、持久化、
//! 锁全在 core；协议层只搬运参数与结果，并把三条取消来源合并到同一个令牌。
//!
//! # 取消树
//!
//! ```text
//! Server::shutdown() ──► 连接令牌 ──► 每请求令牌（提示请求额外登记进提示注册表）
//! ```
//!
//! 于是「前端调 `session/cancel`」「连接断开」「server 关闭」三条路径都通过
//! [`RequestContext::cancel`] 传到 core，core 只需在长任务里 `select!` 这个令牌。
//!
//! # 实现要求
//!
//! 服务方法的 future **必须可被 drop**（取消安全）：连接关闭时协议层会 abort 在飞
//! 任务，future 被直接丢弃。因此不要在 `await` 之间留下「半个会话状态」——
//! 需要跨 `await` 的一致状态要么放进 core 自己的状态机，要么用 Drop guard 收拾。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use crate::connection::{Outbound, Traffic};
use crate::error::{ProtocolError, RpcCallError, RpcError};
use crate::message::Notification;
use crate::method::Method;
use crate::methods::{
    AgentListParams, AgentListResult, AgentMessageParams, AgentMessageResult, AgentRetryParams,
    AgentRetryResult, AgentSpawnParams, AgentSpawnResult, AgentStopParams, AgentStopResult,
    AgentWaitParams, AgentWaitResult, BrowserControlParams, BrowserControlResult,
    BrowserProbeParams, BrowserProbeResult, BrowserResetProfileParams, BrowserResetProfileResult,
    BrowserTestParams, BrowserTestResult, BtwCancelParams, BtwCancelResult, BtwParams, BtwResult,
    ChartAnalyzeParams, ChartAnalyzeResult, ClientUpdateCapabilitiesParams, CompactResult,
    ConfigGetParams, ConfigGetResult, ContextContentResult, ContextUsageResult, Empty, EmptyParams,
    FsCreateDirParams, FsCreateDirResult, FsCreateFileParams, FsCreateFileResult, FsDeleteParams,
    FsListDirParams, FsListDirResult, FsListDirsParams, FsListDirsResult, FsReadFileParams,
    FsReadFileResult, FsRenameParams, FsRenameResult, FsStatParams, FsStatResult,
    FsWriteFileParams, FsWriteFileResult, InitializeParams, InitializeResult, JobListParams,
    JobListResult, JobOutputParams, JobOutputResult, JobResult, JobTarget, McpListParams,
    McpReconnectParams, McpStatusSnapshot, PluginListParams, PluginListResult, PluginReloadParams,
    PluginReloadResult, PluginRunCommandParams, PluginRunCommandResult, PromptParams, PromptResult,
    ResourceCompleteParams, ResourceCompleteResult, ResourceInspectParams, ResourceInspectResult,
    ResourceListBatchParams, ResourceListBatchResult, ResourceListParams, ResourceListResult,
    ResourceReadParams, ResourceReadResult, ResourceWriteParams, ResourceWriteResult,
    SessionAttachParams, SessionAttachResult, SessionCancelParams, SessionCancelResult,
    SessionCompactParams, SessionContextContentParams, SessionContextParams,
    SessionContinuationHoldParams, SessionDeleteParams, SessionDetachParams,
    SessionDismissDegradationParams, SessionDismissDegradationResult, SessionForkParams,
    SessionForkResult, SessionGoalParams, SessionGoalResult, SessionInfo,
    SessionInteractionReplyParams, SessionInteractionReplyResult, SessionListParams,
    SessionListResult, SessionLoadPageParams, SessionLoadPageResult, SessionLoadParams,
    SessionLoadResult, SessionNewParams, SessionPermissionOptionsParams,
    SessionPermissionOptionsResult, SessionPlanApproveParams, SessionPlanApproveResult,
    SessionPlanDiffParams, SessionPlanDiffResult, SessionPlanModeParams, SessionPlanReviseParams,
    SessionPlanReviseResult, SessionReaskParams, SessionRedoParams, SessionRegenerateTitleParams,
    SessionRenameParams, SessionRetryParams, SessionRewindParams, SessionSearchParams,
    SessionSearchResult, SessionSetAutonomyParams, SessionSetEngineParams,
    SessionSetFastModeParams, SessionSetGrillParams, SessionSetModelParams, SessionSetModelResult,
    SessionSetPermissionParams, SessionUnloadParams, SessionUnlockParams, SessionUpdateMethod,
    SessionUpdateParams, SessionUsageParams, SessionUsageResult, UnsteerParams, UnsteerResult,
    WebSessionMetaDocument, WebSessionMetaGetParams, WebSessionMetaPatchParams, WebStateDocument,
    WebStateGetParams, WebStateSaveParams, WorkspaceGitBranchParams, WorkspaceGitBranchResult,
    WorkspaceGitBranchesParams, WorkspaceGitBranchesResult, WorkspaceGitSwitchParams,
    WorkspaceGitSwitchResult, WorkspaceSwarmCleanupParams, WorkspaceSwarmCleanupResult,
    WorkspaceWorktreeCleanParams, WorkspaceWorktreeCleanResult, WorkspaceWorktreeGcParams,
    WorkspaceWorktreeGcResult, WorkspaceWorktreeListParams, WorkspaceWorktreeListResult,
    WorkspaceWorktreeOpenParams, WorkspaceWorktreeOpenResult, WorkspaceWorktreePrepareActionParams,
    WorkspaceWorktreePrepareActionResult, WorkspaceWorktreeRecreateParams,
    WorkspaceWorktreeRecreateResult, WorkspaceWorktreeRemoveParams, WorkspaceWorktreeRemoveResult,
};

/// 协议读循环向 Core 申请长操作准入的结果。
pub enum Admission {
    /// 不是需要读循环预占位的长操作，或缺少索引字段（交由常规参数校验处理）。
    NotOperation,
    /// 准入成功：Core 已同步登记操作身份与取消令牌，返回带自动回滚守卫的凭据。
    Admitted(AdmittedOperation),
    /// 目标会话或全局操作位已被占用，读循环直接回 `-32011`。
    Busy,
    Rejected(RpcError),
}

/// 读循环同步准入凭据：未移交给 Core 执行体前若因参数错误或断线提前 drop，自动释放占位。
pub struct AdmittedOperation {
    pub operation_id: String,
    pub cancel: CancellationToken,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl AdmittedOperation {
    pub fn new(
        operation_id: String,
        cancel: CancellationToken,
        release: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            operation_id,
            cancel,
            release: Some(Box::new(release)),
        }
    }

    /// 解除自动回滚守卫：表示 Core 执行任务已正式接管该操作的生命周期与清理责任。
    pub fn disarm(&mut self) {
        self.release = None;
    }

    /// 取出 `(operation_id, cancel)` 并解除自动回滚守卫。
    pub fn into_owned(mut self) -> (String, CancellationToken) {
        self.release = None;
        (self.operation_id.clone(), self.cancel.clone())
    }
}

impl Drop for AdmittedOperation {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

pub type FrozenAttachResult = SessionAttachResult<Box<serde_json::value::RawValue>>;

/// 两种表示共用同一套附着响应字段，区别仅在内联快照是否已序列化。
pub enum AttachReply {
    Typed(SessionAttachResult),
    Frozen(FrozenAttachResult),
}

/// 服务端异步方法的装箱 future：使 [`AgentService`] 支持对象安全动态派发（`dyn AgentService`），
/// 避免百余项 RPITIT 方法在单次 `check_well_formed` 中串行阻塞并行前端并消除 `Server<S>` 跨 crate 重复单态化。
pub type ServiceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn not_supported<'a, T: Send + 'a>() -> ServiceFuture<'a, Result<T, RpcError>> {
    Box::pin(std::future::ready(Err(RpcError::of(
        crate::RpcErrorCode::NotSupported,
    ))))
}

fn ready_ok<'a, T: Send + 'a>(value: T) -> ServiceFuture<'a, Result<T, RpcError>> {
    Box::pin(std::future::ready(Ok(value)))
}

/// core 实现的接口：每方法返回 [`ServiceFuture`]。
///
/// 路由层本身已对每条 RPC 装箱分发，直接使用 [`ServiceFuture`] 保持对象安全且不增加额外堆分配。
pub trait AgentService: Send + Sync + 'static {
    /// 为新建立的连接分配全局唯一的连接编号；返回 `None` 时由单个 `Server` 自行递增。
    fn alloc_connection_id(&self) -> Option<u64> {
        None
    }

    /// 连接彻底关闭时回调；Core 据此同步清理连接能力、订阅和临时传输句柄。
    fn on_connection_closed(&self, _connection_id: u64) {}
    /// 由宿主给已准入请求绑定执行上下文，不采信协议报文中的宿主标识。
    fn scope_request(
        &self,
        _method: &str,
        _params: Option<&serde_json::Value>,
        task: ServiceFuture<'static, ()>,
    ) -> ServiceFuture<'static, ()> {
        task
    }

    /// 读循环同步准入入口：在 `Handshake::Ready` 之后调用，不可阻塞读循环。
    /// Core 在此处同步登记操作身份与取消令牌，保证紧随其后的取消报文不落空。
    fn admit_operation(
        &self,
        _connection_id: u64,
        _method: &str,
        _params: Option<&serde_json::Value>,
    ) -> Admission {
        Admission::NotOperation
    }

    /// 握手：协商版本并登记前端能力。返回的 `protocol_version` 应当回当前版本。
    fn initialize(
        &self,
        ctx: RequestContext,
        params: InitializeParams,
    ) -> ServiceFuture<'_, Result<InitializeResult, RpcError>>;

    /// 握手后动态更新连接能力（例如 `moc-acp` 在 ACP 客户端握手完成后同步真实能力）。
    fn client_update_capabilities(
        &self,
        _ctx: RequestContext,
        _params: ClientUpdateCapabilitiesParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    /// 订阅会话实时更新并原子取得同游标冻结快照。
    fn session_attach(
        &self,
        _ctx: RequestContext,
        _params: SessionAttachParams,
    ) -> ServiceFuture<'_, Result<SessionAttachResult, RpcError>> {
        not_supported()
    }

    /// 已冻结快照的服务可直接交付内联 JSON，省去构造整棵 Value 再编码的开销。
    fn session_attach_wire(
        &self,
        ctx: RequestContext,
        params: SessionAttachParams,
    ) -> ServiceFuture<'_, Result<AttachReply, RpcError>> {
        Box::pin(async move {
            self.session_attach(ctx, params)
                .await
                .map(AttachReply::Typed)
        })
    }

    /// 解除本连接的会话订阅，不取消正在执行的操作或卸载会话。
    fn session_detach(
        &self,
        _ctx: RequestContext,
        _params: SessionDetachParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    /// 声明本连接在目标会话上有本地排队提示，请求 Core 暂缓自动续跑交接。
    fn session_continuation_hold(
        &self,
        _ctx: RequestContext,
        _params: SessionContinuationHoldParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        ready_ok(Empty {})
    }

    /// 读取或修改持久队列。旧服务端不支持，不能退回客户端自动重发。
    fn session_queue(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionQueueParams,
    ) -> ServiceFuture<'_, Result<crate::SessionQueueResult, RpcError>> {
        not_supported()
    }

    /// 提交待处理交互的结构化结算（ask / 权限确认）。
    fn session_interaction_reply(
        &self,
        _ctx: RequestContext,
        _params: SessionInteractionReplyParams,
    ) -> ServiceFuture<'_, Result<SessionInteractionReplyResult, RpcError>> {
        not_supported()
    }

    /// 取消目标会话的运行中主操作（可按 `operation_id` 定向取消）。
    fn session_cancel(
        &self,
        _ctx: RequestContext,
        _params: SessionCancelParams,
    ) -> ServiceFuture<'_, Result<SessionCancelResult, RpcError>> {
        ready_ok(SessionCancelResult { cancelled: false })
    }

    /// 温和休眠整棵会话工作树（主提示、子代理与目标续跑）以便后续恢复。
    fn session_pause(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionPauseParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SessionPauseResult, RpcError>> {
        not_supported()
    }

    fn boost_start(
        &self,
        _ctx: RequestContext,
        _params: crate::BoostStartParams,
    ) -> ServiceFuture<'_, Result<crate::PromptResult, RpcError>> {
        not_supported()
    }

    fn boost_abandon(
        &self,
        _ctx: RequestContext,
        _params: crate::BoostAbandonParams,
    ) -> ServiceFuture<'_, Result<crate::Empty, RpcError>> {
        not_supported()
    }
    fn turbo_start(
        &self,
        _ctx: RequestContext,
        _params: crate::TurboStartParams,
    ) -> ServiceFuture<'_, Result<crate::PromptResult, RpcError>> {
        not_supported()
    }

    fn turbo_view(
        &self,
        _ctx: RequestContext,
        _params: crate::TurboViewParams,
    ) -> ServiceFuture<'_, Result<crate::TurboViewResult, RpcError>> {
        not_supported()
    }

    fn turbo_control(
        &self,
        _ctx: RequestContext,
        _params: crate::TurboControlParams,
    ) -> ServiceFuture<'_, Result<crate::Empty, RpcError>> {
        not_supported()
    }
    fn swarm_start(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SwarmStartParams,
    ) -> ServiceFuture<'_, Result<crate::methods::PromptResult, RpcError>> {
        not_supported()
    }

    fn swarm_control(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SwarmControlParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SwarmViewResult, RpcError>> {
        not_supported()
    }

    fn swarm_view(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SwarmViewParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SwarmViewResult, RpcError>> {
        not_supported()
    }

    fn swarm_messages(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SwarmMessagesParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SwarmMessagesResult, RpcError>> {
        not_supported()
    }

    /// 定向取消一条运行中的旁路问答。
    fn session_btw_cancel(
        &self,
        _ctx: RequestContext,
        _params: BtwCancelParams,
    ) -> ServiceFuture<'_, Result<BtwCancelResult, RpcError>> {
        ready_ok(BtwCancelResult { cancelled: false })
    }

    /// 取消全局技能摘要压缩操作。
    fn skills_cancel(
        &self,
        _ctx: RequestContext,
        _params: EmptyParams,
    ) -> ServiceFuture<'_, Result<SessionCancelResult, RpcError>> {
        ready_ok(SessionCancelResult { cancelled: false })
    }

    /// 只读配置：模型 / agent 候选集与默认值。
    fn config_get(
        &self,
        ctx: RequestContext,
        params: ConfigGetParams,
    ) -> ServiceFuture<'_, Result<ConfigGetResult, RpcError>>;

    fn shell_check(
        &self,
        _ctx: RequestContext,
        _params: crate::ShellCheckParams,
    ) -> ServiceFuture<'_, Result<crate::ShellCheckResult, RpcError>> {
        Box::pin(std::future::ready(Ok(Default::default())))
    }
    /// 可选管理能力；不支持本地配置的嵌入式服务须明确拒绝，而非忽略写入。
    fn config_manage(
        &self,
        _ctx: RequestContext,
        _params: crate::ConfigAction,
    ) -> ServiceFuture<'_, Result<crate::ConfigReply, RpcError>> {
        not_supported()
    }

    /// 读取当前会话或草稿工作区的可用技能与加载状态。
    fn skills_list(
        &self,
        _ctx: RequestContext,
        _params: crate::SkillsListParams,
    ) -> ServiceFuture<'_, Result<crate::SkillsListResult, RpcError>> {
        not_supported()
    }

    /// 手动维护技能摘要；草稿不需要真实会话。
    fn skills_compact(
        &self,
        _ctx: RequestContext,
        _params: crate::SkillsCompactParams,
    ) -> ServiceFuture<'_, Result<crate::SkillsCompactResult, RpcError>> {
        not_supported()
    }

    /// 读取 webui 前端状态文档（`config_home()/web.toml`）。
    fn web_state(
        &self,
        _ctx: RequestContext,
        _params: WebStateGetParams,
    ) -> ServiceFuture<'_, Result<WebStateDocument, RpcError>> {
        not_supported()
    }

    /// 以 `revision` 乐观锁写回 webui 前端状态文档。
    fn web_state_save(
        &self,
        _ctx: RequestContext,
        _params: WebStateSaveParams,
    ) -> ServiceFuture<'_, Result<WebStateDocument, RpcError>> {
        not_supported()
    }

    /// 读取 webui 侧栏会话元数据文档（`config_home()/web-session-meta.json`）。
    fn web_session_meta(
        &self,
        _ctx: RequestContext,
        _params: WebSessionMetaGetParams,
    ) -> ServiceFuture<'_, Result<WebSessionMetaDocument, RpcError>> {
        not_supported()
    }

    /// 按增量补丁合并并原子写回 webui 侧栏会话元数据文档。
    fn web_session_meta_patch(
        &self,
        _ctx: RequestContext,
        _params: WebSessionMetaPatchParams,
    ) -> ServiceFuture<'_, Result<WebSessionMetaDocument, RpcError>> {
        not_supported()
    }

    fn session_steer(
        &self,
        _ctx: RequestContext,
        _params: crate::SteerParams,
    ) -> ServiceFuture<'_, Result<crate::SteerResult, RpcError>> {
        not_supported()
    }

    /// 撤回一条尚未写入会话的 steering 消息；不支持时明确拒绝。
    fn session_unsteer(
        &self,
        _ctx: RequestContext,
        _params: UnsteerParams,
    ) -> ServiceFuture<'_, Result<UnsteerResult, RpcError>> {
        not_supported()
    }

    fn agent_spawn(
        &self,
        _ctx: RequestContext,
        _params: AgentSpawnParams,
    ) -> ServiceFuture<'_, Result<AgentSpawnResult, RpcError>> {
        not_supported()
    }

    fn agent_list(
        &self,
        _ctx: RequestContext,
        _params: AgentListParams,
    ) -> ServiceFuture<'_, Result<AgentListResult, RpcError>> {
        not_supported()
    }

    fn agent_message(
        &self,
        _ctx: RequestContext,
        _params: AgentMessageParams,
    ) -> ServiceFuture<'_, Result<AgentMessageResult, RpcError>> {
        not_supported()
    }

    fn agent_stop(
        &self,
        _ctx: RequestContext,
        _params: AgentStopParams,
    ) -> ServiceFuture<'_, Result<AgentStopResult, RpcError>> {
        not_supported()
    }

    fn agent_retry(
        &self,
        _ctx: RequestContext,
        _params: AgentRetryParams,
    ) -> ServiceFuture<'_, Result<AgentRetryResult, RpcError>> {
        not_supported()
    }

    fn job_list(
        &self,
        _ctx: RequestContext,
        _params: JobListParams,
    ) -> ServiceFuture<'_, Result<JobListResult, RpcError>> {
        not_supported()
    }

    fn job_output(
        &self,
        _ctx: RequestContext,
        _params: JobOutputParams,
    ) -> ServiceFuture<'_, Result<JobOutputResult, RpcError>> {
        not_supported()
    }

    /// 终止任务的进程组并等它退出。
    fn job_kill(
        &self,
        _ctx: RequestContext,
        _params: JobTarget,
    ) -> ServiceFuture<'_, Result<JobResult, RpcError>> {
        not_supported()
    }

    /// 把前台任务转入后台；已在后台的任务原样返回。
    fn job_background(
        &self,
        _ctx: RequestContext,
        _params: JobTarget,
    ) -> ServiceFuture<'_, Result<JobResult, RpcError>> {
        not_supported()
    }

    // —— browser：探测、校验、Profile 重置与实时控制 ——

    fn browser_probe(
        &self,
        _ctx: RequestContext,
        _params: BrowserProbeParams,
    ) -> ServiceFuture<'_, Result<BrowserProbeResult, RpcError>> {
        not_supported()
    }

    fn browser_test(
        &self,
        _ctx: RequestContext,
        _params: BrowserTestParams,
    ) -> ServiceFuture<'_, Result<BrowserTestResult, RpcError>> {
        not_supported()
    }

    fn browser_reset_profile(
        &self,
        _ctx: RequestContext,
        _params: BrowserResetProfileParams,
    ) -> ServiceFuture<'_, Result<BrowserResetProfileResult, RpcError>> {
        not_supported()
    }

    fn browser_control(
        &self,
        _ctx: RequestContext,
        _params: BrowserControlParams,
    ) -> ServiceFuture<'_, Result<BrowserControlResult, RpcError>> {
        not_supported()
    }

    fn agent_wait(
        &self,
        _ctx: RequestContext,
        _params: AgentWaitParams,
    ) -> ServiceFuture<'_, Result<AgentWaitResult, RpcError>> {
        not_supported()
    }

    fn plugin_list(
        &self,
        ctx: RequestContext,
        params: PluginListParams,
    ) -> ServiceFuture<'_, Result<PluginListResult, RpcError>>;

    fn plugin_run_command(
        &self,
        ctx: RequestContext,
        params: PluginRunCommandParams,
    ) -> ServiceFuture<'_, Result<PluginRunCommandResult, RpcError>>;

    /// 重新发现并加载插件；插件在本进程内被停用后靠它恢复。
    fn plugin_reload(
        &self,
        _ctx: RequestContext,
        _params: PluginReloadParams,
    ) -> ServiceFuture<'_, Result<PluginReloadResult, RpcError>> {
        not_supported()
    }

    /// 查询工作目录的 MCP server 状态快照（启动前与会话中均可调用）。
    fn mcp_list(
        &self,
        _ctx: RequestContext,
        _params: McpListParams,
    ) -> ServiceFuture<'_, Result<McpStatusSnapshot, RpcError>> {
        not_supported()
    }

    /// 手动重连指定或全部已启用的 MCP server 并返回最新快照。
    fn mcp_reconnect(
        &self,
        _ctx: RequestContext,
        _params: McpReconnectParams,
    ) -> ServiceFuture<'_, Result<McpStatusSnapshot, RpcError>> {
        not_supported()
    }

    fn resource_complete(
        &self,
        _ctx: RequestContext,
        _params: ResourceCompleteParams,
    ) -> ServiceFuture<'_, Result<ResourceCompleteResult, RpcError>> {
        not_supported()
    }

    /// 批量校验输入框引用 token；无效项为 `None`。
    fn resource_inspect(
        &self,
        _ctx: RequestContext,
        _params: ResourceInspectParams,
    ) -> ServiceFuture<'_, Result<ResourceInspectResult, RpcError>> {
        not_supported()
    }

    /// 结构化列举会话虚拟空间的一层；`uri == ""` 列出各命名空间入口。
    fn resource_list(
        &self,
        _ctx: RequestContext,
        _params: ResourceListParams,
    ) -> ServiceFuture<'_, Result<ResourceListResult, RpcError>> {
        not_supported()
    }

    /// 批量结构化列举会话虚拟空间的多个 URI。
    fn resource_list_batch(
        &self,
        _ctx: RequestContext,
        _params: ResourceListBatchParams,
    ) -> ServiceFuture<'_, Result<ResourceListBatchResult, RpcError>> {
        not_supported()
    }

    /// 按 URI 读取资源内容；命名空间回 `-32602`。
    fn resource_read(
        &self,
        _ctx: RequestContext,
        _params: ResourceReadParams,
    ) -> ServiceFuture<'_, Result<ResourceReadResult, RpcError>> {
        not_supported()
    }

    /// 向会话可写资源写入内容；只读资源或路径非法回 `-32602`。
    fn resource_write(
        &self,
        _ctx: RequestContext,
        _params: ResourceWriteParams,
    ) -> ServiceFuture<'_, Result<ResourceWriteResult, RpcError>> {
        not_supported()
    }

    /// 列出目录下的子目录，供前端选择工作目录。
    fn fs_list_dir(
        &self,
        _ctx: RequestContext,
        _params: FsListDirParams,
    ) -> ServiceFuture<'_, Result<FsListDirResult, RpcError>> {
        not_supported()
    }

    /// 批量列出多个目录，单项失败不拖垮整批。
    fn fs_list_dirs(
        &self,
        _ctx: RequestContext,
        _params: FsListDirsParams,
    ) -> ServiceFuture<'_, Result<FsListDirsResult, RpcError>> {
        not_supported()
    }

    /// 批量获取文件/目录元信息，不读取正文。
    fn fs_stat(
        &self,
        _ctx: RequestContext,
        _params: FsStatParams,
    ) -> ServiceFuture<'_, Result<FsStatResult, RpcError>> {
        not_supported()
    }

    /// 在指定目录下新建子目录，供前端的目录选择器建工作区。
    fn fs_create_dir(
        &self,
        _ctx: RequestContext,
        _params: FsCreateDirParams,
    ) -> ServiceFuture<'_, Result<FsCreateDirResult, RpcError>> {
        not_supported()
    }

    /// 读取文件内容；二进制只回元信息，`max_bytes` 截断在字符边界。
    fn fs_read_file(
        &self,
        _ctx: RequestContext,
        _params: FsReadFileParams,
    ) -> ServiceFuture<'_, Result<FsReadFileResult, RpcError>> {
        not_supported()
    }

    /// 覆盖写入已存在的普通文件；mtime 乐观锁冲突回 `-32016`。
    fn fs_write_file(
        &self,
        _ctx: RequestContext,
        _params: FsWriteFileParams,
    ) -> ServiceFuture<'_, Result<FsWriteFileResult, RpcError>> {
        not_supported()
    }

    /// 在指定目录下新建空文件。
    fn fs_create_file(
        &self,
        _ctx: RequestContext,
        _params: FsCreateFileParams,
    ) -> ServiceFuture<'_, Result<FsCreateFileResult, RpcError>> {
        not_supported()
    }

    /// 重命名或移动文件/目录；目标已存在时报错。
    fn fs_rename(
        &self,
        _ctx: RequestContext,
        _params: FsRenameParams,
    ) -> ServiceFuture<'_, Result<FsRenameResult, RpcError>> {
        not_supported()
    }

    /// 把文件或目录整体移入系统回收站。
    fn fs_delete(
        &self,
        _ctx: RequestContext,
        _params: FsDeleteParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>> {
        not_supported()
    }

    /// 根据已有 Core 图表语义生成浏览器可消费的数据描述。
    fn chart_analyze(
        &self,
        _ctx: RequestContext,
        _params: ChartAnalyzeParams,
    ) -> ServiceFuture<'_, Result<ChartAnalyzeResult, RpcError>> {
        not_supported()
    }

    /// 读取工作目录当前 Git 分支；不是仓库时返回空分支。
    fn workspace_git_branch(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitBranchParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitBranchResult, RpcError>> {
        not_supported()
    }

    /// 列举工作目录所在 Git 仓库的分支与工作区状态。
    fn workspace_git_branches(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitBranchesParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitBranchesResult, RpcError>> {
        not_supported()
    }

    /// 安全切换或新建并切换 Git 分支。
    fn workspace_git_switch(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitSwitchParams,
    ) -> ServiceFuture<'_, Result<WorkspaceGitSwitchResult, RpcError>> {
        not_supported()
    }

    /// 列举受管工作树状态、CoW 能力与软阈值告警。
    fn workspace_worktree_list(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeListParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeListResult, RpcError>> {
        not_supported()
    }

    /// 在新工作树中继续已有会话。只复制明确确认的文件。
    fn workspace_worktree_open(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeOpenParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeOpenResult, RpcError>> {
        not_supported()
    }

    /// 结算 `PrepareFailed` 态工作树会话（重试、忽略继续或回滚删除）。
    fn workspace_worktree_prepare_action(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreePrepareActionParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreePrepareActionResult, RpcError>> {
        not_supported()
    }

    /// 回收会话关联的受管工作树并保留历史聊天记录。
    fn workspace_worktree_clean(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeCleanParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeCleanResult, RpcError>> {
        not_supported()
    }

    /// 为已回收的历史会话重建工作树或切换回主仓库继续。
    fn workspace_worktree_recreate(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeRecreateParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeRecreateResult, RpcError>> {
        not_supported()
    }

    /// 从管理面板移除指定受管或孤儿工作树。
    fn workspace_worktree_remove(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeRemoveParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeRemoveResult, RpcError>> {
        not_supported()
    }

    fn workspace_swarm_cleanup(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceSwarmCleanupParams,
    ) -> ServiceFuture<'_, Result<WorkspaceSwarmCleanupResult, RpcError>> {
        not_supported()
    }

    /// 预览或清理符合回收条件的工作树。
    fn workspace_worktree_gc(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceWorktreeGcParams,
    ) -> ServiceFuture<'_, Result<WorkspaceWorktreeGcResult, RpcError>> {
        not_supported()
    }

    /// 新建会话。
    fn session_new(
        &self,
        ctx: RequestContext,
        params: SessionNewParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 列出全部会话（按 `updated_at_ms` 降序）。
    fn session_list(
        &self,
        ctx: RequestContext,
        params: SessionListParams,
    ) -> ServiceFuture<'_, Result<SessionListResult, RpcError>>;

    /// 跨会话正文子串搜索：消息 `Text` 块的大小写不敏感匹配，按会话最近更新降序。
    fn session_search(
        &self,
        _ctx: RequestContext,
        _params: SessionSearchParams,
    ) -> ServiceFuture<'_, Result<SessionSearchResult, RpcError>> {
        not_supported()
    }

    /// 冻结一页历史供分块读取；简单服务可以直接返回小页。
    fn session_history(
        &self,
        ctx: RequestContext,
        params: crate::methods::SessionHistoryParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SessionHistoryResult, RpcError>> {
        Box::pin(async move {
            match params {
                crate::methods::SessionHistoryParams::Open { page } => {
                    Ok(crate::methods::SessionHistoryResult::Page {
                        page: Box::new(self.session_load_page(ctx, page).await?),
                    })
                }
                _ => Err(RpcError::of(crate::RpcErrorCode::NotSupported)),
            }
        })
    }

    /// 读取一页 transcript；大型完整结果使用 `session/history` 分块读取。
    fn session_load_page(
        &self,
        _ctx: RequestContext,
        _params: SessionLoadPageParams,
    ) -> ServiceFuture<'_, Result<SessionLoadPageResult, RpcError>> {
        not_supported()
    }
    /// 读取 transcript；`max_entries` 截断必须由 core 真正执行（`truncated` 是契约）。
    fn session_load(
        &self,
        ctx: RequestContext,
        params: SessionLoadParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>>;
    /// 回退到指定 transcript 消息；用户消息本身不保留。
    fn session_rewind(
        &self,
        _ctx: RequestContext,
        _params: SessionRewindParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        not_supported()
    }

    /// 分叉已有顶层会话：复制整段历史或截至指定消息的快照到独立新会话。
    fn session_fork(
        &self,
        _ctx: RequestContext,
        _params: SessionForkParams,
    ) -> ServiceFuture<'_, Result<SessionForkResult, RpcError>> {
        not_supported()
    }

    /// 向前滚：把最近一次回退截掉的尾部接回到指定条目。
    fn session_redo(
        &self,
        _ctx: RequestContext,
        _params: SessionRedoParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        not_supported()
    }

    /// 重新作答：把某个 `ask` 调用截回未回答状态并原样重放，新答案落库为其结果。
    fn session_reask(
        &self,
        _ctx: RequestContext,
        _params: SessionReaskParams,
    ) -> ServiceFuture<'_, Result<SessionLoadResult, RpcError>> {
        not_supported()
    }

    /// 释放会话常驻资源：不删除会话、不影响列表。
    fn session_unload(
        &self,
        ctx: RequestContext,
        params: SessionUnloadParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>>;

    /// 改标题；被他人持锁时回 [`crate::RpcErrorCode::SessionLocked`]。
    fn session_rename(
        &self,
        ctx: RequestContext,
        params: SessionRenameParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 用当前历史中的手动消息重生成标题，可与主提示并行。
    fn session_regenerate_title(
        &self,
        ctx: RequestContext,
        params: SessionRegenerateTitleParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>>;

    /// 删除会话；被他人持锁时回 [`crate::RpcErrorCode::SessionLocked`]。
    fn session_delete(
        &self,
        ctx: RequestContext,
        params: SessionDeleteParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>>;

    /// 强夺 / 释放锁；`force = false` 只释放本进程持有的锁。
    fn session_unlock(
        &self,
        ctx: RequestContext,
        params: SessionUnlockParams,
    ) -> ServiceFuture<'_, Result<Empty, RpcError>>;
    fn session_environment(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionEnvironmentParams,
    ) -> ServiceFuture<'_, Result<crate::SessionEnvironmentResult, RpcError>> {
        Box::pin(async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) })
    }

    /// 切换会话引擎；只在空白会话期允许，已有提示历史时回 `InvalidParams`；
    /// 被他人持锁时回 `SessionLocked`。
    fn session_set_engine(
        &self,
        ctx: RequestContext,
        params: SessionSetEngineParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 切换会话自主程度；随时可改，被他人持锁时回 `SessionLocked`。
    fn session_set_autonomy(
        &self,
        ctx: RequestContext,
        params: SessionSetAutonomyParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 进入 / 退出 plan 模式；被他人持锁时回 `SessionLocked`。
    fn session_plan_mode(
        &self,
        ctx: RequestContext,
        params: SessionPlanModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 实时切换 Plan 模式下的 Grill 访谈强度；运行中随时可改，被他人持锁时回 `SessionLocked`。
    fn session_set_grill(
        &self,
        ctx: RequestContext,
        params: SessionSetGrillParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 切换会话命令执行权限；被他人持锁时回 `SessionLocked`。
    fn session_set_permission(
        &self,
        ctx: RequestContext,
        params: SessionSetPermissionParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 查询当前目录生效的权限选项。
    fn session_permission_options(
        &self,
        _ctx: RequestContext,
        _params: SessionPermissionOptionsParams,
    ) -> ServiceFuture<'_, Result<SessionPermissionOptionsResult, RpcError>> {
        Box::pin(std::future::ready(Err(RpcError::of(
            crate::RpcErrorCode::NotSupported,
        ))))
    }
    /// 切换会话模型（按选择器）；被他人持锁时回 `SessionLocked`。
    ///
    /// 目标模型容不下当前上下文时按 [`SessionSetModelParams::overflow`] 处理。
    fn session_set_model(
        &self,
        ctx: RequestContext,
        params: SessionSetModelParams,
    ) -> ServiceFuture<'_, Result<SessionSetModelResult, RpcError>>;

    /// 开关会话 Fast Mode；随时可改，被他人持锁时回 `SessionLocked`。
    fn session_set_fast_mode(
        &self,
        ctx: RequestContext,
        params: SessionSetFastModeParams,
    ) -> ServiceFuture<'_, Result<SessionInfo, RpcError>>;

    /// 忽略并持久化静音某一波疑似降智提醒。
    fn session_dismiss_degradation(
        &self,
        ctx: RequestContext,
        params: SessionDismissDegradationParams,
    ) -> ServiceFuture<'_, Result<SessionDismissDegradationResult, RpcError>>;

    /// 查看或变更会话目标；目标活跃时每轮提示结束自动续跑，直到达成或被叫停。
    ///
    /// 目标相位与 armed 的变化经 [`crate::SessionUpdate::GoalChanged`] 推送；
    /// 每个自动续跑轮的消息经 [`crate::SessionUpdate::GoalRoundMessage`] 推送。
    fn session_goal(
        &self,
        ctx: RequestContext,
        params: SessionGoalParams,
    ) -> ServiceFuture<'_, Result<SessionGoalResult, RpcError>>;

    /// 批准待审或已归档的计划。
    fn session_plan_approve(
        &self,
        ctx: RequestContext,
        params: SessionPlanApproveParams,
    ) -> ServiceFuture<'_, Result<SessionPlanApproveResult, RpcError>>;

    /// 提交计划批注并生成修订提示。
    fn session_plan_revise(
        &self,
        ctx: RequestContext,
        params: SessionPlanReviseParams,
    ) -> ServiceFuture<'_, Result<SessionPlanReviseResult, RpcError>>;

    /// 计划版本与上一版的差异。
    fn session_plan_diff(
        &self,
        ctx: RequestContext,
        params: SessionPlanDiffParams,
    ) -> ServiceFuture<'_, Result<SessionPlanDiffResult, RpcError>>;

    fn session_plan_contract(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionPlanContractParams,
    ) -> ServiceFuture<'_, Result<crate::SessionPlanContractResult, RpcError>> {
        not_supported()
    }

    fn session_plan_review(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionPlanReviewParams,
    ) -> ServiceFuture<'_, Result<crate::PlanReviewSummary, RpcError>> {
        not_supported()
    }

    fn session_plan_review_cancel(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionPlanReviewCancelParams,
    ) -> ServiceFuture<'_, Result<crate::Empty, RpcError>> {
        not_supported()
    }

    fn session_plan_reviews(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionPlanReviewsParams,
    ) -> ServiceFuture<'_, Result<crate::SessionPlanReviewsResult, RpcError>> {
        not_supported()
    }

    /// 手动压缩会话上下文。
    fn session_compact(
        &self,
        ctx: RequestContext,
        params: SessionCompactParams,
    ) -> ServiceFuture<'_, Result<CompactResult, RpcError>>;

    /// 不调用模型，移除当前上下文已有的图片和音视频。
    fn session_shake_media(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionShakeMediaParams,
    ) -> ServiceFuture<'_, Result<crate::methods::SessionShakeMediaResult, RpcError>> {
        not_supported()
    }

    /// 当前会话下一轮请求的工具定义；与提示发送共用工具过滤逻辑。
    fn session_tools(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionToolsParams,
    ) -> ServiceFuture<'_, Result<Vec<crate::ToolDef>, RpcError>> {
        not_supported()
    }

    /// 估算当前会话上下文，并返回系统提示词、工具提示词与历史明细。
    fn session_context(
        &self,
        ctx: RequestContext,
        params: SessionContextParams,
    ) -> ServiceFuture<'_, Result<ContextUsageResult, RpcError>>;
    /// 读取当前上下文里的真实正文（系统提示片段、工具 schema、注入与转写消息）。
    fn session_context_content(
        &self,
        ctx: RequestContext,
        params: SessionContextContentParams,
    ) -> ServiceFuture<'_, Result<ContextContentResult, RpcError>>;
    /// 按需读取冻结上下文节点，文本按 UTF-8 字节分页。
    fn session_context_read(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionContextReadParams,
    ) -> ServiceFuture<'_, Result<crate::methods::ContextReadResult, RpcError>> {
        not_supported()
    }

    /// 释放只存在于内存的上下文视图。
    fn session_context_close(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionContextCloseParams,
    ) -> ServiceFuture<'_, Result<crate::methods::Empty, RpcError>> {
        not_supported()
    }

    /// 返回当前会话各模型的累计调用、token、缓存、思考与激活时间。
    fn session_usage(
        &self,
        _ctx: RequestContext,
        _params: SessionUsageParams,
    ) -> ServiceFuture<'_, Result<SessionUsageResult, RpcError>> {
        not_supported()
    }

    /// 返回用户侧工具统计便签（纯文本 + 结构化统计），不包含模型用量或会话身份。
    fn session_debug_info(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionDebugInfoParams,
    ) -> ServiceFuture<'_, Result<crate::SessionDebugInfoResult, RpcError>> {
        not_supported()
    }

    /// 将持久化会话历史脱敏后写入 Markdown，返回路径与正文。
    fn session_export(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionExportParams,
    ) -> ServiceFuture<'_, Result<crate::SessionExportResult, RpcError>> {
        not_supported()
    }

    /// 返回用户侧会话身份与存储便签（纯文本 + 结构化元数据），不包含工具或模型用量统计。
    fn session_inspect(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionInspectParams,
    ) -> ServiceFuture<'_, Result<crate::SessionInspectResult, RpcError>> {
        not_supported()
    }

    /// 手动执行命令，不调用模型；与提示共享会话繁忙和取消边界。
    fn session_bash(
        &self,
        _ctx: RequestContext,
        _params: crate::BashParams,
    ) -> ServiceFuture<'_, Result<crate::BashResult, RpcError>> {
        not_supported()
    }

    /// 执行一次提示：挂起到提示结束才返回，过程增量经 `session/update` 通知推送。
    ///
    /// 提示结束时必须自行 emit `prompt_finished`，且其 `message` / `finish_reason` /
    /// `usage` 与返回值一致（前端据此把流式内容替换为权威版本）。
    fn session_prompt(
        &self,
        ctx: RequestContext,
        params: PromptParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>>;

    /// 不追加任何用户消息，按会话现有上下文重跑一次提示。
    ///
    /// 与 [`Self::session_prompt`] 共用提示锁、取消令牌与 `prompt_started` /
    /// `prompt_finished` 更新；语义区别只在输入：不落库用户消息，直接把当前
    /// transcript 原样再请求一次模型。会话没有可重试的上下文时回
    /// [`crate::RpcErrorCode::InvalidParams`]。
    fn session_retry(
        &self,
        _ctx: RequestContext,
        _params: SessionRetryParams,
    ) -> ServiceFuture<'_, Result<PromptResult, RpcError>> {
        not_supported()
    }

    /// 在只读快照上跑一次旁路问答：不写会话、不抢主提示锁、不执行工具。
    ///
    /// 过程增量经 `session/update`（[`crate::SessionUpdate::BtwEvent`]）推送，正文以返回值为权威版本。实现必须尊重
    /// `ctx.cancel()`（定向取消与连接关闭共用它），被取消时返回部分结果。
    fn session_btw(
        &self,
        _ctx: RequestContext,
        _params: BtwParams,
    ) -> ServiceFuture<'_, Result<BtwResult, RpcError>> {
        not_supported()
    }
}

/// 一次请求的协议边界上下文，按值传入服务方法。
///
/// 连接级取消令牌、出站句柄与读循环准入凭据仅在协议边界使用；Core 托管的长操作
/// 受理后会取出准入凭据并转入独立的 `OperationContext`，不再持有发起连接的 `Traffic`。
#[derive(Clone)]
pub struct RequestContext {
    connection_id: u64,
    client: crate::methods::ClientInfo,
    updates: UpdateSink,
    requester: Requester,
    cancel: CancellationToken,
    admitted: Arc<Mutex<Option<AdmittedOperation>>>,
}

impl RequestContext {
    /// 协议层内部构造。
    pub(crate) fn new(
        connection_id: u64,
        client: crate::methods::ClientInfo,
        traffic: Arc<Traffic>,
        cancel: CancellationToken,
        admitted: Option<AdmittedOperation>,
    ) -> Self {
        Self {
            connection_id,
            client,
            updates: UpdateSink {
                traffic: Arc::clone(&traffic),
            },
            requester: Requester {
                traffic,
                cancel: cancel.clone(),
            },
            cancel,
            admitted: Arc::new(Mutex::new(admitted)),
        }
    }

    /// 复用连接与前端信息，但替换当前请求取消令牌。
    pub fn with_cancel(&self, cancel: CancellationToken) -> Self {
        Self {
            connection_id: self.connection_id,
            client: self.client.clone(),
            updates: self.updates.clone(),
            requester: Requester {
                traffic: Arc::clone(&self.requester.traffic),
                cancel: cancel.clone(),
            },
            cancel,
            admitted: Arc::clone(&self.admitted),
        }
    }

    /// 取出读循环提前登记的操作准入凭据；未调用此方法或未解除守卫时，凭据会在请求结束时自动释放占位。
    pub fn take_admitted(&self) -> Option<AdmittedOperation> {
        self.admitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// 连接号；由 Core 统一分配，用于能力、订阅与临时传输资源归属。
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// 发起本次请求的前端信息。
    pub fn client(&self) -> &crate::methods::ClientInfo {
        &self.client
    }

    /// 更新通知出口（仅协议边界或连接级独立传输任务消费）。
    pub fn updates(&self) -> UpdateSink {
        self.updates.clone()
    }

    /// 反向请求出口（协议层通用双向机制）。
    pub fn requester(&self) -> Requester {
        self.requester.clone()
    }

    /// 传输请求取消令牌：连接断开或 server 关闭时触发。
    pub fn cancel(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

/// 更新通知出口。
#[derive(Clone)]
pub struct UpdateSink {
    traffic: Arc<Traffic>,
}

impl UpdateSink {
    /// 等待连接关闭，供连接级临时资源回收使用。
    pub async fn closed(&self) {
        self.traffic.closed().cancelled().await;
    }

    /// 连接是否已关闭。
    pub fn is_closed(&self) -> bool {
        self.traffic.closed().is_cancelled()
    }

    /// 主动关闭底层连接（用于慢连接写入阻塞超时后强制断连）。
    pub fn close(&self) {
        self.traffic.close();
    }

    /// 推送一条带订阅封装的 `session/update` 通知。
    pub async fn emit(&self, params: SessionUpdateParams) -> Result<(), ProtocolError> {
        let value = SessionUpdateMethod::encode_params(params)
            .map_err(|error| ProtocolError::Encode(error.to_string()))?;
        self.traffic
            .send(Outbound::Notification(Notification::new(
                <SessionUpdateMethod as Method>::NAME,
                Some(value),
            )))
            .await
    }

    /// 推送一条任意服务端通知（如 `web/state_updated`、`mcp/status_updated`、`session/status_updated`）。
    pub async fn notify<M: crate::method::ServerNotification>(
        &self,
        params: M::Params,
    ) -> Result<(), ProtocolError> {
        let value =
            M::encode_params(params).map_err(|error| ProtocolError::Encode(error.to_string()))?;
        self.traffic
            .send(Outbound::Notification(Notification::new(
                <M as Method>::NAME,
                Some(value),
            )))
            .await
    }

    /// 非阻塞尝试入队一条高优先级服务端通知（如 `session/subscription_lagged`）。
    pub fn try_notify<M: crate::method::ServerNotification>(
        &self,
        params: M::Params,
    ) -> Result<(), ProtocolError> {
        let value =
            M::encode_params(params).map_err(|error| ProtocolError::Encode(error.to_string()))?;
        self.traffic
            .try_send(Outbound::Notification(Notification::new(
                <M as Method>::NAME,
                Some(value),
            )))
    }
}

/// 反向请求出口。
#[derive(Clone)]
pub struct Requester {
    traffic: Arc<Traffic>,
    cancel: CancellationToken,
}

impl Requester {
    /// 发起一次反向请求。
    pub async fn request<M: crate::method::ServerRequest>(
        &self,
        params: M::Params,
    ) -> Result<M::Result, RpcCallError> {
        self.traffic
            .reverse_request::<M>(params, &self.cancel)
            .await
    }
}
