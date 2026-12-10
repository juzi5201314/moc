use super::ServerDispatch;
use crate::connection::{params_from_value, value_from};
use crate::error::{RpcError, RpcErrorCode};
use crate::method::Method;
use crate::methods::*;
use crate::service::{AgentService, RequestContext};
use serde_json::Value;
use std::sync::Arc;

impl<S: AgentService> ServerDispatch<S> {
    /// 已握手连接的方法分发。
    pub(super) async fn route(
        self: &Arc<Self>,
        ctx: RequestContext,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, RpcError> {
        let service = &self.server.service;
        match method {
            <ClientUpdateCapabilities as Method>::NAME => {
                let params = params_from_value::<ClientUpdateCapabilities>(params)?;
                value_from(service.client_update_capabilities(ctx, params).await?)
            }
            <SessionAttach as Method>::NAME => {
                let params = params_from_value::<SessionAttach>(params)?;
                value_from(service.session_attach(ctx, params).await?)
            }
            <SessionDetach as Method>::NAME => {
                let params = params_from_value::<SessionDetach>(params)?;
                value_from(service.session_detach(ctx, params).await?)
            }
            <SessionInteractionReply as Method>::NAME => {
                let params = params_from_value::<SessionInteractionReply>(params)?;
                value_from(service.session_interaction_reply(ctx, params).await?)
            }
            <SkillsList as Method>::NAME => {
                let params = params_from_value::<SkillsList>(params)?;
                value_from(service.skills_list(ctx, params).await?)
            }
            <SkillsCompact as Method>::NAME => {
                let params = params_from_value::<SkillsCompact>(params)?;
                value_from(service.skills_compact(ctx, params).await?)
            }
            <SkillsCancel as Method>::NAME => {
                let params = params_from_value::<SkillsCancel>(params)?;
                value_from(service.skills_cancel(ctx, params).await?)
            }
            <ConfigManage as Method>::NAME => {
                let params = params_from_value::<ConfigManage>(params)?;
                value_from(service.config_manage(ctx, params).await?)
            }
            <SessionSteer as Method>::NAME => {
                let params = params_from_value::<SessionSteer>(params)?;
                value_from(service.session_steer(ctx, params).await?)
            }
            <SessionUnsteer as Method>::NAME => {
                let params = params_from_value::<SessionUnsteer>(params)?;
                value_from(service.session_unsteer(ctx, params).await?)
            }
            <ConfigGet as Method>::NAME => {
                let params = params_from_value::<ConfigGet>(params)?;
                value_from(service.config_get(ctx, params).await?)
            }
            <WebStateGet as Method>::NAME => {
                let params = params_from_value::<WebStateGet>(params)?;
                value_from(service.web_state(ctx, params).await?)
            }
            <WebStateSave as Method>::NAME => {
                let params = params_from_value::<WebStateSave>(params)?;
                value_from(service.web_state_save(ctx, params).await?)
            }
            <PluginList as Method>::NAME => {
                let params = params_from_value::<PluginList>(params)?;
                value_from(service.plugin_list(ctx, params).await?)
            }
            <PluginReload as Method>::NAME => {
                let params = params_from_value::<PluginReload>(params)?;
                value_from(service.plugin_reload(ctx, params).await?)
            }
            <PluginRunCommand as Method>::NAME => {
                let params = params_from_value::<PluginRunCommand>(params)?;
                value_from(service.plugin_run_command(ctx, params).await?)
            }
            <McpList as Method>::NAME => {
                let params = params_from_value::<McpList>(params)?;
                value_from(service.mcp_list(ctx, params).await?)
            }
            <McpReconnect as Method>::NAME => {
                let params = params_from_value::<McpReconnect>(params)?;
                value_from(service.mcp_reconnect(ctx, params).await?)
            }
            <BrowserProbe as Method>::NAME => {
                let params = params_from_value::<BrowserProbe>(params)?;
                value_from(service.browser_probe(ctx, params).await?)
            }
            <BrowserTest as Method>::NAME => {
                let params = params_from_value::<BrowserTest>(params)?;
                value_from(service.browser_test(ctx, params).await?)
            }
            <BrowserResetProfile as Method>::NAME => {
                let params = params_from_value::<BrowserResetProfile>(params)?;
                value_from(service.browser_reset_profile(ctx, params).await?)
            }
            <BrowserControl as Method>::NAME => {
                let params = params_from_value::<BrowserControl>(params)?;
                value_from(service.browser_control(ctx, params).await?)
            }
            <ResourceComplete as Method>::NAME => {
                let params = params_from_value::<ResourceComplete>(params)?;
                value_from(service.resource_complete(ctx, params).await?)
            }
            <ResourceInspect as Method>::NAME => {
                let params = params_from_value::<ResourceInspect>(params)?;
                value_from(service.resource_inspect(ctx, params).await?)
            }
            <ResourceList as Method>::NAME => {
                let params = params_from_value::<ResourceList>(params)?;
                value_from(service.resource_list(ctx, params).await?)
            }
            <ResourceRead as Method>::NAME => {
                let params = params_from_value::<ResourceRead>(params)?;
                value_from(service.resource_read(ctx, params).await?)
            }
            <ResourceWrite as Method>::NAME => {
                let params = params_from_value::<ResourceWrite>(params)?;
                value_from(service.resource_write(ctx, params).await?)
            }
            <FsListDir as Method>::NAME => {
                let params = params_from_value::<FsListDir>(params)?;
                value_from(service.fs_list_dir(ctx, params).await?)
            }
            <FsCreateDir as Method>::NAME => {
                let params = params_from_value::<FsCreateDir>(params)?;
                value_from(service.fs_create_dir(ctx, params).await?)
            }
            <FsReadFile as Method>::NAME => {
                let params = params_from_value::<FsReadFile>(params)?;
                value_from(service.fs_read_file(ctx, params).await?)
            }
            <FsWriteFile as Method>::NAME => {
                let params = params_from_value::<FsWriteFile>(params)?;
                value_from(service.fs_write_file(ctx, params).await?)
            }
            <FsCreateFile as Method>::NAME => {
                let params = params_from_value::<FsCreateFile>(params)?;
                value_from(service.fs_create_file(ctx, params).await?)
            }
            <FsRename as Method>::NAME => {
                let params = params_from_value::<FsRename>(params)?;
                value_from(service.fs_rename(ctx, params).await?)
            }
            <FsDelete as Method>::NAME => {
                let params = params_from_value::<FsDelete>(params)?;
                value_from(service.fs_delete(ctx, params).await?)
            }
            <ChartAnalyze as Method>::NAME => {
                let params = params_from_value::<ChartAnalyze>(params)?;
                value_from(service.chart_analyze(ctx, params).await?)
            }
            <WorkspaceGitBranch as Method>::NAME => {
                let params = params_from_value::<WorkspaceGitBranch>(params)?;
                value_from(service.workspace_git_branch(ctx, params).await?)
            }
            <WorkspaceGitBranches as Method>::NAME => {
                let params = params_from_value::<WorkspaceGitBranches>(params)?;
                value_from(service.workspace_git_branches(ctx, params).await?)
            }
            <WorkspaceGitSwitch as Method>::NAME => {
                let params = params_from_value::<WorkspaceGitSwitch>(params)?;
                value_from(service.workspace_git_switch(ctx, params).await?)
            }
            <SessionNew as Method>::NAME => {
                let params = params_from_value::<SessionNew>(params)?;
                value_from(service.session_new(ctx, params).await?)
            }
            <SessionList as Method>::NAME => {
                let params = params_from_value::<SessionList>(params)?;
                value_from(service.session_list(ctx, params).await?)
            }
            <SessionSearch as Method>::NAME => {
                let params = params_from_value::<SessionSearch>(params)?;
                value_from(service.session_search(ctx, params).await?)
            }
            <SessionLoad as Method>::NAME => {
                let params = params_from_value::<SessionLoad>(params)?;
                value_from(service.session_load(ctx, params).await?)
            }
            <SessionHistory as Method>::NAME => {
                let params = params_from_value::<SessionHistory>(params)?;
                value_from(service.session_history(ctx, params).await?)
            }
            <SessionLoadPage as Method>::NAME => {
                let params = params_from_value::<SessionLoadPage>(params)?;
                value_from(service.session_load_page(ctx, params).await?)
            }
            <SessionRewind as Method>::NAME => {
                let params = params_from_value::<SessionRewind>(params)?;
                value_from(service.session_rewind(ctx, params).await?)
            }
            <SessionRedo as Method>::NAME => {
                let params = params_from_value::<SessionRedo>(params)?;
                value_from(service.session_redo(ctx, params).await?)
            }
            <SessionReask as Method>::NAME => {
                let params = params_from_value::<SessionReask>(params)?;
                value_from(service.session_reask(ctx, params).await?)
            }
            <SessionUnload as Method>::NAME => {
                let params = params_from_value::<SessionUnload>(params)?;
                value_from(service.session_unload(ctx, params).await?)
            }
            <SessionRename as Method>::NAME => {
                let params = params_from_value::<SessionRename>(params)?;
                value_from(service.session_rename(ctx, params).await?)
            }
            <SessionRegenerateTitle as Method>::NAME => {
                let params = params_from_value::<SessionRegenerateTitle>(params)?;
                value_from(service.session_regenerate_title(ctx, params).await?)
            }
            <SessionDelete as Method>::NAME => {
                let params = params_from_value::<SessionDelete>(params)?;
                value_from(service.session_delete(ctx, params).await?)
            }
            <SessionUnlock as Method>::NAME => {
                let params = params_from_value::<SessionUnlock>(params)?;
                value_from(service.session_unlock(ctx, params).await?)
            }
            <SessionSetEngine as Method>::NAME => {
                let params = params_from_value::<SessionSetEngine>(params)?;
                value_from(service.session_set_engine(ctx, params).await?)
            }
            <SessionSetAutonomy as Method>::NAME => {
                let params = params_from_value::<SessionSetAutonomy>(params)?;
                value_from(service.session_set_autonomy(ctx, params).await?)
            }
            <SessionSetPermission as Method>::NAME => {
                let params = params_from_value::<SessionSetPermission>(params)?;
                value_from(service.session_set_permission(ctx, params).await?)
            }
            <SessionSetModel as Method>::NAME => {
                let params = params_from_value::<SessionSetModel>(params)?;
                value_from(service.session_set_model(ctx, params).await?)
            }
            <SessionSetFastMode as Method>::NAME => {
                let params = params_from_value::<SessionSetFastMode>(params)?;
                value_from(service.session_set_fast_mode(ctx, params).await?)
            }
            <SessionGoal as Method>::NAME => {
                let params = params_from_value::<SessionGoal>(params)?;
                value_from(service.session_goal(ctx, params).await?)
            }
            <SessionPlanMode as Method>::NAME => {
                let params = params_from_value::<SessionPlanMode>(params)?;
                value_from(service.session_plan_mode(ctx, params).await?)
            }
            <SessionPlanApprove as Method>::NAME => {
                let params = params_from_value::<SessionPlanApprove>(params)?;
                value_from(service.session_plan_approve(ctx, params).await?)
            }
            <SessionPlanRevise as Method>::NAME => {
                let params = params_from_value::<SessionPlanRevise>(params)?;
                value_from(service.session_plan_revise(ctx, params).await?)
            }
            <SessionPlanDiff as Method>::NAME => {
                let params = params_from_value::<SessionPlanDiff>(params)?;
                value_from(service.session_plan_diff(ctx, params).await?)
            }
            <SessionWorkflowActivate as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowActivate>(params)?;
                value_from(service.session_workflow_activate(ctx, params).await?)
            }
            <SessionWorkflowApprove as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowApprove>(params)?;
                value_from(service.session_workflow_approve(ctx, params).await?)
            }
            <SessionWorkflowRuns as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowRuns>(params)?;
                value_from(service.session_workflow_runs(ctx, params).await?)
            }
            <SessionWorkflowRun as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowRun>(params)?;
                value_from(service.session_workflow_run(ctx, params).await?)
            }
            <SessionWorkflowStop as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowRun>(params)?;
                value_from(service.session_workflow_stop(ctx, params).await?)
            }
            <SessionWorkflowResume as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowRun>(params)?;
                value_from(service.session_workflow_resume(ctx, params).await?)
            }
            <SessionWorkflowSetRoleModel as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowSetRoleModel>(params)?;
                value_from(service.session_workflow_set_role_model(ctx, params).await?)
            }
            <SessionWorkflowArtifact as Method>::NAME => {
                let params = params_from_value::<SessionWorkflowArtifact>(params)?;
                value_from(service.session_workflow_artifact(ctx, params).await?)
            }
            <SessionCompact as Method>::NAME => {
                let params = params_from_value::<SessionCompact>(params)?;
                value_from(service.session_compact(ctx, params).await?)
            }
            <SessionTools as Method>::NAME => {
                let params = params_from_value::<SessionTools>(params)?;
                value_from(service.session_tools(ctx, params).await?)
            }
            <SessionContext as Method>::NAME => {
                let params = params_from_value::<SessionContext>(params)?;
                value_from(service.session_context(ctx, params).await?)
            }
            <SessionContextContent as Method>::NAME => {
                let params = params_from_value::<SessionContextContent>(params)?;
                value_from(service.session_context_content(ctx, params).await?)
            }
            <SessionContextRead as Method>::NAME => {
                let params = params_from_value::<SessionContextRead>(params)?;
                value_from(service.session_context_read(ctx, params).await?)
            }
            <SessionContextClose as Method>::NAME => {
                let params = params_from_value::<SessionContextClose>(params)?;
                value_from(service.session_context_close(ctx, params).await?)
            }
            <SessionUsage as Method>::NAME => {
                let params = params_from_value::<SessionUsage>(params)?;
                value_from(service.session_usage(ctx, params).await?)
            }
            <SessionDebugInfo as Method>::NAME => {
                let params = params_from_value::<SessionDebugInfo>(params)?;
                value_from(service.session_debug_info(ctx, params).await?)
            }
            <SessionExport as Method>::NAME => {
                let params = params_from_value::<SessionExport>(params)?;
                value_from(service.session_export(ctx, params).await?)
            }
            <SessionInspect as Method>::NAME => {
                let params = params_from_value::<SessionInspect>(params)?;
                value_from(service.session_inspect(ctx, params).await?)
            }
            <SessionBash as Method>::NAME => {
                let params = params_from_value::<SessionBash>(params)?;
                value_from(service.session_bash(ctx, params).await?)
            }
            <SessionPrompt as Method>::NAME => {
                let params = params_from_value::<SessionPrompt>(params)?;
                value_from(service.session_prompt(ctx, params).await?)
            }
            <SessionRetry as Method>::NAME => {
                let params = params_from_value::<SessionRetry>(params)?;
                value_from(service.session_retry(ctx, params).await?)
            }
            <SessionBtw as Method>::NAME => {
                let params = params_from_value::<SessionBtw>(params)?;
                value_from(service.session_btw(ctx, params).await?)
            }
            <SessionBtwCancel as Method>::NAME => {
                let params = params_from_value::<SessionBtwCancel>(params)?;
                value_from(service.session_btw_cancel(ctx, params).await?)
            }
            <SessionCancel as Method>::NAME => {
                let params = params_from_value::<SessionCancel>(params)?;
                value_from(service.session_cancel(ctx, params).await?)
            }
            <SessionPause as Method>::NAME => {
                let params = params_from_value::<SessionPause>(params)?;
                value_from(service.session_pause(ctx, params).await?)
            }
            <AgentSpawn as Method>::NAME => {
                let params = params_from_value::<AgentSpawn>(params)?;
                value_from(service.agent_spawn(ctx, params).await?)
            }
            <AgentList as Method>::NAME => {
                let params = params_from_value::<AgentList>(params)?;
                value_from(service.agent_list(ctx, params).await?)
            }
            <AgentMessage as Method>::NAME => {
                let params = params_from_value::<AgentMessage>(params)?;
                value_from(service.agent_message(ctx, params).await?)
            }
            <AgentStop as Method>::NAME => {
                let params = params_from_value::<AgentStop>(params)?;
                value_from(service.agent_stop(ctx, params).await?)
            }
            <AgentRetry as Method>::NAME => {
                let params = params_from_value::<AgentRetry>(params)?;
                value_from(service.agent_retry(ctx, params).await?)
            }
            <AgentWait as Method>::NAME => {
                let params = params_from_value::<AgentWait>(params)?;
                value_from(service.agent_wait(ctx, params).await?)
            }
            <JobList as Method>::NAME => {
                let params = params_from_value::<JobList>(params)?;
                value_from(service.job_list(ctx, params).await?)
            }
            <JobReadOutput as Method>::NAME => {
                let params = params_from_value::<JobReadOutput>(params)?;
                value_from(service.job_output(ctx, params).await?)
            }
            <JobKill as Method>::NAME => {
                let params = params_from_value::<JobKill>(params)?;
                value_from(service.job_kill(ctx, params).await?)
            }
            <JobBackground as Method>::NAME => {
                let params = params_from_value::<JobBackground>(params)?;
                value_from(service.job_background(ctx, params).await?)
            }
            _ => Err(RpcError::of(RpcErrorCode::MethodNotFound)),
        }
    }
}
