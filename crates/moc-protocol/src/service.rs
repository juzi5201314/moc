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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use crate::connection::{Outbound, Traffic};
use crate::error::{ProtocolError, RpcCallError, RpcError};
use crate::message::Notification;
use crate::method::Method;
use crate::methods::{
    AgentListParams, AgentListResult, AgentMessageParams, AgentMessageResult, AgentSpawnParams,
    AgentSpawnResult, AgentStopParams, AgentStopResult, AgentWaitParams, AgentWaitResult,
    BrowserControlParams, BrowserControlResult, BrowserProbeParams, BrowserProbeResult,
    BrowserResetProfileParams, BrowserResetProfileResult, BrowserTestParams, BrowserTestResult,
    BtwParams, BtwResult, BtwUpdate, BtwUpdateMethod, BtwUpdateParams, ChartAnalyzeParams,
    ChartAnalyzeResult, CompactResult, ConfigGetParams, ConfigGetResult, ContextContentResult,
    ContextUsageResult, Empty, FsCreateDirParams, FsCreateDirResult, FsCreateFileParams,
    FsCreateFileResult, FsDeleteParams, FsListDirParams, FsListDirResult, FsReadFileParams,
    FsReadFileResult, FsRenameParams, FsRenameResult, FsWriteFileParams, FsWriteFileResult,
    InitializeParams, InitializeResult, JobListParams, JobListResult, JobOutputParams,
    JobOutputResult, JobResult, JobTarget, McpListParams, McpReconnectParams, McpStatusSnapshot,
    PermissionRequestParams, PermissionResult, PluginListParams, PluginListResult,
    PluginReloadParams, PluginReloadResult, PluginRunCommandParams, PluginRunCommandResult,
    PromptParams, PromptResult, ResourceCompleteParams, ResourceCompleteResult,
    ResourceInspectParams, ResourceInspectResult, ResourceListParams, ResourceListResult,
    ResourceReadParams, ResourceReadResult, SessionCompactParams, SessionContextContentParams,
    SessionContextParams, SessionDeleteParams, SessionGoalParams, SessionGoalResult, SessionInfo,
    SessionListParams, SessionListResult, SessionLoadPageParams, SessionLoadPageResult,
    SessionLoadParams, SessionLoadResult, SessionNewParams, SessionPlanApproveParams,
    SessionPlanApproveResult, SessionPlanDiffParams, SessionPlanDiffResult, SessionPlanModeParams,
    SessionPlanReviseParams, SessionPlanReviseResult, SessionReaskParams, SessionRedoParams,
    SessionRenameParams, SessionRetryParams, SessionRewindParams, SessionSearchParams,
    SessionSearchResult, SessionSetAutonomyParams, SessionSetEngineParams,
    SessionSetFastModeParams, SessionSetModelParams, SessionSetModelResult,
    SessionSetPermissionParams, SessionUnloadParams, SessionUnlockParams, SessionUpdateMethod,
    SessionUpdateParams, SessionUsageParams, SessionUsageResult, UnsteerParams, UnsteerResult,
    WebStateDocument, WebStateGetParams, WebStateSaveParams, WorkspaceGitBranchParams,
    WorkspaceGitBranchResult, WorkspaceGitBranchesParams, WorkspaceGitBranchesResult,
    WorkspaceGitSwitchParams, WorkspaceGitSwitchResult,
};

/// core 实现的接口：每方法一个 async 方法。
///
/// 用 Rust 2024 的 RPITIT（返回位置 impl Trait）而不是 `async-trait`：两者都要
/// `+ Send` 约束，但 RPITIT 不引入动态派发、不要求额外的 crate 依赖。
pub trait AgentService: Send + Sync + 'static {
    /// 握手：协商版本并登记前端能力。返回的 `protocol_version` 应当回当前版本。
    fn initialize(
        &self,
        ctx: RequestContext,
        params: InitializeParams,
    ) -> impl Future<Output = Result<InitializeResult, RpcError>> + Send;

    /// 只读配置：模型 / agent 候选集与默认值。
    fn config_get(
        &self,
        ctx: RequestContext,
        params: ConfigGetParams,
    ) -> impl Future<Output = Result<ConfigGetResult, RpcError>> + Send;

    /// 可选管理能力；不支持本地配置的嵌入式服务须明确拒绝，而非忽略写入。
    fn config_manage(
        &self,
        _ctx: RequestContext,
        _params: crate::ConfigAction,
    ) -> impl Future<Output = Result<crate::ConfigReply, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 手动维护技能摘要；草稿不需要真实会话。
    fn skills_compact(
        &self,
        _ctx: RequestContext,
        _params: crate::SkillsCompactParams,
    ) -> impl Future<Output = Result<crate::SkillsCompactResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 读取 webui 前端状态文档（`config_home()/web.toml`）。
    fn web_state(
        &self,
        _ctx: RequestContext,
        _params: WebStateGetParams,
    ) -> impl Future<Output = Result<WebStateDocument, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 以 `revision` 乐观锁写回 webui 前端状态文档。
    fn web_state_save(
        &self,
        _ctx: RequestContext,
        _params: WebStateSaveParams,
    ) -> impl Future<Output = Result<WebStateDocument, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_steer(
        &self,
        _ctx: RequestContext,
        _params: crate::SteerParams,
    ) -> impl Future<Output = Result<crate::SteerResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 撤回一条尚未写入会话的 steering 消息；不支持时明确拒绝。
    fn session_unsteer(
        &self,
        _ctx: RequestContext,
        _params: UnsteerParams,
    ) -> impl Future<Output = Result<UnsteerResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn agent_spawn(
        &self,
        _ctx: RequestContext,
        _params: AgentSpawnParams,
    ) -> impl Future<Output = Result<AgentSpawnResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn agent_list(
        &self,
        _ctx: RequestContext,
        _params: AgentListParams,
    ) -> impl Future<Output = Result<AgentListResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn agent_message(
        &self,
        _ctx: RequestContext,
        _params: AgentMessageParams,
    ) -> impl Future<Output = Result<AgentMessageResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn agent_stop(
        &self,
        _ctx: RequestContext,
        _params: AgentStopParams,
    ) -> impl Future<Output = Result<AgentStopResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn job_list(
        &self,
        _ctx: RequestContext,
        _params: JobListParams,
    ) -> impl Future<Output = Result<JobListResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn job_output(
        &self,
        _ctx: RequestContext,
        _params: JobOutputParams,
    ) -> impl Future<Output = Result<JobOutputResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 终止任务的进程组并等它退出。
    fn job_kill(
        &self,
        _ctx: RequestContext,
        _params: JobTarget,
    ) -> impl Future<Output = Result<JobResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 把前台任务转入后台；已在后台的任务原样返回。
    fn job_background(
        &self,
        _ctx: RequestContext,
        _params: JobTarget,
    ) -> impl Future<Output = Result<JobResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    // —— browser：探测、校验、Profile 重置与实时控制 ——

    fn browser_probe(
        &self,
        _ctx: RequestContext,
        _params: BrowserProbeParams,
    ) -> impl Future<Output = Result<BrowserProbeResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn browser_test(
        &self,
        _ctx: RequestContext,
        _params: BrowserTestParams,
    ) -> impl Future<Output = Result<BrowserTestResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn browser_reset_profile(
        &self,
        _ctx: RequestContext,
        _params: BrowserResetProfileParams,
    ) -> impl Future<Output = Result<BrowserResetProfileResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn browser_control(
        &self,
        _ctx: RequestContext,
        _params: BrowserControlParams,
    ) -> impl Future<Output = Result<BrowserControlResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn agent_wait(
        &self,
        _ctx: RequestContext,
        _params: AgentWaitParams,
    ) -> impl Future<Output = Result<AgentWaitResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    // —— workflow：会话激活、审批与 run 查询控制 ——

    fn session_workflow_activate(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowActivateParams,
    ) -> impl Future<Output = Result<crate::SessionInfo, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_approve(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowApproveParams,
    ) -> impl Future<Output = Result<crate::WorkflowAck, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_runs(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowRunsParams,
    ) -> impl Future<Output = Result<crate::SessionWorkflowRunsResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_run(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowRunParams,
    ) -> impl Future<Output = Result<crate::WorkflowRunSnapshot, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_stop(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowRunParams,
    ) -> impl Future<Output = Result<crate::WorkflowRunSummary, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_resume(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowRunParams,
    ) -> impl Future<Output = Result<crate::WorkflowRunSummary, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_set_role_model(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowSetRoleModelParams,
    ) -> impl Future<Output = Result<crate::WorkflowAck, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn session_workflow_artifact(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionWorkflowArtifactParams,
    ) -> impl Future<Output = Result<crate::WorkflowArtifactResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn plugin_list(
        &self,
        ctx: RequestContext,
        params: PluginListParams,
    ) -> impl Future<Output = Result<PluginListResult, RpcError>> + Send;

    fn plugin_run_command(
        &self,
        ctx: RequestContext,
        params: PluginRunCommandParams,
    ) -> impl Future<Output = Result<PluginRunCommandResult, RpcError>> + Send;

    /// 重新发现并加载插件；插件在本进程内被停用后靠它恢复。
    fn plugin_reload(
        &self,
        _ctx: RequestContext,
        _params: PluginReloadParams,
    ) -> impl Future<Output = Result<PluginReloadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 查询工作目录的 MCP server 状态快照（启动前与会话中均可调用）。
    fn mcp_list(
        &self,
        _ctx: RequestContext,
        _params: McpListParams,
    ) -> impl Future<Output = Result<McpStatusSnapshot, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 手动重连指定或全部已启用的 MCP server 并返回最新快照。
    fn mcp_reconnect(
        &self,
        _ctx: RequestContext,
        _params: McpReconnectParams,
    ) -> impl Future<Output = Result<McpStatusSnapshot, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    fn resource_complete(
        &self,
        _ctx: RequestContext,
        _params: ResourceCompleteParams,
    ) -> impl Future<Output = Result<ResourceCompleteResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 批量校验输入框引用 token；无效项为 `None`。
    fn resource_inspect(
        &self,
        _ctx: RequestContext,
        _params: ResourceInspectParams,
    ) -> impl Future<Output = Result<ResourceInspectResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 结构化列举会话虚拟空间的一层；`uri == ""` 列出各命名空间入口。
    fn resource_list(
        &self,
        _ctx: RequestContext,
        _params: ResourceListParams,
    ) -> impl Future<Output = Result<ResourceListResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 按 URI 读取资源内容；命名空间回 `-32602`。
    fn resource_read(
        &self,
        _ctx: RequestContext,
        _params: ResourceReadParams,
    ) -> impl Future<Output = Result<ResourceReadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 列出目录下的子目录，供前端选择工作目录。
    fn fs_list_dir(
        &self,
        _ctx: RequestContext,
        _params: FsListDirParams,
    ) -> impl Future<Output = Result<FsListDirResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 在指定目录下新建子目录，供前端的目录选择器建工作区。
    fn fs_create_dir(
        &self,
        _ctx: RequestContext,
        _params: FsCreateDirParams,
    ) -> impl Future<Output = Result<FsCreateDirResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 读取文件内容；二进制只回元信息，`max_bytes` 截断在字符边界。
    fn fs_read_file(
        &self,
        _ctx: RequestContext,
        _params: FsReadFileParams,
    ) -> impl Future<Output = Result<FsReadFileResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 覆盖写入已存在的普通文件；mtime 乐观锁冲突回 `-32016`。
    fn fs_write_file(
        &self,
        _ctx: RequestContext,
        _params: FsWriteFileParams,
    ) -> impl Future<Output = Result<FsWriteFileResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 在指定目录下新建空文件。
    fn fs_create_file(
        &self,
        _ctx: RequestContext,
        _params: FsCreateFileParams,
    ) -> impl Future<Output = Result<FsCreateFileResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 重命名或移动文件/目录；目标已存在时报错。
    fn fs_rename(
        &self,
        _ctx: RequestContext,
        _params: FsRenameParams,
    ) -> impl Future<Output = Result<FsRenameResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 把文件或目录整体移入系统回收站。
    fn fs_delete(
        &self,
        _ctx: RequestContext,
        _params: FsDeleteParams,
    ) -> impl Future<Output = Result<Empty, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 根据已有 Core 图表语义生成浏览器可消费的数据描述。
    fn chart_analyze(
        &self,
        _ctx: RequestContext,
        _params: ChartAnalyzeParams,
    ) -> impl Future<Output = Result<ChartAnalyzeResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 读取工作目录当前 Git 分支；不是仓库时返回空分支。
    fn workspace_git_branch(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitBranchParams,
    ) -> impl Future<Output = Result<WorkspaceGitBranchResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 列举工作目录所在 Git 仓库的分支与工作区状态。
    fn workspace_git_branches(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitBranchesParams,
    ) -> impl Future<Output = Result<WorkspaceGitBranchesResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 安全切换或新建并切换 Git 分支。
    fn workspace_git_switch(
        &self,
        _ctx: RequestContext,
        _params: WorkspaceGitSwitchParams,
    ) -> impl Future<Output = Result<WorkspaceGitSwitchResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 新建会话。
    fn session_new(
        &self,
        ctx: RequestContext,
        params: SessionNewParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 列出全部会话（按 `updated_at_ms` 降序）。
    fn session_list(
        &self,
        ctx: RequestContext,
        params: SessionListParams,
    ) -> impl Future<Output = Result<SessionListResult, RpcError>> + Send;

    /// 跨会话正文子串搜索：消息 `Text` 块的大小写不敏感匹配，按会话最近更新降序。
    fn session_search(
        &self,
        _ctx: RequestContext,
        _params: SessionSearchParams,
    ) -> impl Future<Output = Result<SessionSearchResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 冻结一页历史供分块读取；简单服务可以直接返回小页。
    fn session_history(
        &self,
        ctx: RequestContext,
        params: crate::methods::SessionHistoryParams,
    ) -> impl Future<Output = Result<crate::methods::SessionHistoryResult, RpcError>> + Send {
        async move {
            match params {
                crate::methods::SessionHistoryParams::Open { page } => {
                    Ok(crate::methods::SessionHistoryResult::Page {
                        page: Box::new(self.session_load_page(ctx, page).await?),
                    })
                }
                _ => Err(RpcError::of(crate::RpcErrorCode::NotSupported)),
            }
        }
    }

    /// 读取一页 transcript；大型完整结果使用 `session/history` 分块读取。
    fn session_load_page(
        &self,
        _ctx: RequestContext,
        _params: SessionLoadPageParams,
    ) -> impl Future<Output = Result<SessionLoadPageResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }
    /// 读取 transcript；`max_entries` 截断必须由 core 真正执行（`truncated` 是契约）。
    fn session_load(
        &self,
        ctx: RequestContext,
        params: SessionLoadParams,
    ) -> impl Future<Output = Result<SessionLoadResult, RpcError>> + Send;
    /// 回退到指定 transcript 消息；用户消息本身不保留。
    fn session_rewind(
        &self,
        _ctx: RequestContext,
        _params: SessionRewindParams,
    ) -> impl Future<Output = Result<SessionLoadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 向前滚：把最近一次回退截掉的尾部接回到指定条目。
    fn session_redo(
        &self,
        _ctx: RequestContext,
        _params: SessionRedoParams,
    ) -> impl Future<Output = Result<SessionLoadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 重新作答：把某个 `ask` 调用截回未回答状态并原样重放，新答案落库为其结果。
    fn session_reask(
        &self,
        _ctx: RequestContext,
        _params: SessionReaskParams,
    ) -> impl Future<Output = Result<SessionLoadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 释放会话常驻资源：不删除会话、不影响列表。
    fn session_unload(
        &self,
        ctx: RequestContext,
        params: SessionUnloadParams,
    ) -> impl Future<Output = Result<Empty, RpcError>> + Send;

    /// 改标题；被他人持锁时回 [`crate::RpcErrorCode::SessionLocked`]。
    fn session_rename(
        &self,
        ctx: RequestContext,
        params: SessionRenameParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 删除会话；被他人持锁时回 [`crate::RpcErrorCode::SessionLocked`]。
    fn session_delete(
        &self,
        ctx: RequestContext,
        params: SessionDeleteParams,
    ) -> impl Future<Output = Result<Empty, RpcError>> + Send;

    /// 强夺 / 释放锁；`force = false` 只释放本进程持有的锁。
    fn session_unlock(
        &self,
        ctx: RequestContext,
        params: SessionUnlockParams,
    ) -> impl Future<Output = Result<Empty, RpcError>> + Send;

    /// 切换会话引擎；只在空白会话期允许，已有提示历史时回 `InvalidParams`；
    /// 被他人持锁时回 `SessionLocked`。
    fn session_set_engine(
        &self,
        ctx: RequestContext,
        params: SessionSetEngineParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 切换会话自主程度；随时可改，被他人持锁时回 `SessionLocked`。
    fn session_set_autonomy(
        &self,
        ctx: RequestContext,
        params: SessionSetAutonomyParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 进入 / 退出 plan 模式；被他人持锁时回 `SessionLocked`。
    fn session_plan_mode(
        &self,
        ctx: RequestContext,
        params: SessionPlanModeParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 切换会话命令执行权限；被他人持锁时回 `SessionLocked`。
    fn session_set_permission(
        &self,
        ctx: RequestContext,
        params: SessionSetPermissionParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;
    /// 切换会话模型（按选择器）；被他人持锁时回 `SessionLocked`。
    ///
    /// 目标模型容不下当前上下文时按 [`SessionSetModelParams::overflow`] 处理。
    fn session_set_model(
        &self,
        ctx: RequestContext,
        params: SessionSetModelParams,
    ) -> impl Future<Output = Result<SessionSetModelResult, RpcError>> + Send;

    /// 开关会话 Fast Mode；随时可改，被他人持锁时回 `SessionLocked`。
    fn session_set_fast_mode(
        &self,
        ctx: RequestContext,
        params: SessionSetFastModeParams,
    ) -> impl Future<Output = Result<SessionInfo, RpcError>> + Send;

    /// 查看或变更会话目标；目标活跃时每轮提示结束自动续跑，直到达成或被叫停。
    ///
    /// 目标相位与 armed 的变化经 [`SessionUpdate::GoalChanged`] 推送；
    /// 每个自动续跑轮的消息经 [`SessionUpdate::GoalRoundMessage`] 推送。
    fn session_goal(
        &self,
        ctx: RequestContext,
        params: SessionGoalParams,
    ) -> impl Future<Output = Result<SessionGoalResult, RpcError>> + Send;

    /// 批准或拒绝已提交计划。
    fn session_plan_approve(
        &self,
        ctx: RequestContext,
        params: SessionPlanApproveParams,
    ) -> impl Future<Output = Result<SessionPlanApproveResult, RpcError>> + Send;

    /// 提交计划批注并生成修订提示。
    fn session_plan_revise(
        &self,
        ctx: RequestContext,
        params: SessionPlanReviseParams,
    ) -> impl Future<Output = Result<SessionPlanReviseResult, RpcError>> + Send;

    /// 计划版本与上一版的差异。
    fn session_plan_diff(
        &self,
        ctx: RequestContext,
        params: SessionPlanDiffParams,
    ) -> impl Future<Output = Result<SessionPlanDiffResult, RpcError>> + Send;

    /// 手动压缩会话上下文。
    fn session_compact(
        &self,
        ctx: RequestContext,
        params: SessionCompactParams,
    ) -> impl Future<Output = Result<CompactResult, RpcError>> + Send;

    /// 当前会话下一轮请求的工具定义；与提示发送共用工具过滤逻辑。
    fn session_tools(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionToolsParams,
    ) -> impl Future<Output = Result<Vec<moc_llm::ToolDef>, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 估算当前会话上下文，并返回系统提示词、工具提示词与历史明细。
    fn session_context(
        &self,
        ctx: RequestContext,
        params: SessionContextParams,
    ) -> impl Future<Output = Result<ContextUsageResult, RpcError>> + Send;
    /// 读取当前上下文里的真实正文（系统提示片段、工具 schema、注入与转写消息）。
    fn session_context_content(
        &self,
        ctx: RequestContext,
        params: SessionContextContentParams,
    ) -> impl Future<Output = Result<ContextContentResult, RpcError>> + Send;
    /// 按需读取冻结上下文节点，文本按 UTF-8 字节分页。
    fn session_context_read(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionContextReadParams,
    ) -> impl Future<Output = Result<crate::methods::ContextReadResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 释放只存在于内存的上下文视图。
    fn session_context_close(
        &self,
        _ctx: RequestContext,
        _params: crate::methods::SessionContextCloseParams,
    ) -> impl Future<Output = Result<crate::methods::Empty, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 返回当前会话各模型的累计调用、token、缓存、思考与激活时间。
    fn session_usage(
        &self,
        _ctx: RequestContext,
        _params: SessionUsageParams,
    ) -> impl Future<Output = Result<SessionUsageResult, RpcError>> + Send {
        async { Err(crate::RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 返回用户侧工具统计便签（纯文本 + 结构化统计），不包含模型用量或会话身份。
    fn session_debug_info(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionDebugInfoParams,
    ) -> impl Future<Output = Result<crate::SessionDebugInfoResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 将持久化会话历史脱敏后写入 Markdown，返回路径与正文。
    fn session_export(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionExportParams,
    ) -> impl Future<Output = Result<crate::SessionExportResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 返回用户侧会话身份与存储便签（纯文本 + 结构化元数据），不包含工具或模型用量统计。
    fn session_inspect(
        &self,
        _ctx: RequestContext,
        _params: crate::SessionInspectParams,
    ) -> impl Future<Output = Result<crate::SessionInspectResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 手动执行命令，不调用模型；与提示共享会话繁忙和取消边界。
    fn session_bash(
        &self,
        _ctx: RequestContext,
        _params: crate::BashParams,
    ) -> impl Future<Output = Result<crate::BashResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 跑一次提示 agent 工作：挂到本次提示结束才返回，过程增量走 `session/update` 通知。
    ///
    /// 提示结束时必须自行 emit `prompt_finished`，且其 `message` / `finish_reason` /
    /// `usage` 与返回值一致（前端据此把流式内容替换为权威版本）。
    fn session_prompt(
        &self,
        ctx: RequestContext,
        params: PromptParams,
    ) -> impl Future<Output = Result<PromptResult, RpcError>> + Send;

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
    ) -> impl Future<Output = Result<PromptResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }

    /// 在只读快照上跑一次旁路问答：不写会话、不抢主提示锁、不执行工具。
    ///
    /// 过程增量走 `session/btw_update`，正文以返回值为权威版本。实现必须尊重
    /// `ctx.cancel()`（定向取消与连接关闭共用它），被取消时返回部分结果。
    fn session_btw(
        &self,
        _ctx: RequestContext,
        _params: BtwParams,
    ) -> impl Future<Output = Result<BtwResult, RpcError>> + Send {
        async { Err(RpcError::of(crate::RpcErrorCode::NotSupported)) }
    }
}

/// 一次请求的上下文，按值传入服务方法。
///
/// 全部字段都是廉价克隆的句柄，因此可以直接搬进 core 自己的任务里。
#[derive(Clone)]
pub struct RequestContext {
    connection_id: u64,
    client: crate::methods::ClientInfo,
    updates: UpdateSink,
    requester: Requester,
    cancel: CancellationToken,
    prompts: Arc<Mutex<HashMap<String, Arc<CancellationToken>>>>,
}

/// 脱离 RPC 的提示登记守卫，任务结束或被丢弃时自动摘除自己的取消令牌。
#[must_use]
pub struct DetachedPromptGuard {
    prompts: Arc<Mutex<HashMap<String, Arc<CancellationToken>>>>,
    session_id: String,
    cancel: Arc<CancellationToken>,
}

impl Drop for DetachedPromptGuard {
    fn drop(&mut self) {
        let mut prompts = self.prompts.lock().unwrap_or_else(PoisonError::into_inner);
        // 后续提示可能已接力登记，迟到的收尾只能摘除自己，不能误删新令牌。
        if prompts
            .get(&self.session_id)
            .is_some_and(|cancel| Arc::ptr_eq(cancel, &self.cancel))
        {
            prompts.remove(&self.session_id);
        }
    }
}

impl RequestContext {
    /// 协议层内部构造。
    pub(crate) fn new(
        connection_id: u64,
        client: crate::methods::ClientInfo,
        traffic: Arc<Traffic>,
        cancel: CancellationToken,
        prompts: Arc<Mutex<HashMap<String, Arc<CancellationToken>>>>,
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
                interactions: None,
            },
            cancel,
            prompts,
        }
    }

    /// 复用连接与前端信息，但替换当前操作取消令牌；core 内部用于脱离父请求的子代理。
    pub fn with_cancel(&self, cancel: CancellationToken) -> Self {
        Self {
            connection_id: self.connection_id,
            client: self.client.clone(),
            updates: self.updates.clone(),
            requester: Requester {
                traffic: Arc::clone(&self.requester.traffic),
                cancel: cancel.clone(),
                interactions: self.requester.interactions.clone(),
            },
            cancel,
            prompts: Arc::clone(&self.prompts),
        }
    }

    /// 登记脱离 RPC 的提示，让 `session/cancel` 能取消它。
    ///
    /// 调用方必须先取得该会话的提示锁，再登记，并持有返回的守卫直到提示函数结束；
    /// 拿不到锁的任务不得触碰注册表。锁内可直接覆盖已结束提示的残留条目，
    /// 旧守卫按令牌身份清理，不会误删接力提示的登记。
    pub fn claim_detached_prompt(
        &self,
        session_id: String,
        cancel: Arc<CancellationToken>,
    ) -> DetachedPromptGuard {
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session_id.clone(), Arc::clone(&cancel));
        DetachedPromptGuard {
            prompts: Arc::clone(&self.prompts),
            session_id,
            cancel,
        }
    }

    /// 仅观察本次上下文里的用户提问/授权等待；不改变线上协议或请求取消语义。
    pub fn with_interaction_observer(
        mut self,
        observer: tokio::sync::mpsc::UnboundedSender<(bool, tokio::time::Instant)>,
    ) -> Self {
        self.requester.interactions = Some(observer);
        self
    }

    /// 连接号；用于日志关联（前端侧恒为 `0`）。
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// 发起本次请求的前端信息。
    pub fn client(&self) -> &crate::methods::ClientInfo {
        &self.client
    }

    /// 更新通知出口。
    pub fn updates(&self) -> UpdateSink {
        self.updates.clone()
    }

    /// 反向请求出口。
    pub fn requester(&self) -> Requester {
        self.requester.clone()
    }

    /// 取消令牌：任一条取消路径触发（前端 `session/cancel`、连接断开、server 关闭）。
    pub fn cancel(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// 向发起该请求的前端要一次授权。
    ///
    /// 等价于 `requester().request::<SessionRequestPermission>(params)`；独立成方法
    /// 是因为这是 core 最常用的反向请求。前端未注册处理器、连接断开、提示被取消时
    /// 都以 `Err` 返回，core 应当按「未授权」处理。
    pub async fn ask_permission(
        &self,
        params: PermissionRequestParams,
    ) -> Result<PermissionResult, RpcCallError> {
        self.requester
            .request::<crate::methods::SessionRequestPermission>(params)
            .await
    }
}

/// 更新通知出口。
///
/// 出站队列满时 `emit` 会 `await`：背压直接传回 core 的 LLM 流读取，天然限速，
/// 不会在协议层堆出无界缓冲。连接已死时返回 [`ProtocolError::ConnectionClosed`]，
/// core 据此中止本次提示。
#[derive(Clone)]
pub struct UpdateSink {
    traffic: Arc<Traffic>,
}

impl UpdateSink {
    /// 等待连接关闭，供连接级临时资源回收使用。
    pub async fn closed(&self) {
        self.traffic.closed().cancelled().await;
    }

    /// 推送一条 `session/update` 通知。
    pub async fn emit(
        &self,
        session_id: impl Into<String>,
        update: crate::methods::SessionUpdate,
    ) -> Result<(), ProtocolError> {
        let params = SessionUpdateParams {
            session_id: session_id.into(),
            update,
        };
        let value = SessionUpdateMethod::encode_params(params)
            .map_err(|error| ProtocolError::Encode(error.to_string()))?;
        self.traffic
            .send(Outbound::Notification(Notification::new(
                <SessionUpdateMethod as Method>::NAME,
                Some(value),
            )))
            .await
    }

    /// 推送一条 `session/btw_update` 通知。
    ///
    /// 与 [`UpdateSink::emit`] 分开方法名，避免旁路增量误进主转写 reducer；
    /// 背压与连接关闭语义完全相同。
    pub async fn emit_btw(
        &self,
        session_id: impl Into<String>,
        request_id: u64,
        update: BtwUpdate,
    ) -> Result<(), ProtocolError> {
        let params = BtwUpdateParams {
            session_id: session_id.into(),
            request_id,
            update,
        };
        let value = BtwUpdateMethod::encode_params(params)
            .map_err(|error| ProtocolError::Encode(error.to_string()))?;
        self.traffic
            .send(Outbound::Notification(Notification::new(
                <BtwUpdateMethod as Method>::NAME,
                Some(value),
            )))
            .await
    }

    /// 推送一条任意服务端通知（如 `web/state_updated`）。
    ///
    /// `emit`/`emit_btw` 是转写高频路径的具名特化；低频通知走这里，
    /// 背压与连接关闭语义完全相同。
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
}

/// 反向请求出口。
#[derive(Clone)]
pub struct Requester {
    traffic: Arc<Traffic>,
    cancel: CancellationToken,
    interactions: Option<tokio::sync::mpsc::UnboundedSender<(bool, tokio::time::Instant)>>,
}

struct InteractionWait<'a>(
    Option<&'a tokio::sync::mpsc::UnboundedSender<(bool, tokio::time::Instant)>>,
);

impl Drop for InteractionWait<'_> {
    fn drop(&mut self) {
        if let Some(observer) = self.0 {
            let _ = observer.send((false, tokio::time::Instant::now()));
        }
    }
}

impl Requester {
    /// 发起一次反向请求。
    ///
    /// - 客户端回错（如未注册处理器时的 `-32601`）→ [`RpcCallError::Rpc`]。
    /// - 提示被取消、连接关闭、前端始终不回 → [`RpcCallError::Cancelled`]。
    pub async fn request<M: crate::method::ServerRequest>(
        &self,
        params: M::Params,
    ) -> Result<M::Result, RpcCallError> {
        let observer = self.interactions.as_ref().filter(|_| {
            matches!(
                M::NAME,
                "session/request_ask" | "session/request_permission"
            )
        });
        if let Some(observer) = observer {
            let _ = observer.send((true, tokio::time::Instant::now()));
        }
        let _waiting = InteractionWait(observer);
        self.traffic
            .reverse_request::<M>(params, &self.cancel)
            .await
    }
}
