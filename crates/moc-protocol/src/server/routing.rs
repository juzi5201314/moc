use std::cmp::Ordering;
use std::sync::Arc;

use serde_json::Value;

use super::ServerDispatch;
use crate::connection::{BoxFuture, params_from_value, value_from};
use crate::error::{RpcError, RpcErrorCode};
use crate::method::Method;
use crate::methods::*;
use crate::service::RequestContext;

type RouteFn =
    fn(&Arc<ServerDispatch>, RequestContext, Option<Value>) -> BoxFuture<Result<Value, RpcError>>;

/// 编译期字节序字符串比较（UTF-8 与 `str::cmp` 顺序完全一致）。
const fn cmp_str(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let len = if a.len() < b.len() { a.len() } else { b.len() };
    let mut i = 0;
    while i < len {
        if a[i] < b[i] {
            return Ordering::Less;
        }
        if a[i] > b[i] {
            return Ordering::Greater;
        }
        i += 1;
    }
    if a.len() < b.len() {
        Ordering::Less
    } else if a.len() > b.len() {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// 编译期对 `(方法名, 槽位号)` 静态路由索引做插入排序，并校验无重复方法名。
///
/// 该索引表完全与 `S: AgentService` 无关：全程序只在 `moc-protocol` 编译并存放一份，
/// 运行期通过非泛型二分查找 `lookup_route_slot` 定位槽位后直接调用对应叶函数指针，
/// 彻底拆解原 97 分支单函数巨型 `async` 状态机。
const fn sort_route_index<const N: usize>(names: [&'static str; N]) -> [(&'static str, usize); N] {
    let mut table = [("", 0usize); N];
    let mut i = 0;
    while i < N {
        table[i] = (names[i], i);
        i += 1;
    }
    let mut i = 1;
    while i < N {
        let mut j = i;
        while j > 0 {
            match cmp_str(table[j - 1].0, table[j].0) {
                Ordering::Greater => {
                    table.swap(j - 1, j);
                    j -= 1;
                }
                Ordering::Equal => panic!("duplicate RPC method in routing table"),
                Ordering::Less => break,
            }
        }
        i += 1;
    }
    table
}

macro_rules! define_routes {
    ( $( ($method:ty, $params_method:ty, $handler:ident, $service_fn:ident) ),* $(,)? ) => {
        const ROUTE_COUNT: usize = 0 $( + { let _ = stringify!($handler); 1 } )*;

        static ROUTE_INDEX: [(&'static str, usize); ROUTE_COUNT] = sort_route_index([
            $( <$method as Method>::NAME, )*
        ]);

        /// 非泛型 $O(\log N)$ 二分查找，将方法名映射为处理器槽位号。
        #[inline(never)]
        fn lookup_route_slot(method: &str) -> Option<usize> {
            ROUTE_INDEX
                .binary_search_by_key(&method, |&(name, _)| name)
                .ok()
                .map(|idx| ROUTE_INDEX[idx].1)
        }

        $(
            #[inline(never)]
            fn $handler(
                dispatch: &Arc<ServerDispatch>,
                ctx: RequestContext,
                params: Option<Value>,
            ) -> BoxFuture<Result<Value, RpcError>> {
                let dispatch = Arc::clone(dispatch);
                Box::pin(async move {
                    let params = params_from_value::<$params_method>(params)?;
                    value_from(dispatch.server.service.$service_fn(ctx, params).await?)
                })
            }
        )*

        impl ServerDispatch {
            const HANDLERS: [RouteFn; ROUTE_COUNT] = [
                $( $handler, )*
            ];

            /// 已握手连接的方法分发：非泛型编译期排序索引表 + 独立装箱叶函数。
            pub(super) fn route(
                self: &Arc<Self>,
                ctx: RequestContext,
                method: &str,
                params: Option<Value>,
            ) -> BoxFuture<Result<Value, RpcError>> {
                match lookup_route_slot(method) {
                    Some(slot) => Self::HANDLERS[slot](self, ctx, params),
                    None => Box::pin(std::future::ready(Err(RpcError::of(
                        RpcErrorCode::MethodNotFound,
                    )))),
                }
            }
        }
    };
}

define_routes![
    (
        ClientUpdateCapabilities,
        ClientUpdateCapabilities,
        handle_client_update_capabilities,
        client_update_capabilities
    ),
    (
        SessionDetach,
        SessionDetach,
        handle_session_detach,
        session_detach
    ),
    (
        SessionContinuationHold,
        SessionContinuationHold,
        handle_session_continuation_hold,
        session_continuation_hold
    ),
    (
        SessionQueue,
        SessionQueue,
        handle_session_queue,
        session_queue
    ),
    (
        SessionInteractionReply,
        SessionInteractionReply,
        handle_session_interaction_reply,
        session_interaction_reply
    ),
    (SkillsList, SkillsList, handle_skills_list, skills_list),
    (
        SkillsCompact,
        SkillsCompact,
        handle_skills_compact,
        skills_compact
    ),
    (
        SkillsCancel,
        SkillsCancel,
        handle_skills_cancel,
        skills_cancel
    ),
    (
        ConfigManage,
        ConfigManage,
        handle_config_manage,
        config_manage
    ),
    (
        SessionSteer,
        SessionSteer,
        handle_session_steer,
        session_steer
    ),
    (
        SessionUnsteer,
        SessionUnsteer,
        handle_session_unsteer,
        session_unsteer
    ),
    (ConfigGet, ConfigGet, handle_config_get, config_get),
    (ShellCheck, ShellCheck, handle_shell_check, shell_check),
    (WebStateGet, WebStateGet, handle_web_state, web_state),
    (
        WebStateSave,
        WebStateSave,
        handle_web_state_save,
        web_state_save
    ),
    (
        WebSessionMetaGet,
        WebSessionMetaGet,
        handle_web_session_meta,
        web_session_meta
    ),
    (
        WebSessionMetaPatch,
        WebSessionMetaPatch,
        handle_web_session_meta_patch,
        web_session_meta_patch
    ),
    (PluginList, PluginList, handle_plugin_list, plugin_list),
    (
        PluginReload,
        PluginReload,
        handle_plugin_reload,
        plugin_reload
    ),
    (
        PluginRunCommand,
        PluginRunCommand,
        handle_plugin_run_command,
        plugin_run_command
    ),
    (McpList, McpList, handle_mcp_list, mcp_list),
    (
        McpReconnect,
        McpReconnect,
        handle_mcp_reconnect,
        mcp_reconnect
    ),
    (
        BrowserProbe,
        BrowserProbe,
        handle_browser_probe,
        browser_probe
    ),
    (BrowserTest, BrowserTest, handle_browser_test, browser_test),
    (
        BrowserResetProfile,
        BrowserResetProfile,
        handle_browser_reset_profile,
        browser_reset_profile
    ),
    (
        BrowserControl,
        BrowserControl,
        handle_browser_control,
        browser_control
    ),
    (
        ResourceComplete,
        ResourceComplete,
        handle_resource_complete,
        resource_complete
    ),
    (
        ResourceInspect,
        ResourceInspect,
        handle_resource_inspect,
        resource_inspect
    ),
    (
        ResourceList,
        ResourceList,
        handle_resource_list,
        resource_list
    ),
    (
        ResourceListBatch,
        ResourceListBatch,
        handle_resource_list_batch,
        resource_list_batch
    ),
    (
        ResourceRead,
        ResourceRead,
        handle_resource_read,
        resource_read
    ),
    (
        ResourceWrite,
        ResourceWrite,
        handle_resource_write,
        resource_write
    ),
    (FsListDir, FsListDir, handle_fs_list_dir, fs_list_dir),
    (FsListDirs, FsListDirs, handle_fs_list_dirs, fs_list_dirs),
    (FsStat, FsStat, handle_fs_stat, fs_stat),
    (
        FsCreateDir,
        FsCreateDir,
        handle_fs_create_dir,
        fs_create_dir
    ),
    (FsReadFile, FsReadFile, handle_fs_read_file, fs_read_file),
    (
        FsWriteFile,
        FsWriteFile,
        handle_fs_write_file,
        fs_write_file
    ),
    (
        FsCreateFile,
        FsCreateFile,
        handle_fs_create_file,
        fs_create_file
    ),
    (FsRename, FsRename, handle_fs_rename, fs_rename),
    (FsDelete, FsDelete, handle_fs_delete, fs_delete),
    (
        ChartAnalyze,
        ChartAnalyze,
        handle_chart_analyze,
        chart_analyze
    ),
    (
        WorkspaceGitBranch,
        WorkspaceGitBranch,
        handle_workspace_git_branch,
        workspace_git_branch
    ),
    (
        WorkspaceGitBranches,
        WorkspaceGitBranches,
        handle_workspace_git_branches,
        workspace_git_branches
    ),
    (
        WorkspaceGitSwitch,
        WorkspaceGitSwitch,
        handle_workspace_git_switch,
        workspace_git_switch
    ),
    (
        WorkspaceWorktreeList,
        WorkspaceWorktreeList,
        handle_workspace_worktree_list,
        workspace_worktree_list
    ),
    (
        WorkspaceWorktreeOpen,
        WorkspaceWorktreeOpen,
        handle_workspace_worktree_open,
        workspace_worktree_open
    ),
    (
        WorkspaceWorktreePrepareAction,
        WorkspaceWorktreePrepareAction,
        handle_workspace_worktree_prepare_action,
        workspace_worktree_prepare_action
    ),
    (
        WorkspaceWorktreeClean,
        WorkspaceWorktreeClean,
        handle_workspace_worktree_clean,
        workspace_worktree_clean
    ),
    (
        WorkspaceWorktreeRecreate,
        WorkspaceWorktreeRecreate,
        handle_workspace_worktree_recreate,
        workspace_worktree_recreate
    ),
    (
        WorkspaceWorktreeRemove,
        WorkspaceWorktreeRemove,
        handle_workspace_worktree_remove,
        workspace_worktree_remove
    ),
    (
        WorkspaceSwarmCleanup,
        WorkspaceSwarmCleanup,
        handle_workspace_swarm_cleanup,
        workspace_swarm_cleanup
    ),
    (
        WorkspaceWorktreeGc,
        WorkspaceWorktreeGc,
        handle_workspace_worktree_gc,
        workspace_worktree_gc
    ),
    (SessionNew, SessionNew, handle_session_new, session_new),
    (SessionList, SessionList, handle_session_list, session_list),
    (
        SessionSearch,
        SessionSearch,
        handle_session_search,
        session_search
    ),
    (SessionLoad, SessionLoad, handle_session_load, session_load),
    (
        SessionHistory,
        SessionHistory,
        handle_session_history,
        session_history
    ),
    (
        SessionLoadPage,
        SessionLoadPage,
        handle_session_load_page,
        session_load_page
    ),
    (
        SessionRewind,
        SessionRewind,
        handle_session_rewind,
        session_rewind
    ),
    (SessionFork, SessionFork, handle_session_fork, session_fork),
    (SessionRedo, SessionRedo, handle_session_redo, session_redo),
    (
        SessionReask,
        SessionReask,
        handle_session_reask,
        session_reask
    ),
    (
        SessionUnload,
        SessionUnload,
        handle_session_unload,
        session_unload
    ),
    (
        SessionRename,
        SessionRename,
        handle_session_rename,
        session_rename
    ),
    (
        SessionRegenerateTitle,
        SessionRegenerateTitle,
        handle_session_regenerate_title,
        session_regenerate_title
    ),
    (
        SessionDelete,
        SessionDelete,
        handle_session_delete,
        session_delete
    ),
    (
        SessionUnlock,
        SessionUnlock,
        handle_session_unlock,
        session_unlock
    ),
    (
        SessionEnvironment,
        SessionEnvironment,
        handle_session_environment,
        session_environment
    ),
    (
        SessionSetEngine,
        SessionSetEngine,
        handle_session_set_engine,
        session_set_engine
    ),
    (
        SessionSetAutonomy,
        SessionSetAutonomy,
        handle_session_set_autonomy,
        session_set_autonomy
    ),
    (
        SessionSetPermission,
        SessionSetPermission,
        handle_session_set_permission,
        session_set_permission
    ),
    (
        SessionPermissionOptions,
        SessionPermissionOptions,
        handle_session_permission_options,
        session_permission_options
    ),
    (
        SessionSetModel,
        SessionSetModel,
        handle_session_set_model,
        session_set_model
    ),
    (
        SessionSetFastMode,
        SessionSetFastMode,
        handle_session_set_fast_mode,
        session_set_fast_mode
    ),
    (
        SessionDismissDegradation,
        SessionDismissDegradation,
        handle_session_dismiss_degradation,
        session_dismiss_degradation
    ),
    (SessionGoal, SessionGoal, handle_session_goal, session_goal),
    (BoostStart, BoostStart, handle_boost_start, boost_start),
    (
        BoostAbandon,
        BoostAbandon,
        handle_boost_abandon,
        boost_abandon
    ),
    (TurboStart, TurboStart, handle_turbo_start, turbo_start),
    (TurboView, TurboView, handle_turbo_view, turbo_view),
    (
        TurboControl,
        TurboControl,
        handle_turbo_control,
        turbo_control
    ),
    (SwarmStart, SwarmStart, handle_swarm_start, swarm_start),
    (
        SwarmControl,
        SwarmControl,
        handle_swarm_control,
        swarm_control
    ),
    (SwarmView, SwarmView, handle_swarm_view, swarm_view),
    (
        SwarmMessages,
        SwarmMessages,
        handle_swarm_messages,
        swarm_messages
    ),
    (
        SessionPlanMode,
        SessionPlanMode,
        handle_session_plan_mode,
        session_plan_mode
    ),
    (
        SessionSetGrill,
        SessionSetGrill,
        handle_session_set_grill,
        session_set_grill
    ),
    (
        SessionPlanApprove,
        SessionPlanApprove,
        handle_session_plan_approve,
        session_plan_approve
    ),
    (
        SessionPlanRevise,
        SessionPlanRevise,
        handle_session_plan_revise,
        session_plan_revise
    ),
    (
        SessionPlanContract,
        SessionPlanContract,
        handle_session_plan_contract,
        session_plan_contract
    ),
    (
        SessionPlanDiff,
        SessionPlanDiff,
        handle_session_plan_diff,
        session_plan_diff
    ),
    (
        SessionPlanReview,
        SessionPlanReview,
        handle_session_plan_review,
        session_plan_review
    ),
    (
        SessionPlanReviewCancel,
        SessionPlanReviewCancel,
        handle_session_plan_review_cancel,
        session_plan_review_cancel
    ),
    (
        SessionPlanReviews,
        SessionPlanReviews,
        handle_session_plan_reviews,
        session_plan_reviews
    ),
    (
        SessionCompact,
        SessionCompact,
        handle_session_compact,
        session_compact
    ),
    (
        SessionShakeMedia,
        SessionShakeMedia,
        handle_session_shake_media,
        session_shake_media
    ),
    (
        SessionTools,
        SessionTools,
        handle_session_tools,
        session_tools
    ),
    (
        SessionContext,
        SessionContext,
        handle_session_context,
        session_context
    ),
    (
        SessionContextContent,
        SessionContextContent,
        handle_session_context_content,
        session_context_content
    ),
    (
        SessionContextRead,
        SessionContextRead,
        handle_session_context_read,
        session_context_read
    ),
    (
        SessionContextClose,
        SessionContextClose,
        handle_session_context_close,
        session_context_close
    ),
    (
        SessionUsage,
        SessionUsage,
        handle_session_usage,
        session_usage
    ),
    (
        SessionDebugInfo,
        SessionDebugInfo,
        handle_session_debug_info,
        session_debug_info
    ),
    (
        SessionExport,
        SessionExport,
        handle_session_export,
        session_export
    ),
    (
        SessionInspect,
        SessionInspect,
        handle_session_inspect,
        session_inspect
    ),
    (SessionBash, SessionBash, handle_session_bash, session_bash),
    (
        SessionPrompt,
        SessionPrompt,
        handle_session_prompt,
        session_prompt
    ),
    (
        SessionRetry,
        SessionRetry,
        handle_session_retry,
        session_retry
    ),
    (SessionBtw, SessionBtw, handle_session_btw, session_btw),
    (
        SessionBtwCancel,
        SessionBtwCancel,
        handle_session_btw_cancel,
        session_btw_cancel
    ),
    (
        SessionCancel,
        SessionCancel,
        handle_session_cancel,
        session_cancel
    ),
    (
        SessionPause,
        SessionPause,
        handle_session_pause,
        session_pause
    ),
    (AgentSpawn, AgentSpawn, handle_agent_spawn, agent_spawn),
    (AgentList, AgentList, handle_agent_list, agent_list),
    (
        AgentMessage,
        AgentMessage,
        handle_agent_message,
        agent_message
    ),
    (AgentStop, AgentStop, handle_agent_stop, agent_stop),
    (AgentRetry, AgentRetry, handle_agent_retry, agent_retry),
    (AgentWait, AgentWait, handle_agent_wait, agent_wait),
    (JobList, JobList, handle_job_list, job_list),
    (JobReadOutput, JobReadOutput, handle_job_output, job_output),
    (JobKill, JobKill, handle_job_kill, job_kill),
    (
        JobBackground,
        JobBackground,
        handle_job_background,
        job_background
    ),
];
