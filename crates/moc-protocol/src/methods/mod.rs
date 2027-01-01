//! 方法契约集合：标记类型、方法名常量与 DTO。
//!
//! 完整方法索引、方向与线上 DTO 定义以 `protocol.schema.json` 为准（由
//! `tests/protocol_schema.rs` 与源码双向核对）。
//!
//! - **客户端请求（C→S）**：握手与保活（[`initialize`]）、会话管理与配置（[`session`] /
//!   [`config`] / [`management`] / [`lifecycle`]）、提示与旁路（[`prompt`] / [`btw`] /
//!   [`bash`] / [`plan`]）、代理编排（[`agent`] / [`boost`] / [`swarm`] / [`job`]）、工具与外部资源
//!   （[`fs`] / [`resources`] / [`workspace`] / [`mcp`] / [`plugin`] / [`skills`] /
//!   [`browser`] / [`chart`] / [`history`] / [`web`]）。
//! - **服务端通知（S→C）**：[`update::SessionUpdateMethod`]（含 [`update::SessionUpdate::BtwEvent`]
//!   以及权限确认/提问事件，后者由 [`lifecycle::SessionInteractionReply`] 结算）、
//!   [`lifecycle::SessionSubscriptionLagged`]、[`lifecycle::SessionStatusUpdated`]、
//!   [`management::PricingUpdated`]、[`management::StorageUsage`]、[`mcp::McpStatusUpdated`]、
//!   [`skills::SkillsProgress`] / [`skills::SkillsChanged`]、
//!   [`web::WebStateUpdated`]。
//!
//! 方向隔离是强制的：服务端收到非客户端请求方法（如 `session/update`）或未知方法名，
//! 一律返回 [`crate::RpcErrorCode::MethodNotFound`]。

pub mod agent;
pub mod ask;
pub mod bash;
pub mod boost;
pub use boost::*;
pub mod turbo;
pub use turbo::*;
pub mod browser;
pub mod btw;
pub mod chart;
pub mod config;
pub mod diff;
pub mod fs;
pub mod history;
pub mod initialize;
pub mod job;
pub mod lifecycle;
pub mod management;
pub mod mcp;
pub mod permission;
pub mod plan;
pub mod plan_contract;
pub use plan_contract::*;
pub mod plan_review;
pub use plan_review::*;
pub mod plugin;
pub mod prompt;
pub mod queue;
pub mod resources;
pub mod session;
pub mod skills;
pub mod swarm;
pub(crate) mod tagged_de;
pub mod todo;
pub mod update;
pub mod web;
pub mod workspace;
pub mod worktree;
pub use worktree::*;

use serde::{Deserialize, Serialize};

pub use session::{
    SessionDebugInfo, SessionDebugInfoParams, SessionDebugInfoResult, SessionInspect,
    SessionInspectGroup, SessionInspectParams, SessionInspectResult, SessionLogState,
    SessionSpaceStats, ToolUsageCounts, ToolUsageRow,
};
pub use session::{SessionExport, SessionExportParams, SessionExportResult};

pub use agent::{
    AgentActivitySnapshot, AgentInfo, AgentList, AgentListParams, AgentListResult, AgentMessage,
    AgentMessageMeta, AgentMessageOutcome, AgentMessageParams, AgentMessageReceipt,
    AgentMessageResult, AgentProgressEvent, AgentProgressSnapshot, AgentResultMeta, AgentRetry,
    AgentRetryParams, AgentRetryResult, AgentRole, AgentSpawn, AgentSpawnParams, AgentSpawnResult,
    AgentStatus, AgentStop, AgentStopParams, AgentStopResult, AgentWait, AgentWaitEntry,
    AgentWaitParams, AgentWaitResult, SuspendReasonKind, ToolProgressRow,
};
pub use ask::{AskAnswer, AskOption, AskParams, AskQuestion, AskResult};
pub use bash::{BashCommand, BashParams, BashResult, SessionBash};
pub use browser::{
    BrowserActionHint, BrowserCandidateInfo, BrowserControl, BrowserControlAction,
    BrowserControlMode, BrowserControlParams, BrowserControlResult, BrowserCursorState,
    BrowserLoadError, BrowserOrigin, BrowserPageTheme, BrowserProbe, BrowserProbeParams,
    BrowserProbeResult, BrowserResetProfile, BrowserResetProfileParams, BrowserResetProfileResult,
    BrowserScrollDirection, BrowserSecurityLevel, BrowserStateSnapshot, BrowserTabInfo,
    BrowserTabOwner, BrowserTest, BrowserTestParams, BrowserTestResult, BrowserWslMode,
};
pub use btw::{
    BtwCancelParams, BtwCancelResult, BtwExchange, BtwParams, BtwResult, BtwUpdate,
    MAX_BTW_HISTORY_TURNS, SessionBtw, SessionBtwCancel,
};
pub use chart::{ChartAnalyze, ChartAnalyzeParams, ChartAnalyzeResult};
pub use config::{
    AgentProfile, ConfigGet, ConfigGetParams, ConfigGetResult, FusionPair, ModelInfo, ModelInput,
    ModelPricing, PricingOrigin, ShellCheck, ShellCheckParams, ShellCheckResult, ShellCheckStatus,
    ShellReport,
};
pub use diff::{
    DiffHunk, DiffLine, DiffLineKind, LineChange, ToolDiff, ToolFileDiff, build_hunks,
    build_hunks_from_changes,
};
pub use fs::{
    FS_BATCH_MAX_ITEMS, FS_LIST_DIR_MAX_ENTRIES, FS_READ_FILE_DEFAULT_MAX_BYTES,
    FS_READ_FILE_MAX_BYTES, FsCreateDir, FsCreateDirParams, FsCreateDirResult, FsCreateFile,
    FsCreateFileParams, FsCreateFileResult, FsDelete, FsDeleteParams, FsDirEntry, FsEntryKind,
    FsFileEncoding, FsListDir, FsListDirBatchItem, FsListDirParams, FsListDirResult, FsListDirs,
    FsListDirsParams, FsListDirsResult, FsReadFile, FsReadFileParams, FsReadFileResult, FsRename,
    FsRenameParams, FsRenameResult, FsStat, FsStatItem, FsStatParams, FsStatResult, FsWriteFile,
    FsWriteFileParams, FsWriteFileResult,
};
pub use history::{
    ChatHistoryPreview, HistoryChildChange, HistoryChildGroup, HistoryChildPreview,
    HistoryFileStat, HistoryResultStat, HistoryTurnOutline, HistoryView, HistoryViewTarget,
    HistoryWork, HistoryWorkChange, SessionHistory, SessionHistoryParams, SessionHistoryResult,
};
pub use initialize::{
    ClientCapabilities, ClientInfo, EmptyParams, Initialize, InitializeParams, InitializeResult,
    Ping, PingResult, ServerCapabilities, ServerInfo, StartupTip, StartupTipAction,
};
pub use job::{
    JobBackground, JobInfo, JobKill, JobLifecycle, JobList, JobListParams, JobListResult,
    JobOrigin, JobOutputParams, JobOutputResult, JobReadOutput, JobResult, JobStatus, JobTarget,
};
pub use lifecycle::{
    BtwTurnSnapshot, BtwTurnStatus, ClientUpdateCapabilities, ClientUpdateCapabilitiesParams,
    HistoryResetReason, InteractionAnswer, InteractionPayload, InteractionResolution,
    LiveAssistantBlock, LiveGuardNotice, LiveOperationSnapshot, LiveProviderWait, LiveRetryNotice,
    LiveToolSnapshot, LiveToolStatus, OperationKind, OperationOutcomeSummary, OperationPhase,
    PendingInteraction, ProviderWaitKind, RecoverableWorkSummary, SessionActivityKind,
    SessionAttach, SessionAttachMode, SessionAttachParams, SessionAttachResult,
    SessionAttachSnapshotPayload, SessionContinuationHold, SessionContinuationHoldParams,
    SessionDetach, SessionDetachParams, SessionInteractionReply, SessionInteractionReplyParams,
    SessionInteractionReplyResult, SessionOutcomeStatus, SessionRunState, SessionSnapshot,
    SessionStatusSummary, SessionStatusUpdated, SessionSubscriptionLagged,
    SessionSubscriptionLaggedParams, SessionSwarmStatus, SessionWaitingKind, SkillsCompactSnapshot,
    SkillsCompactStatePhase,
};
pub use management::{
    CatalogModel, ChoiceOption, ConfigAction, ConfigField, ConfigManage, ConfigReply, ConfigScope,
    DecisionSample, DecisionTestResult, ExecutableKind, FieldKind, MaintenanceReport,
    PricingCandidate, PricingCatalogStatus, PricingSourceStatus, PricingUpdated,
    ProviderTestResult, SessionSteer, SessionStorage, SessionUnsteer, SettingsDocument,
    ShellTestResult, SteerParams, SteerResult, StorageGroup, StorageKind, StorageReport,
    StorageSample, StorageUsage, UnpricedModelInfo, UnsteerParams, UnsteerResult,
};
pub use mcp::{
    McpList, McpListParams, McpReconnect, McpReconnectParams, McpServerInfo, McpServerPhase,
    McpStatusSnapshot, McpStatusUpdated,
};
pub use permission::{
    PermissionDetails, PermissionOption, PermissionOptionKind, PermissionRequestParams,
    PermissionResult, PermissionScope, PermissionSpanTarget, PermissionTextSpan, command_options,
    command_options_with_scopes, dangerous_options, dangerous_options_with_scopes, default_options,
    path_options, path_options_with_scopes,
};
pub use plan::{
    GrillDecision, GrillIntensity, PlanAction, PlanAnnotation, PlanInfo, PlanStatus,
    SessionPlanApprove, SessionPlanApproveParams, SessionPlanApproveResult, SessionPlanDiff,
    SessionPlanDiffParams, SessionPlanDiffResult, SessionPlanMode, SessionPlanModeParams,
    SessionPlanRevise, SessionPlanReviseParams, SessionPlanReviseResult, SessionSetGrill,
    SessionSetGrillParams,
};
pub use plugin::{
    PluginCommandInfo, PluginInfo, PluginList, PluginListParams, PluginListResult, PluginReload,
    PluginReloadParams, PluginReloadResult, PluginRunCommand, PluginRunCommandParams,
    PluginRunCommandResult, PluginToolInfo,
};
pub use prompt::{
    InputPart, PromptMode, PromptParams, PromptResult, SessionCancel, SessionCancelParams,
    SessionCancelResult, SessionPause, SessionPauseParams, SessionPauseResult, SessionPrompt,
    SessionRetry, SessionRetryParams,
};
pub use queue::*;
pub use resources::{
    ResourceCandidate, ResourceComplete, ResourceCompleteParams, ResourceCompleteResult,
    ResourceInspect, ResourceInspectParams, ResourceInspectResult, ResourceList, ResourceListBatch,
    ResourceListBatchItem, ResourceListBatchParams, ResourceListBatchResult, ResourceListEntry,
    ResourceListParams, ResourceListResult, ResourceRead, ResourceReadParams, ResourceReadResult,
    ResourceRefInfo, ResourceWrite, ResourceWriteParams, ResourceWriteResult,
};
pub use session::ContextCompaction;
pub use session::{
    ApprovalSummary, CompactResult, CompactStage, ContextContentResult, ContextContentSection,
    ContextReadResult, ContextUsageResult, ContextUsageSection, DegradationNoticeInfo,
    FailureCategory, FailurePhase, GoalAction, GoalBlockReason, GoalPhase, GoalRoundMeta, GoalView,
    ModelSwitchOverflow, ModelUsageSummary, PromptFailure, ReminderItem, ReminderStamp,
    ResponseMeta, SandboxModeOption, SessionAutonomy, SessionCompact, SessionCompactParams,
    SessionContext, SessionContextClose, SessionContextCloseParams, SessionContextContent,
    SessionContextContentParams, SessionContextParams, SessionContextRead,
    SessionContextReadParams, SessionDelete, SessionDeleteParams, SessionDismissDegradation,
    SessionDismissDegradationParams, SessionDismissDegradationResult, SessionEngine,
    SessionEnvironment, SessionEnvironmentParams, SessionEnvironmentResult, SessionFork,
    SessionForkParams, SessionForkResult, SessionGoal, SessionGoalParams, SessionGoalResult,
    SessionInfo, SessionList, SessionListParams, SessionListResult, SessionLoad, SessionLoadPage,
    SessionLoadPageParams, SessionLoadPageResult, SessionLoadParams, SessionLoadResult,
    SessionLockInfo, SessionModelOverflowAction, SessionNew, SessionNewParams, SessionPermission,
    SessionPermissionOptions, SessionPermissionOptionsParams, SessionPermissionOptionsResult,
    SessionReask, SessionReaskParams, SessionRedo, SessionRedoParams, SessionRegenerateTitle,
    SessionRegenerateTitleParams, SessionRename, SessionRenameParams, SessionRewind,
    SessionRewindParams, SessionSearch, SessionSearchHit, SessionSearchMatch, SessionSearchParams,
    SessionSearchResult, SessionSetAutonomy, SessionSetAutonomyParams, SessionSetEngine,
    SessionSetEngineParams, SessionSetFastMode, SessionSetFastModeParams, SessionSetModel,
    SessionSetModelParams, SessionSetModelResult, SessionSetPermission, SessionSetPermissionParams,
    SessionShakeMedia, SessionShakeMediaParams, SessionShakeMediaResult, SessionTools,
    SessionToolsParams, SessionUnload, SessionUnloadParams, SessionUnlock, SessionUnlockParams,
    SessionUsage, SessionUsageParams, SessionUsageResult, TextSpan, ToolExecution, ToolStatus,
    TranscriptChildCall, TranscriptEntry, UsageSource,
};
pub use skills::{
    SkillCompression, SkillInfo, SkillsCancel, SkillsChanged, SkillsChangedMethod, SkillsCompact,
    SkillsCompactAction, SkillsCompactParams, SkillsCompactResult, SkillsList, SkillsListParams,
    SkillsListResult, SkillsProgress, SkillsProgressParams,
};
pub use swarm::*;
pub use todo::{TodoItem, TodoPhase, TodoStatus, parse_todos, render_todos};
pub use update::{
    AssistantDelta, SessionUpdate, SessionUpdateMethod, SessionUpdateParams, ToolBatchCall,
    ToolPreviewCall, ToolPreviewContent, ToolPreviewEntry, ToolPreviewResolution, UpstreamField,
    UpstreamFieldMismatch,
};
pub use web::{
    DEFAULT_WEB_CODE_FONT_SIZE, DEFAULT_WEB_FONT_SIZE, MAX_WEB_CODE_FONT_SIZE, MAX_WEB_FONT_SIZE,
    MIN_WEB_CODE_FONT_SIZE, MIN_WEB_FONT_SIZE, WebChatWidth, WebContextIndicator, WebDetailLevel,
    WebDismissedAlertClearMask, WebDismissedAlerts, WebHistoryScope, WebSessionMeta,
    WebSessionMetaDocument, WebSessionMetaGet, WebSessionMetaGetParams, WebSessionMetaPatch,
    WebSessionMetaPatchParams, WebSessionMetaUpdated, WebSketchStyle, WebState, WebStateDocument,
    WebStateGet, WebStateGetParams, WebStateSave, WebStateSaveParams, WebStateUpdated,
    WebSubmitAction, WebTheme, WebWorkCollapse,
};
pub use workspace::{
    GitBranchEntry, GitOperation, GitRemoteBranchEntry, GitSwitchBlockReason, GitSwitchDirtyPolicy,
    GitWorktreeStatus, WorkspaceGitBranch, WorkspaceGitBranchParams, WorkspaceGitBranchResult,
    WorkspaceGitBranches, WorkspaceGitBranchesParams, WorkspaceGitBranchesResult,
    WorkspaceGitSwitch, WorkspaceGitSwitchParams, WorkspaceGitSwitchResult,
};

/// 空结果：序列化为 `{}`。
///
/// 不用 `null` 表达「无结果」：`null` 与「字段缺失」「结构错误」在前端难以区分，
/// 空对象则能直接反序列化成零字段结构体。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::method::{Method, ServerNotification};

    use super::*;

    /// 方法名表：逐类型对照文档字面量，并校验集合无重复。
    #[test]
    fn method_names_match_documented_table() {
        let client_methods = [
            (<Initialize as Method>::NAME, "initialize"),
            (<Ping as Method>::NAME, "ping"),
            (<ConfigGet as Method>::NAME, "config/get"),
            (<ConfigManage as Method>::NAME, "config/manage"),
            (<SessionNew as Method>::NAME, "session/new"),
            (<SessionList as Method>::NAME, "session/list"),
            (<SessionSearch as Method>::NAME, "session/search"),
            (<SessionLoadPage as Method>::NAME, "session/load_page"),
            (<SessionLoad as Method>::NAME, "session/load"),
            (<SessionAttach as Method>::NAME, "session/attach"),
            (<SessionDetach as Method>::NAME, "session/detach"),
            (<SessionQueue as Method>::NAME, "session/queue"),
            (
                <SessionContinuationHold as Method>::NAME,
                "session/continuation_hold",
            ),
            (
                <SessionInteractionReply as Method>::NAME,
                "session/interaction_reply",
            ),
            (
                <ClientUpdateCapabilities as Method>::NAME,
                "client/update_capabilities",
            ),
            (<SessionHistory as Method>::NAME, "session/history"),
            (<SessionRewind as Method>::NAME, "session/rewind"),
            (<SessionFork as Method>::NAME, "session/fork"),
            (<SessionRedo as Method>::NAME, "session/redo"),
            (<SessionReask as Method>::NAME, "session/reask"),
            (<SessionUnload as Method>::NAME, "session/unload"),
            (<SessionRename as Method>::NAME, "session/rename"),
            (<SessionDelete as Method>::NAME, "session/delete"),
            (<SessionUnlock as Method>::NAME, "session/unlock"),
            (<SessionSetEngine as Method>::NAME, "session/set_engine"),
            (<SessionSetAutonomy as Method>::NAME, "session/set_autonomy"),
            (
                <SessionSetPermission as Method>::NAME,
                "session/set_permission",
            ),
            (
                <SessionPermissionOptions as Method>::NAME,
                "session/permission_options",
            ),
            (<SessionSetModel as Method>::NAME, "session/set_model"),
            (
                <SessionSetFastMode as Method>::NAME,
                "session/set_fast_mode",
            ),
            (
                <SessionDismissDegradation as Method>::NAME,
                "session/dismiss_degradation",
            ),
            (<SessionGoal as Method>::NAME, "session/goal"),
            (<SessionPlanMode as Method>::NAME, "session/plan_mode"),
            (<SessionSetGrill as Method>::NAME, "session/set_grill"),
            (<SessionPlanApprove as Method>::NAME, "session/plan_approve"),
            (<SessionPlanRevise as Method>::NAME, "session/plan_revise"),
            (<SessionPlanDiff as Method>::NAME, "session/plan_diff"),
            (<SessionSteer as Method>::NAME, "session/steer"),
            (<SessionUnsteer as Method>::NAME, "session/unsteer"),
            (<SessionCompact as Method>::NAME, "session/compact"),
            (<SessionShakeMedia as Method>::NAME, "session/shake_media"),
            (<SessionContext as Method>::NAME, "session/context"),
            (
                <SessionContextContent as Method>::NAME,
                "session/context_content",
            ),
            (<SessionContextRead as Method>::NAME, "session/context_read"),
            (
                <SessionContextClose as Method>::NAME,
                "session/context_close",
            ),
            (<SessionUsage as Method>::NAME, "session/usage"),
            (<SessionPrompt as Method>::NAME, "session/prompt"),
            (<SessionRetry as Method>::NAME, "session/retry"),
            (<SessionBtw as Method>::NAME, "session/btw"),
            (<SessionBtwCancel as Method>::NAME, "session/btw_cancel"),
            (<SessionBash as Method>::NAME, "session/bash"),
            (<SessionCancel as Method>::NAME, "session/cancel"),
            (<SessionPause as Method>::NAME, "session/pause"),
            (<PluginList as Method>::NAME, "plugin/list"),
            (<PluginReload as Method>::NAME, "plugin/reload"),
            (<PluginRunCommand as Method>::NAME, "plugin/run_command"),
            (<McpList as Method>::NAME, "mcp/list"),
            (<McpReconnect as Method>::NAME, "mcp/reconnect"),
            (<ResourceComplete as Method>::NAME, "resource/complete"),
            (<ResourceInspect as Method>::NAME, "resource/inspect"),
            (<ResourceList as Method>::NAME, "resource/list"),
            (<ResourceRead as Method>::NAME, "resource/read"),
            (<ResourceWrite as Method>::NAME, "resource/write"),
            (<FsListDir as Method>::NAME, "fs/list_dir"),
            (<FsCreateDir as Method>::NAME, "fs/create_dir"),
            (<FsReadFile as Method>::NAME, "fs/read_file"),
            (<FsWriteFile as Method>::NAME, "fs/write_file"),
            (<FsCreateFile as Method>::NAME, "fs/create_file"),
            (<FsRename as Method>::NAME, "fs/rename"),
            (<FsDelete as Method>::NAME, "fs/delete"),
            (<ChartAnalyze as Method>::NAME, "chart/analyze"),
            (<WorkspaceGitBranch as Method>::NAME, "workspace/git_branch"),
            (
                <WorkspaceGitBranches as Method>::NAME,
                "workspace/git_branches",
            ),
            (<WorkspaceGitSwitch as Method>::NAME, "workspace/git_switch"),
            (
                <WorkspaceWorktreeList as Method>::NAME,
                "workspace/worktree_list",
            ),
            (
                <WorkspaceWorktreeOpen as Method>::NAME,
                "workspace/worktree_open",
            ),
            (
                <WorkspaceWorktreePrepareAction as Method>::NAME,
                "workspace/worktree_prepare_action",
            ),
            (
                <WorkspaceWorktreeClean as Method>::NAME,
                "workspace/worktree_clean",
            ),
            (
                <WorkspaceWorktreeRecreate as Method>::NAME,
                "workspace/worktree_recreate",
            ),
            (
                <WorkspaceWorktreeRemove as Method>::NAME,
                "workspace/worktree_remove",
            ),
            (
                <WorkspaceSwarmCleanup as Method>::NAME,
                "workspace/swarm_cleanup",
            ),
            (
                <WorkspaceWorktreeGc as Method>::NAME,
                "workspace/worktree_gc",
            ),
            (<WebStateGet as Method>::NAME, "web/state"),
            (<WebStateSave as Method>::NAME, "web/state_save"),
            (<WebSessionMetaGet as Method>::NAME, "web/session_meta"),
            (
                <WebSessionMetaPatch as Method>::NAME,
                "web/session_meta_patch",
            ),
            (<AgentList as Method>::NAME, "agent/list"),
            (<AgentMessage as Method>::NAME, "agent/message"),
            (<AgentStop as Method>::NAME, "agent/stop"),
            (<AgentRetry as Method>::NAME, "agent/retry"),
            (<AgentWait as Method>::NAME, "agent/wait"),
            (<JobList as Method>::NAME, "job/list"),
            (<JobReadOutput as Method>::NAME, "job/output"),
            (<JobKill as Method>::NAME, "job/kill"),
            (<JobBackground as Method>::NAME, "job/background"),
            (<BrowserProbe as Method>::NAME, "browser/probe"),
            (<BrowserTest as Method>::NAME, "browser/test"),
            (
                <BrowserResetProfile as Method>::NAME,
                "browser/reset_profile",
            ),
            (<BrowserControl as Method>::NAME, "browser/control"),
        ];
        for (actual, expected) in client_methods {
            assert_eq!(actual, expected);
        }
        let unique: HashSet<&str> = client_methods.iter().map(|(name, _)| *name).collect();
        assert_eq!(unique.len(), client_methods.len(), "客户端方法名不得重复");

        let server_methods = [
            (<SessionUpdateMethod as Method>::NAME, "session/update"),
            (
                <SessionSubscriptionLagged as Method>::NAME,
                "session/subscription_lagged",
            ),
            (
                <SessionStatusUpdated as Method>::NAME,
                "session/status_updated",
            ),
            (<SkillsProgress as Method>::NAME, "skills/progress"),
            (<SkillsChangedMethod as Method>::NAME, "skills/changed"),
            (<WebStateUpdated as Method>::NAME, "web/state_updated"),
            (
                <WebSessionMetaUpdated as Method>::NAME,
                "web/session_meta_updated",
            ),
            (<McpStatusUpdated as Method>::NAME, "mcp/status_updated"),
            (<PricingUpdated as Method>::NAME, "pricing/updated"),
            (<StorageUsage as Method>::NAME, "storage/usage"),
        ];
        for (actual, expected) in server_methods {
            assert_eq!(actual, expected);
        }
        let unique: HashSet<&str> = server_methods.iter().map(|(name, _)| *name).collect();
        assert_eq!(unique.len(), server_methods.len(), "服务端方法名不得重复");
    }

    /// 方向标记的静态证据：编译期就需要这些 impl 存在。
    #[test]
    fn direction_markers_hold() {
        fn client<M: crate::method::ClientRequest>() {}
        fn server_notification<M: ServerNotification>() {}
        client::<Initialize>();
        client::<ClientUpdateCapabilities>();
        client::<SessionAttach>();
        client::<SessionDetach>();
        client::<SessionContinuationHold>();
        client::<SessionQueue>();
        client::<SessionInteractionReply>();
        client::<SessionPrompt>();
        client::<SessionRetry>();
        client::<SessionPause>();
        client::<SessionBtw>();
        client::<SessionBtwCancel>();
        client::<SessionRewind>();
        client::<SessionFork>();
        client::<SessionRedo>();
        client::<SessionSetPermission>();
        client::<SessionPermissionOptions>();
        client::<SessionSetEngine>();
        client::<SessionSetAutonomy>();
        client::<SessionSetModel>();
        client::<SessionSetFastMode>();
        client::<SessionDismissDegradation>();
        client::<SessionGoal>();
        client::<SessionPlanMode>();
        client::<SessionSetGrill>();
        client::<SessionPlanApprove>();
        client::<AgentSpawn>();
        client::<AgentList>();
        client::<AgentMessage>();
        client::<AgentStop>();
        client::<AgentRetry>();
        client::<AgentWait>();
        client::<SessionCompact>();
        client::<SessionShakeMedia>();
        client::<SessionContextContent>();
        client::<SessionContextRead>();
        client::<SessionContextClose>();
        server_notification::<SessionUpdateMethod>();
        server_notification::<SessionSubscriptionLagged>();
        server_notification::<SessionStatusUpdated>();
        server_notification::<SkillsProgress>();
        server_notification::<SkillsChangedMethod>();
        server_notification::<WebStateUpdated>();
        client::<WebSessionMetaGet>();
        client::<WebSessionMetaPatch>();
        server_notification::<WebSessionMetaUpdated>();
        server_notification::<PricingUpdated>();
        server_notification::<StorageUsage>();
        client::<McpList>();
        client::<McpReconnect>();
        server_notification::<McpStatusUpdated>();
        client::<ChartAnalyze>();
        client::<WorkspaceGitBranch>();
        client::<WorkspaceGitBranches>();
        client::<WorkspaceGitSwitch>();
        client::<BrowserProbe>();
        client::<BrowserTest>();
        client::<BrowserResetProfile>();
        client::<BrowserControl>();
        assert_eq!(Empty {}, Empty::default());
    }
}
