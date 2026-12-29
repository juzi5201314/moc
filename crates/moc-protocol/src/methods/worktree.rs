//! 受管 Git Worktree 协议契约：列举、准备恢复、回收、重建、删除与安全 GC。

use serde::{Deserialize, Serialize};

use super::session::SessionInfo;
use super::workspace::GitWorktreeStatus;
use crate::method::{ClientRequest, Method};

/// 会话所关联受管工作树的生命周期状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionWorktreeStatus {
    /// 工作树已就绪且可正常执行命令与编辑。
    #[default]
    Active,
    /// 正在创建工作树、复原依赖或执行初始化命令。
    Preparing,
    /// 工作树已拉出但依赖复原或 setup 失败，等待用户选择忽略继续、重试或回滚删树。
    PrepareFailed,
    /// 工作树已回收释放磁盘空间，会话保留为只读历史（可一键重建或切回主仓库继续）。
    Cleaned,
    /// 已从回收态切换回主仓库目录继续。
    DetachedMain,
}

/// 挂在 [`SessionInfo`] 上的受管工作树元信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionWorktreeMeta {
    /// 受管 worktree 唯一标识（如 `wt_7f3a9c`）。
    pub id: String,
    /// 主仓库工作树根路径（用于侧栏归组、配置继承与回退主目录）。
    pub repo_root: String,
    /// 受管工作树目录路径。
    pub path: String,
    /// 创建时选定的基线分支或远程引用（如 `main`、`origin/main`）。
    pub base_branch: String,
    /// 当前关联的本地分支名（如 `moc/7f3a9c` 或自定义名）。
    pub branch: String,
    /// 是否由 moc 创建并托管（仅 `true` 参与自动回收与删会话联动）。
    #[serde(default)]
    pub managed: bool,
    /// 当前生命周期状态。
    #[serde(default)]
    pub status: SessionWorktreeStatus,
    /// 最近一次准备失败的摘要（仅 `PrepareFailed` 时存在）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_error: Option<String>,
}

/// `session/new` 时请求创建新受管工作树的参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionNewWorktreeSpec {
    /// 基线分支名（如 `main` 或 `origin/main`）；为空时取主仓库当前分支/HEAD。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// `base_branch` 是否为远程跟踪分支。
    #[serde(default)]
    pub remote: bool,
    /// 可选新分支名；为空时按 `[worktree].branch_prefix` 自动生成。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 当基线为主仓库当前分支且工作区脏时，复制未提交改动到新工作树（不清空主目录）。
    #[serde(default)]
    pub carry_dirty: bool,
}

/// 删除会话时对其受管工作树的处置策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorktreeDeleteAction {
    /// 默认策略：干净且已合并（或相对基线零提交）时自动删树与分支；脏或未合并时返回确认信息。
    #[default]
    Default,
    /// 仅删除会话，保留工作树（无关联会话后转入孤儿清单高亮）。
    Keep,
    /// 强制移除工作树目录，但保留未合并的本地分支。
    ForceRemove,
    /// 强制移除工作树目录，同时强制删除未合并的本地分支。
    ForceRemoveWithBranch,
}

/// 关联到某个受管工作树的会话引用摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorktreeSessionRef {
    pub session_id: String,
    pub title: String,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub running: bool,
    pub updated_at_ms: u64,
}

/// 全域管理面板中的一条受管工作树状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorktreeEntry {
    pub id: String,
    pub repo_root: String,
    pub path: String,
    pub base_branch: String,
    pub branch: String,
    /// 磁盘工作树目录是否仍存在。
    pub exists: bool,
    /// 是否为孤儿工作树（没有任何活跃或历史会话引用）。
    pub orphan: bool,
    /// 是否存在会话正持有写租约或运行任务。
    pub locked: bool,
    /// 工作树脏文件计数。
    pub status: GitWorktreeStatus,
    /// 相对基线分支领先的提交数。
    pub ahead: u32,
    /// 相对基线分支落后的提交数。
    pub behind: u32,
    /// 相对创建时已有新提交，且有合并证据（不把刚创建的空分支算作已合并）。
    pub merged: bool,
    #[serde(default)]
    pub kept: bool,
    /// 工作区经核实干净，可在保留分支的条件下移除目录。
    #[serde(default)]
    pub can_release: bool,
    #[serde(default)]
    pub auto_gc: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_error: Option<String>,
    /// 是否满足零风险清理条件（已合并或零提交、工作区干净且无锁）。
    pub auto_clean_eligible: bool,
    /// 估算磁盘占用字节数（排除外部 symlink 目标）。
    pub disk_bytes: u64,
    pub created_at_ms: u64,
    pub last_active_ms: u64,
    #[serde(default)]
    pub sessions: Vec<WorktreeSessionRef>,
}

/// 受管工作树软配额与风险汇总（驱动 UI 轻量提醒徽标）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorktreeWarnings {
    pub repo_count_exceeded: bool,
    pub repo_count: u32,
    pub repo_limit: u32,
    pub disk_exceeded: bool,
    pub total_disk_bytes: u64,
    pub disk_limit_bytes: u64,
    pub orphan_count: u32,
    pub cleanable_count: u32,
    #[serde(default)]
    pub cleanable_bytes: u64,
    #[serde(default)]
    pub attention_count: u32,
    #[serde(default)]
    pub last_gc_ms: u64,
    #[serde(default)]
    pub last_gc_count: u32,
    #[serde(default)]
    pub last_gc_bytes: u64,
}

// ---------- workspace/worktree_list ----------

/// 列举当前仓库或全局所有受管工作树、CoW 探测能力与软阈值告警。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreeList;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeListParams {
    /// 目标工作目录（用于定位当前仓库与探测文件系统 CoW 能力）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 为 `true` 时返回全部仓库的受管工作树；为 `false` 时仅返回 `cwd` 所属仓库。
    #[serde(default)]
    pub all_repos: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeListResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    /// 当前工作目录所在文件系统是否支持 CoW Reflink（供设置面板展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cow_supported: Option<bool>,
    /// 简短文件系统/能力标签（如 `APFS CoW`、`Btrfs/XFS CoW`、`Offline fallback`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_label: Option<String>,
    #[serde(default)]
    pub worktrees: Vec<WorktreeEntry>,
    #[serde(default)]
    pub warnings: WorktreeWarnings,
}

impl Method for WorkspaceWorktreeList {
    const NAME: &'static str = "workspace/worktree_list";
    type Params = WorkspaceWorktreeListParams;
    type Result = WorkspaceWorktreeListResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreeList {}

// ---------- workspace/worktree_prepare_action ----------

/// 依赖复原或 setup 失败后的用户处置决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorktreePrepareDecision {
    /// 重新执行依赖复原与 setup 命令。
    Retry,
    /// 忽略失败并将工作树标记为 Active，继续对话。
    IgnoreAndContinue,
    /// 回滚删除工作树与该会话。
    RollbackDelete,
}

/// 结算 `PrepareFailed` 态工作树会话。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreePrepareAction;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreePrepareActionParams {
    pub session_id: String,
    pub action: WorktreePrepareDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreePrepareActionResult {
    /// 非回滚删除时返回更新后的会话元信息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInfo>,
    /// 是否已回滚并删除该会话与工作树。
    #[serde(default)]
    pub deleted: bool,
}

impl Method for WorkspaceWorktreePrepareAction {
    const NAME: &'static str = "workspace/worktree_prepare_action";
    type Params = WorkspaceWorktreePrepareActionParams;
    type Result = WorkspaceWorktreePrepareActionResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreePrepareAction {}

// ---------- workspace/worktree_clean ----------

/// 回收会话关联的受管工作树目录，同时完整保留聊天记录（转为只读历史）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreeClean;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeCleanParams {
    pub session_id: String,
    /// 工作树存在未提交改动或未合并提交时是否强制移除。
    #[serde(default)]
    pub force: bool,
    /// 存在未合并提交时是否同时强制删除本地分支（`git branch -D`）。
    #[serde(default)]
    pub delete_unmerged_branch: bool,
    /// 仅在干净时释放目录，始终保留分支（包括未合并分支）。
    #[serde(default)]
    pub preserve_branch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeCleanResult {
    pub session: SessionInfo,
    pub removed_dir: bool,
    pub removed_branch: bool,
    /// 若仍有其他 fork 会话引用同一工作树，返回剩余引用数且本次不删目录。
    #[serde(default)]
    pub shared_remaining: u32,
}

impl Method for WorkspaceWorktreeClean {
    const NAME: &'static str = "workspace/worktree_clean";
    type Params = WorkspaceWorktreeCleanParams;
    type Result = WorkspaceWorktreeCleanResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreeClean {}

// ---------- workspace/worktree_recreate ----------

/// 对已回收（`Cleaned`）的历史会话重建工作树或切换回主仓库目录继续。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreeRecreate;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeRecreateParams {
    pub session_id: String,
    /// 为 `true` 时直接切回主仓库目录继续；为 `false` 时基于原分支（或原基线）重建工作树。
    #[serde(default)]
    pub switch_to_main: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeRecreateResult {
    pub session: SessionInfo,
}

impl Method for WorkspaceWorktreeRecreate {
    const NAME: &'static str = "workspace/worktree_recreate";
    type Params = WorkspaceWorktreeRecreateParams;
    type Result = WorkspaceWorktreeRecreateResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreeRecreate {}

// ---------- workspace/worktree_remove ----------

/// 从全域管理面板移除指定受管或孤儿工作树（同步解除所有关联历史会话目录引用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreeRemove;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeRemoveParams {
    pub repo_root: String,
    pub worktree_id: String,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub delete_unmerged_branch: bool,
    #[serde(default)]
    pub preserve_branch: bool,
    /// 仅修改保留策略，不删除任何资源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeRemoveResult {
    pub removed_dir: bool,
    pub removed_branch: bool,
    #[serde(default)]
    pub affected_sessions: Vec<String>,
}

impl Method for WorkspaceWorktreeRemove {
    const NAME: &'static str = "workspace/worktree_remove";
    type Params = WorkspaceWorktreeRemoveParams;
    type Result = WorkspaceWorktreeRemoveResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreeRemove {}

// ---------- workspace/worktree_gc ----------

/// 执行一次零风险工作树垃圾回收（仅清理已合并/零提交 + 干净 + 无锁的受管工作树）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkspaceWorktreeGc;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeGcParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub all_repos: bool,
    /// 为 `true` 时仅预览可回收列表与预计释放字节数，不修改磁盘。
    #[serde(default)]
    pub dry_run: bool,
    /// 为 `true` 时忽略自动回收宽限期，立即清理所有已合并/零提交且干净无锁的受管工作树。
    #[serde(default)]
    pub include_unexpired_clean: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeGcResult {
    pub dry_run: bool,
    #[serde(default)]
    pub removed_ids: Vec<String>,
    pub freed_bytes: u64,
    pub skipped_count: u32,
}

impl Method for WorkspaceWorktreeGc {
    const NAME: &'static str = "workspace/worktree_gc";
    type Params = WorkspaceWorktreeGcParams;
    type Result = WorkspaceWorktreeGcResult;
    crate::method::json_codec!();
}

impl ClientRequest for WorkspaceWorktreeGc {}
