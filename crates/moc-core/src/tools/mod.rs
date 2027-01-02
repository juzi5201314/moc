//! 工具的公共接口：执行上下文、结果类型，以及按模式筛选的注册表。

pub mod agent;
pub mod ask;
pub mod bash;
pub mod browser;
pub mod catalog;
pub mod declarations;
pub mod documentation;
pub mod edit;
pub mod find;
pub mod goal;
pub mod grep;
pub mod image_gen;
mod scope;
pub(crate) use scope::{normalized, resolve_scan_root};
pub(crate) mod boost;
pub(crate) mod clm;
pub mod job;
pub(crate) mod job_log;
pub mod mcp;
mod mcp_input;
pub mod output;
pub mod plan;
pub mod plugin;
pub mod ptc;
pub mod read;
pub mod report;
mod sketch_check;
pub(crate) mod terminal;
pub mod todo;
pub mod webfetch;
mod widget_check;
pub mod write;
pub use job::JobManager;
pub use output::ToolOutput;

use std::path::PathBuf;
use std::sync::Arc;

use crate::config::ResolvedConfig;
use crate::hashline::AnchorStore;
use crate::sandbox::{SandboxGrants, SandboxPolicy, SandboxScratch, SandboxSupport};
use crate::session::SessionTable;
use crate::session::state::SessionState;
use crate::session::store::SessionPaths;
use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::{SessionEngine, SessionPermission};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// 工具的来源：决定模式白名单与结果归属，也用于拒绝插件嵌套调用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOrigin {
    Builtin,
    Mcp,
    Plugin,
}

/// 工具的风险等级；授权统一在工具执行入口处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Read,
    Write,
    Exec,
}

/// 工具执行后提示是否继续：`Continue` 照常进入下一轮，`EndTurn` 结束本轮（如提交计划后），
/// `SuspendTurn` 保存尚未派发的调用或可接续的等待，供 `/retry` 重新核验。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ToolControl {
    #[default]
    Continue,
    EndTurn,
    /// PTC 释放脚本槽位后才由根操作调度，避免助手反过来等待父脚本退出。
    Turbo(Box<crate::turbo::Decision>),
    SuspendTurn {
        wait: Option<crate::session::entries::ToolWait>,
    },
}

/// 工具的原始输出与执行状态；模型看到的文本由统一的出口生成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub content: ToolOutput,
    pub is_error: bool,
    pub structured_content: Option<Value>,
    pub error_code: Option<String>,
    /// 结果附带的图片；只有 MCP 桥接工具会填。
    pub images: Vec<moc_llm::ImageSource>,
    pub control: ToolControl,
    pub status: Option<moc_protocol::methods::ToolStatus>,
    /// 文件变更的结构化 diff。只在 `edit`/`write` 成功时给出，经
    /// `SessionUpdate::ToolFinished` 原样交给前端渲染。
    pub diff: Option<moc_protocol::methods::ToolDiff>,
    /// 只随对应结果落盘，不投影给插件、脚本或前端。
    pub(crate) evidence: Option<Box<crate::session::entries::ToolEvidence>>,
    /// 本次 Bash 的已核对失败，仅供实际执行入口消费，不落盘或转交插件。
    pub(crate) bash_failure: Option<Box<bash::rerun::Failure>>,
}

impl ToolOutcome {
    pub fn success(content: impl Into<ToolOutput>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            structured_content: None,
            error_code: None,
            images: Vec::new(),
            control: ToolControl::Continue,
            status: None,
            diff: None,
            evidence: None,
            bash_failure: None,
        }
    }

    pub fn failure(code: &str, message: impl AsRef<str>) -> Self {
        Self {
            content: format!("[{code}] {}", message.as_ref()).into(),
            is_error: true,
            structured_content: None,
            error_code: Some(code.to_owned()),
            images: Vec::new(),
            control: ToolControl::Continue,
            status: None,
            diff: None,
            evidence: None,
            bash_failure: None,
        }
    }

    pub fn end_prompt(content: impl Into<ToolOutput>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            structured_content: None,
            error_code: None,
            images: Vec::new(),
            control: ToolControl::EndTurn,
            status: None,
            diff: None,
            evidence: None,
            bash_failure: None,
        }
    }

    pub fn suspend_wait(
        wait: Option<crate::session::entries::ToolWait>,
        content: impl Into<ToolOutput>,
    ) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            structured_content: None,
            error_code: Some("E_SUSPENDED".into()),
            images: Vec::new(),
            control: ToolControl::SuspendTurn { wait },
            status: Some(moc_protocol::methods::ToolStatus::Cancelled),
            diff: None,
            evidence: None,
            bash_failure: None,
        }
    }

    /// 只有调度入口能证明尚未派发。已知失败（含拒绝）和成功一样都是终态。
    pub(crate) fn recovery(
        &self,
        started: bool,
        previous: Option<&crate::session::entries::ToolWait>,
    ) -> Option<crate::session::entries::ToolRecovery> {
        use crate::session::entries::ToolRecovery;
        // 子调用只排队；脚本挂起时还没提交，重试须重新授权。真正的调度结果由外层 execute 结算。
        if matches!(self.control, ToolControl::Turbo(_)) {
            return Some(ToolRecovery::NotDispatched);
        }
        if let ToolControl::SuspendTurn { wait } = &self.control {
            return Some(wait.clone().map_or(ToolRecovery::NotDispatched, |wait| {
                ToolRecovery::Suspended { wait }
            }));
        }
        let code = self.error_code.as_deref();
        if code == Some("E_OUTCOME_UNKNOWN") {
            return Some(ToolRecovery::OutcomeUnknown);
        }
        if self.status == Some(moc_protocol::ToolStatus::Cancelled) || code == Some("E_CANCELLED") {
            if !started && let Some(wait) = previous {
                return Some(ToolRecovery::Suspended { wait: wait.clone() });
            }
            return Some(if started {
                ToolRecovery::OutcomeUnknown
            } else {
                ToolRecovery::NotDispatched
            });
        }
        (started && code.is_some_and(Self::uncertain_after_dispatch))
            .then_some(ToolRecovery::OutcomeUnknown)
    }

    /// 新结果和没有结构化执行事实的旧宿主日志共用同一组中断、交付失败码。
    fn uncertain_after_dispatch(code: &str) -> bool {
        matches!(
            code,
            "E_TIMEOUT"
                | "E_KILLED"
                | "E_TOOL_PANIC"
                | "E_SANDBOX_START_UNKNOWN"
                | "E_ARTIFACT"
                | "E_STATE_WRITE"
                | "E_RESULT_READ"
                | "E_SERIALIZE"
        )
    }
}

/// 工具层的结构化错误；转成普通 tool_result 后模型可以据此修正。
#[derive(Debug, thiserror::Error)]
#[error("[{code}] {message}{hint}")]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
    hint: String,
    evidence: Option<Box<crate::session::entries::ToolEvidence>>,
}

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: String::new(),
            evidence: None,
        }
    }

    pub(crate) fn permission_changed() -> Self {
        Self::new(
            "E_PERMISSION_CHANGED",
            "Session permissions changed before execution. The operation did not run; reassess it under the current permissions.",
        )
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = format!("\nHint: {}", hint.into());
        self
    }

    pub fn into_outcome(self) -> ToolOutcome {
        ToolOutcome {
            content: self.to_string().into(),
            is_error: true,
            structured_content: None,
            error_code: Some(self.code.to_owned()),
            images: Vec::new(),
            control: ToolControl::Continue,
            status: (self.code == "E_CANCELLED").then_some(moc_protocol::ToolStatus::Cancelled),
            diff: None,
            evidence: self.evidence,
            bash_failure: None,
        }
    }
}

/// 单次工具调用的上下文，克隆开销很小。
#[derive(Clone)]
pub struct ToolCtx {
    pub session_id: String,
    pub prompt_id: String,
    pub cwd: PathBuf,
    pub paths: SessionPaths,
    pub config: Arc<ResolvedConfig>,
    pub state: Arc<tokio::sync::Mutex<SessionState>>,
    pub anchors: Arc<AnchorStore>,
    pub(crate) op: crate::service::operation::OperationContext,
    pub sessions: Arc<SessionTable>,
    pub(crate) core: Arc<crate::service::CoreInner>,
    pub catalog: Arc<catalog::ToolCatalog>,
    /// 真实会话引擎：原生入口受它约束，嵌套调用仅在执行许可判定时映射能力面。
    pub engine: SessionEngine,
    /// 当前提示的执行模式（plan 模式 / ask 单次模式）：只收紧执行许可。
    pub mode: crate::service::mode::Mode,
    pub permission: SessionPermission,
    /// 授权依据的根权限；`permission` 还可以包含本次调用获批的临时升级。
    pub(crate) permission_epoch: Arc<crate::session::PermissionEpoch>,
    pub allow_agents: bool,
    /// 当前是否在子代理里；决定 `yield` 是否可用。
    pub subagent: bool,
    /// 本轮提示是否人类直发：`create_goal`/`update_goal` 的部分动作只对它开放。
    /// agent 唤醒轮与 goal 续跑轮都为 `false`。
    pub user_initiated: bool,
    /// 本轮提示的 goal 续跑来源标记；非续跑轮为 `None`。
    pub goal_round: Option<moc_protocol::methods::GoalRoundMeta>,
    pub nested: bool,
    /// 仅外层调用持有：原始结果用于钩子、循环和展示，投影单独交给模型。
    pub(crate) delivery: Option<Arc<output::Delivery>>,
    pub cancel: CancellationToken,
    pub(crate) guard: Arc<crate::service::prompt::guard::PromptGuard>,
    pub jobs: Arc<job::JobManager>,
    /// 本次调用是否已进入实际工具实现；取消后以此区分未派发与效果未知。
    pub(crate) execution_started: Arc<std::sync::atomic::AtomicBool>,
    /// PTC 宿主调用在实际分派前记录恢复证据；原生工具没有此日志。
    pub(crate) replay_dispatch: Option<Arc<ptc::Dispatch>>,
    /// 该项目的 MCP 管理器（没有配置时是空管理器）。
    pub mcp: Arc<moc_mcp::McpManager>,
    /// 该项目的 skill 索引。
    pub skills: Arc<crate::skills::SkillIndex>,
    /// 该项目的插件宿主（没有插件时是空宿主）。
    pub plugins: Arc<moc_plugin::PluginHost>,
    /// 当前提示使用的模型选择器，供插件上下文读取。
    pub model: String,
    /// 当前提示的模型是否接受图片输入；`read` 据此把图片文件读成图片结果。
    pub accepts_image: bool,
    /// 当前正在执行的外层工具调用 ID；PTC 用它关联父子调用。
    pub tool_call_id: String,
    /// 写入该调用的 assistant 条目；不使用上游可重复的调用 ID 反查归属。
    pub(crate) tool_owner: Option<Arc<str>>,
    /// 接续等待只走当前授权，不再执行原派发及其插件钩子。
    pub(crate) resume_wait: Option<crate::session::entries::ToolWait>,
    pub(crate) bash_attempt: bash::rerun::Attempt,
    /// 本会话已加载的 skill 名。
    pub loaded_skills: Arc<parking_lot::RwLock<crate::skills::LoadedSkills>>,
    /// 当前平台的沙盒能力。
    pub(crate) sandbox_support: SandboxSupport,
    /// 本会话累积的沙盒路径/命令授权。
    pub(crate) sandbox_grants: Arc<parking_lot::RwLock<SandboxGrants>>,
    /// 本次工具调用新获得的授权；父代理与子代理默认不继承。
    pub(crate) call_grants: SandboxGrants,
    /// 本次工具调用在 `authorize` 阶段已验证通过的路径记录；仅绑定当前 `execution_ctx`，不跨调用或向子代理继承。
    pub(crate) authorized_paths: Vec<crate::sandbox::AuthorizedPath>,
    /// 一次调用独有，只有该调用批准的配置写入可以换发。
    pub(crate) approval:
        Option<Arc<parking_lot::RwLock<Arc<crate::service::permissions::LaunchPolicy>>>>,
    /// 会话级 scratch；创建失败时为 `None`，非 full 模式会报错。
    pub(crate) sandbox_scratch: Option<Arc<SandboxScratch>>,
    pub(crate) turbo: Option<Arc<crate::turbo::Boundary>>,
}

/// 构造 `SandboxPolicy` 所需的自有快照；可在异步线程廉价收集后移入 blocking 池完成配置加载与根路径归一化。
pub(crate) struct SandboxPolicyInputs {
    permission: SessionPermission,
    cwd: PathBuf,
    core: Arc<crate::service::CoreInner>,
    fallback_config: Arc<ResolvedConfig>,
    launch_policy: Option<Arc<crate::service::permissions::LaunchPolicy>>,
    session_grants: SandboxGrants,
    call_grants: SandboxGrants,
    scratch: Option<Arc<SandboxScratch>>,
    sandbox_support: SandboxSupport,
    transcript_denial_pair: Option<(PathBuf, PathBuf)>,
    read_only_sandbox: bool,
    turbo: Option<Arc<crate::turbo::Boundary>>,
}

impl SandboxPolicyInputs {
    pub(crate) fn build(self) -> SandboxPolicy {
        let config = match &self.launch_policy {
            Some(ticket) => Arc::clone(&ticket.config),
            None => self
                .core
                .project_config(&self.cwd)
                .unwrap_or(self.fallback_config),
        };
        let mut policy = SandboxPolicy::new(
            self.permission,
            self.cwd.clone(),
            &config.sandbox,
            &self.session_grants,
            &self.call_grants,
            self.scratch,
        );
        policy.overlay_home &= self.sandbox_support.home_overlay;
        let mut shared_target = None;
        if let Some(boundary) = &self.turbo {
            boundary.restrict(&mut policy);
        } else if let Some((_, main)) =
            crate::worktree::registry::managed_roots(&config.home, &self.cwd)
        {
            policy.add_worktree_write(main.join(".git"));
            for dir in crate::worktree::hydrate::shared_cache_dirs(&self.cwd, &config) {
                if dir.canonicalize().is_ok_and(|p| p == dir) {
                    policy.add_worktree_write(dir.clone());
                    shared_target = Some(dir);
                }
            }
        }
        if self.turbo.is_none() && self.read_only_sandbox {
            policy.restrict_writes(shared_target);
        }
        policy.launch_policy = self.launch_policy;
        policy.landlock = self.sandbox_support.profile(policy.mode, policy.network);
        if let Some((source, derived)) = self.transcript_denial_pair {
            policy.inherit_read_denials(&source, &derived);
        }
        policy
    }
}
impl ToolCtx {
    pub(crate) fn boost_foreground(&self) -> bool {
        self.turbo.is_some() || self.catalog.scope.boost_root || self.catalog.scope.boost_worker
    }
    pub(crate) fn read_only(&self) -> bool {
        self.mode.read_only() || self.catalog.scope.read_only_agent
    }

    /// 主会话的计划与问答模式只限制工具，不改变 Bash 的沙盒策略。
    pub(crate) fn read_only_sandbox(&self) -> bool {
        if let Some(boundary) = &self.turbo {
            return boundary.readonly;
        }
        (self.subagent || self.catalog.scope.boost_root)
            && self.read_only()
            && !self.permission.is_unsandboxed()
    }
    pub(crate) fn started(&self) -> bool {
        self.execution_started
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    pub(crate) fn execution_engine(&self) -> SessionEngine {
        if self.nested {
            crate::service::mode::nested_engine(self.engine)
        } else {
            self.engine
        }
    }

    pub(crate) fn launch_policy(&self) -> Option<Arc<crate::service::permissions::LaunchPolicy>> {
        self.approval.as_ref().map(|slot| slot.read().clone())
    }

    pub(crate) fn command_shell(&self) -> Result<crate::shell::ShellChoice, ToolError> {
        #[cfg(windows)]
        if !self.permission.is_unsandboxed() {
            return match self.launch_policy() {
                Some(policy) => policy.bound_shell(),
                None => crate::sandbox::windows::resolve(&self.config.tools.bash.shell),
            };
        }
        crate::shell::resolve_configured(&self.config.tools.bash.shell)
            .map_err(|error| ToolError::new("E_BASH_SHELL", error.to_tool_message()))
    }
    pub(crate) fn live_config(&self) -> Arc<ResolvedConfig> {
        self.launch_policy()
            .map_or_else(|| self.config.clone(), |ticket| ticket.config.clone())
    }

    pub(crate) fn checked(&self) -> Result<Self, ToolError> {
        let ticket = crate::service::permissions::LaunchPolicy::capture(self)
            .map_err(crate::service::permissions::unavailable)?;
        let mut checked = self.clone();
        checked.config = ticket.config.clone();
        checked.approval = Some(Arc::new(parking_lot::RwLock::new(ticket)));
        Ok(checked)
    }

    /// 收集构造 `SandboxPolicy` 所需的自有快照（纯内存操作，不触发文件系统系统调用）。
    pub(crate) fn sandbox_policy_inputs(&self) -> SandboxPolicyInputs {
        let session_grants = self.sandbox_grants.read().clone();
        let transcript_denial_pair = self.paths.compressed().then(|| {
            (
                self.paths.transcript.clone(),
                crate::session::log::history_view_path(&self.paths),
            )
        });
        SandboxPolicyInputs {
            permission: self.permission,
            cwd: self.cwd.clone(),
            core: Arc::clone(&self.core),
            fallback_config: Arc::clone(&self.config),
            launch_policy: self.launch_policy(),
            session_grants,
            call_grants: self.call_grants.clone(),
            scratch: self.sandbox_scratch.clone(),
            sandbox_support: self.sandbox_support.clone(),
            transcript_denial_pair,
            read_only_sandbox: self.read_only_sandbox(),
            turbo: self.turbo.clone(),
        }
    }

    /// 用当前会话模式、最新配置、会话授权与本次调用授权构造沙盒策略。
    pub(crate) fn sandbox_policy(&self) -> SandboxPolicy {
        self.sandbox_policy_inputs().build()
    }
    pub async fn resource_context(&self) -> crate::resources::ResourceContext<'_> {
        let caps = self
            .core
            .effective_session_capabilities(&self.session_id, &self.op.capabilities)
            .await;
        crate::resources::ResourceContext {
            session_id: &self.session_id,
            cwd: &self.cwd,
            paths: &self.paths,
            skills: &self.skills,
            sessions: &self.sessions,
            tools: Some(documentation::ToolDocumentation {
                catalog: Arc::clone(&self.catalog),
                config: Arc::clone(&self.config),
                engine: self.engine,
                mode: self.mode,
                ask_supported: self
                    .core
                    .ask_available_for_caps(&caps, self.state.lock().await.session.autonomy),
            }),
        }
    }

    pub fn artifact_store(&self) -> crate::resources::ArtifactStore {
        crate::resources::ArtifactStore::new(self.paths.clone())
    }

    /// 交给插件的会话快照；字段与 `moc.d.ts` 的 `Session` 一一对应。
    ///
    /// `mode` 使用混合词表：执行模式非默认时报模式名（`ask`/`plan`），否则报
    /// 引擎名——插件的 `modes` 声明与模式同词表，`writable` 反映模式是否只读。
    pub fn plugin_call_context(&self) -> moc_plugin::CallContext {
        let mode = match self.mode {
            crate::service::mode::Mode::Default => serde_json::to_value(self.engine)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            mode => mode.name().to_owned(),
        };
        moc_plugin::CallContext {
            session_id: self.session_id.clone(),
            cwd: self.cwd.display().to_string(),
            mode,
            permission: self.permission.as_str().to_owned(),
            model: self.model.clone(),
            is_subagent: self.subagent,
            writable: !self.read_only(),
        }
    }
}

/// 工具实现。注册表持有工具实例；schema 同步生成，执行是异步的。
///
/// `name`/`description` 返回非 `'static` 的 `&str`：MCP 桥接工具的名字来自运行时
/// 协商；内置工具直接返回字面量即可。
///
/// `description`、schema 字段说明和结果文本都是模型可见的提示词，按
/// [`crate::system_prompt`] 模块文档里的「提示词编写规范」编写：只写这个工具自己的
/// 用法，不重复工具政策，也不重复 schema 已经表达的约束。
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn tier(&self) -> Tier;
    fn origin(&self) -> ToolOrigin {
        ToolOrigin::Builtin
    }
    /// MCP 的原始服务器名；不能从转义后的限定名反推来源。
    fn mcp_server(&self) -> Option<&str> {
        None
    }
    /// 引擎决定基础声明面；延迟披露由 ToolScope 结合角色的读取和执行权限决定。
    fn declared_in(&self, engine: SessionEngine) -> bool {
        self.permitted_in(engine, crate::service::mode::Mode::Default)
    }
    /// 引擎 + 模式下是否允许执行。默认按内置白名单与风险等级判定；插件工具用
    /// 自己声明的 `modes`（模式词表）覆盖模式层。
    fn permitted_in(&self, engine: SessionEngine, mode: crate::service::mode::Mode) -> bool {
        crate::service::mode::mode_allows(engine, mode, self.name(), self.tier(), self.origin())
    }
    fn parallel_safe(&self) -> bool;
    fn def(&self) -> ToolDef;
    fn output_schema(&self) -> Option<&Value> {
        None
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>>;
}

/// 工具可见范围：同一个注册表在顶层会话和子代理里暴露的工具不同。
#[derive(Debug, Clone)]
pub struct ToolScope {
    plan_reviewer: bool,
    planning_helper: bool,
    evidence_reviewer: bool,
    read_only_agent: bool,
    pub(crate) boost_root: bool,
    pub(crate) turbo_root: bool,
    pub(crate) turbo_worker: bool,
    pub(crate) boost_worker: bool,
    pub(crate) read_only_turn: bool,
    review_revision: bool,
    pub(crate) swarm: Option<crate::swarm::Role>,
    pub(crate) swarm_leftovers: bool,
    /// 是否允许创建、停止和等待子代理（委托深度未满时才可用）。
    pub control_agents: bool,
    /// 是否在子代理里（`yield` 只对子代理开放）。
    pub subagent: bool,
    /// 是否为 Fusion lead 会话（`sidekick` 只对非子代理的 Fusion 会话开放）。
    pub fusion: bool,
    /// preset 快照的工具面策略；`None` 表示不限（普通会话与旧子代理）。
    pub policy: Option<crate::agents::ToolPolicy>,
    /// 来自子会话头，恢复时不按角色名推断交付格式。
    yield_schema: Option<Arc<Value>>,
    /// 当前提示可派发的固定角色；不包含 sidekick。
    pub roles: std::collections::BTreeMap<String, String>,
    /// 本次会话实际使用的 bash shell（随 `[tools.bash].shell` 决定）；用于生成 bash 工具描述。
    pub bash_shell: Option<crate::shell::ShellChoice>,
}

impl ToolScope {
    /// 顶层会话：所有代理控制工具都可用。
    pub fn top() -> Self {
        Self {
            plan_reviewer: false,
            planning_helper: false,
            evidence_reviewer: false,
            read_only_agent: false,
            boost_root: false,
            turbo_root: false,
            turbo_worker: false,
            boost_worker: false,
            read_only_turn: false,
            review_revision: false,
            control_agents: true,
            swarm: None,
            swarm_leftovers: false,
            subagent: false,
            fusion: false,
            policy: None,
            yield_schema: None,
            roles: [(
                crate::agents::preset::EXPLORER_ROLE.to_owned(),
                crate::agents::preset::EXPLORER_DESCRIPTION.to_owned(),
            )]
            .into(),
            bash_shell: crate::shell::detect().cloned(),
        }
    }

    /// 按会话状态构造：`delegation_depth` 决定代理控制面，preset 快照提供策略。
    pub fn for_session(
        state: &crate::session::state::SessionState,
        config: &crate::config::ResolvedConfig,
        roles: std::collections::BTreeMap<String, String>,
    ) -> Self {
        Self::for_metadata(&state.metadata(), config, roles)
    }

    pub(crate) fn for_metadata(
        state: &crate::session::state::SessionMetadata,
        config: &crate::config::ResolvedConfig,
        mut roles: std::collections::BTreeMap<String, String>,
    ) -> Self {
        if state.plan_active {
            roles.retain(|name, _| crate::agents::roles::plan_role(name));
        }
        let turbo_worker = state.session.agent_preset.as_deref()
            == Some(crate::agents::turbo::ROLE)
            || state.isolated_swarm;
        Self {
            swarm: state.swarm,
            swarm_leftovers: !state.session.is_subagent()
                && !state.plan_active
                && !state.turbo_root
                && !state.boost_root
                && crate::worktree::swarm::leftover::available(&config.home, &state.session.id),
            plan_reviewer: state.session.agent_preset.as_deref()
                == Some(crate::agents::preset::PLAN_REVIEWER)
                || state.session.id.starts_with(crate::ids::REVIEW_PREFIX),
            evidence_reviewer: state.evidence_reviewer,
            boost_root: state.boost_root,
            planning_helper: state.session.agent_preset.as_deref()
                == Some(crate::agents::planning::ROLE),
            turbo_root: state.turbo_root,
            turbo_worker,
            boost_worker: crate::agents::boost::managed(state.session.agent_preset.as_deref()),
            read_only_agent: state.read_only_agent || state.boost_root || state.turbo_root,
            read_only_turn: false,
            review_revision: state.review_revision,
            control_agents: state.swarm.is_none()
                && !state.boost_root
                && !state.turbo_root
                && !turbo_worker
                && crate::agents::roles::can_control_agents(
                    state.session.delegation_depth,
                    state.session.agent_preset.as_deref(),
                    config,
                ),
            subagent: state.session.is_subagent(),
            fusion: state.swarm.is_none()
                && !state.boost_root
                && !state.turbo_root
                && !state.session.is_subagent()
                && crate::config::model::is_fusion_selector(&state.model),
            policy: state.tool_policy.clone(),
            yield_schema: state.yield_schema.clone(),
            roles,
            bash_shell: crate::shell::resolve_configured(&config.tools.bash.shell).ok(),
        }
    }

    fn permits_tool(&self, tool: &dyn Tool) -> bool {
        match tool.origin() {
            // MCP 服务不受本地目录能力约束；插件只能经只读桥调用本地工具。
            ToolOrigin::Mcp | ToolOrigin::Plugin if self.planning_helper => false,
            ToolOrigin::Mcp | ToolOrigin::Plugin if self.turbo_worker && self.swarm.is_some() => {
                false
            }
            ToolOrigin::Mcp if self.turbo_root || self.turbo_worker => false,
            ToolOrigin::Mcp if self.plan_reviewer => self.evidence_reviewer,
            ToolOrigin::Plugin if self.plan_reviewer => false,
            _ => self.permits(tool.name()),
        }
    }
    pub(crate) fn permits(&self, name: &str) -> bool {
        if name == "swarm_worktree" {
            return self.swarm_leftovers && !self.read_only_turn && !self.read_only_agent;
        }
        if self.planning_helper {
            return matches!(name, "read" | "grep" | "find" | "yield");
        }
        if name == "turbo" {
            return self.turbo_root;
        }
        // 沿用普通工具权限，但不能绕过 Turbo 调度、切换任务模式或留下后台进程。
        if (self.turbo_root || self.turbo_worker)
            && matches!(
                name,
                "job" | "message_agent" | "plan" | "exit_plan" | "create_goal" | "update_goal"
            )
        {
            return false;
        }
        if name == "boost" {
            return self.boost_root;
        }
        if self.boost_root
            && (matches!(
                name,
                "plan"
                    | "exit_plan"
                    | "ask"
                    | "job"
                    | "list_agents"
                    | "message_agent"
                    | "image_gen"
            ) || ToolRegistry::is_goal_tool(name))
        {
            return false;
        }
        if self.read_only_agent && matches!(name, "write" | "edit") {
            return false;
        }
        if self.review_revision && name == "ask" {
            return false;
        }
        if self.plan_reviewer
            && !(if self.evidence_reviewer {
                crate::agents::plan_review::EVIDENCE_TOOLS
            } else {
                crate::agents::plan_review::TOOLS
            })
            .contains(&name)
        {
            return false;
        }
        if let Some(role) = self.swarm {
            if !role.permits(name) {
                return false;
            }
        } else if crate::swarm::TOOLS.contains(&name) {
            return false;
        }
        if name == "report" {
            // `report` 受 `[tools.report].enabled` 门控，开启后对所有角色（含 browser 等
            // Allow 白名单子代理）可见；仅显式 Deny 时隐藏。
            return !matches!(
                &self.policy,
                Some(crate::agents::ToolPolicy::Deny(names)) if names.contains("report")
            );
        }
        let visible = match name {
            "spawn_agent" => self.control_agents && !self.roles.is_empty(),
            "wait_agent" if self.plan_reviewer => self.control_agents && !self.roles.is_empty(),
            "sidekick" => self.fusion && self.control_agents,
            "stop_agent" | "retry_agent" | "wait_agent" => self.control_agents,
            "yield" => self.subagent,
            name if ToolRegistry::is_goal_tool(name) => !self.subagent,
            name if browser::BROWSER_TOOLS.contains(&name) => {
                // 浏览器工具仅对显式白名单包含它们的角色（如内置 browser 子代理）开放，
                // 避免向主编码会话和其它子代理注入 schema token。
                matches!(&self.policy, Some(crate::agents::ToolPolicy::Allow(names)) if names.contains(name))
            }
            _ => true,
        };
        visible
            && self
                .policy
                .as_ref()
                .is_none_or(|policy| policy.permits(name))
    }

    /// 禁止文档读取或 PTC 的角色保留直接入口，不为省 schema 擅自扩大权限。
    pub(crate) fn defers(&self, name: &str) -> bool {
        documentation::deferred(name) && self.permits("read") && self.permits("execute")
    }

    /// 只描述固定入口；具体调用仍须经过模式、参数和执行授权检查。
    fn route(
        &self,
        tool: &dyn Tool,
        engine: SessionEngine,
        ask_supported: bool,
        config: &ResolvedConfig,
    ) -> Option<catalog::Route> {
        use catalog::Route;
        let name = tool.name();
        if !self.permits_tool(tool)
            || !crate::service::mode::tool_enabled(name, tool.origin(), ask_supported, config)
        {
            return None;
        }
        let deferred = tool.origin() == ToolOrigin::Mcp || self.defers(name);
        if !deferred && tool.declared_in(engine) {
            return Some(Route::Direct);
        }
        if name == "execute"
            || !self.permits("execute")
            || !tool.declared_in(crate::service::mode::nested_engine(engine))
        {
            return None;
        }
        Some(if deferred {
            Route::Discover
        } else {
            Route::Hosted
        })
    }

    // 角色权限由会话快照决定，不随本轮执行模式变化。
    fn write_without_read(&self) -> bool {
        !self.permits("read") && self.permits("write")
    }

    fn description<'a>(&self, tool: &'a dyn Tool) -> std::borrow::Cow<'a, str> {
        if tool.name() == "read" && (!self.permits("edit") || !self.permits("execute")) {
            let mut text = String::from(
                "Read files, images or directories. Use query for JSON/JSONL; page large files.",
            );
            if self.evidence_reviewer {
                text.push_str(" Read supplied local:// plans, tool:// documentation and this session's artifact://outputs/ snapshots.");
            } else if self.plan_reviewer {
                text.push_str(" Read only workspace evidence and supplied local:// plans.");
            } else {
                text.push_str(" Read internal resources by URI.");
            }
            if self.permits("edit") {
                text.push_str(" Complete local lines include [path#TAG] and N│text for edit.");
            }
            return text.into();
        }
        if tool.name() == "grep" && !self.permits("edit") {
            return "Search recursively. Batch with paths or glob. Use structuredContent.reads for exact ranges; skip pages files, offset resumes one file.".into();
        }
        tool.description().into()
    }

    pub(crate) fn define(&self, tool: &dyn Tool) -> ToolDef {
        let mut definition = tool.def();
        if definition.description.is_none() || matches!(tool.name(), "read" | "grep") {
            definition.description = Some(self.description(tool).into_owned());
        }
        if tool.name() == "swarm"
            && let Some(role) = self.swarm
        {
            role.define(&mut definition);
        }
        if tool.name() == "bash" {
            if self.evidence_reviewer || self.turbo_root || self.turbo_worker {
                definition.description = Some(if self.evidence_reviewer {
                    "Run a foreground evidence probe. Do not change files or services; prefer native read tools. No background jobs or interactive approvals."
                } else if self.read_only_agent {
                    "Run a foreground check in the read-only Turbo workspace. No background jobs or additional directories."
                } else {
                    "Run a foreground command in the isolated Turbo workspace. No background jobs or additional directories."
                }.into());
                if let Some(properties) = definition.parameters["properties"].as_object_mut() {
                    for key in [
                        "async",
                        "lifecycle",
                        "sandbox_permissions",
                        "additional_directory",
                        "additional_directories",
                        "justification",
                    ] {
                        properties.remove(key);
                    }
                }
            } else {
                definition.description = Some(bash::description_for(self.bash_shell.as_ref()));
                if self.read_only_agent || self.read_only_turn {
                    bash::restrict_definition(&mut definition);
                }
            }
        }
        if (self.read_only_agent || self.read_only_turn) && tool.name() == "image_gen" {
            definition.description =
                Some("Generate or edit images in this session's artifact://images/ only.".into());
            if let Some(properties) = definition.parameters["properties"].as_object_mut() {
                properties.remove("output_path");
            }
        }
        if tool.name() == "yield"
            && let Some(schema) = &self.yield_schema
        {
            definition.parameters["properties"]["result"] = schema.as_ref().clone();
            definition.parameters["required"] = serde_json::json!(["report", "result"]);
        }
        if tool.name() == "spawn_agent" {
            let roles = serde_json::json!(self.roles.keys().collect::<Vec<_>>());
            definition.parameters["properties"]["role"]["enum"] = roles.clone();
            definition.parameters["properties"]["tasks"]["items"]["properties"]["role"]["enum"] =
                roles;
        }
        definition
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    builtins: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            builtins: vec![
                Arc::new(read::ReadTool),
                Arc::new(grep::GrepTool),
                Arc::new(find::FindTool),
                Arc::new(todo::TodoTool),
                Arc::new(job::JobTool),
                Arc::new(write::WriteTool),
                Arc::new(bash::BashTool),
                Arc::new(edit::EditTool),
                Arc::new(ask::AskTool),
                Arc::new(agent::SpawnAgentTool),
                Arc::new(agent::ListAgentsTool),
                Arc::new(agent::MessageAgentTool),
                Arc::new(agent::StopAgentTool),
                Arc::new(agent::RetryAgentTool),
                Arc::new(agent::WaitAgentTool),
                Arc::new(agent::YieldTool),
                Arc::new(agent::SidekickTool),
                Arc::new(crate::swarm::BoardTool("swarm")),
                Arc::new(crate::swarm::BoardTool("swarm_worktree")),
                Arc::new(crate::swarm::BoardTool("post_message")),
                Arc::new(crate::swarm::BoardTool("read_board")),
                Arc::new(crate::swarm::BoardTool("swarm_wait")),
                Arc::new(plan::PlanTool),
                Arc::new(boost::BoostTool),
                Arc::new(crate::turbo::TurboTool),
                Arc::new(plan::ExitPlanTool),
                Arc::new(clm::ClmContextTool),
                Arc::new(crate::tools::ptc::ExecuteTool),
                Arc::new(crate::skills::tool::SkillTool),
                Arc::new(webfetch::WebFetchTool),
                Arc::new(goal::GetGoalTool),
                Arc::new(goal::CreateGoalTool),
                Arc::new(goal::UpdateGoalTool),
                Arc::new(browser::BrowserRunTool),
                Arc::new(browser::BrowserSnapshotTool),
                Arc::new(browser::BrowserScreenshotTool),
                Arc::new(browser::BrowserPauseForUserTool),
                Arc::new(browser::BrowserCloseTool),
                Arc::new(image_gen::ImageGenTool),
                Arc::new(report::ReportTool),
            ],
        }
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.builtins
            .iter()
            .find(|tool| tool.name() == name)
            .cloned()
    }

    /// 模型可见的工具定义：内置工具 + 调用方传入的插件工具。
    ///
    /// 工具面只随引擎变化（模式不动 schema，保障请求前缀缓存稳定）；引擎判定走
    /// [`Tool::declared_in`]，配置开关与代理范围另外过滤。
    pub fn definitions(
        &self,
        engine: SessionEngine,
        ask_supported: bool,
        config: &ResolvedConfig,
        scope: ToolScope,
        extra: &[Arc<dyn Tool>],
    ) -> Vec<ToolDef> {
        self.builtins
            .iter()
            .chain(extra.iter())
            .filter(|tool| {
                scope.route(tool.as_ref(), engine, ask_supported, config)
                    == Some(catalog::Route::Direct)
            })
            .map(|tool| scope.define(tool.as_ref()))
            .collect()
    }

    /// 持久目标三件套；只在顶层会话可见。
    fn is_goal_tool(name: &str) -> bool {
        matches!(name, "get_goal" | "create_goal" | "update_goal")
    }

    pub fn all(&self) -> &[Arc<dyn Tool>] {
        &self.builtins
    }

    pub fn catalog(
        &self,
        snapshot: &moc_mcp::McpSnapshot,
        manager: Arc<moc_mcp::McpManager>,
        plugins: Vec<Arc<dyn Tool>>,
        scope: ToolScope,
    ) -> Result<catalog::ToolCatalog, ToolError> {
        catalog::ToolCatalog::new(self, snapshot, manager, plugins, scope)
    }
}

pub(crate) fn schema(properties: Value, required: &[&str]) -> Value {
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

pub fn resolve_tool_path(cwd: &std::path::Path, value: &str) -> Result<PathBuf, ToolError> {
    let supplied = std::path::Path::new(value);
    let joined = if supplied.is_absolute() {
        supplied.to_owned()
    } else {
        cwd.join(supplied)
    };
    match std::fs::canonicalize(&joined) {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(ToolError::new("E_ACCESS", error.to_string())),
    }
    let parent = joined
        .parent()
        .ok_or_else(|| ToolError::new("E_ACCESS", "invalid file path"))?;
    let parent = std::fs::canonicalize(parent).map_err(|error| {
        ToolError::new(
            "E_ACCESS",
            format!("cannot access parent directory: {error}"),
        )
    })?;
    let filename = joined
        .file_name()
        .ok_or_else(|| ToolError::new("E_ACCESS", "invalid filename"))?;
    Ok(parent.join(filename))
}

/// 写入目标越出工作区时，返回实际会写到的路径。
///
/// 已存在的目标直接 canonicalize。不存在的目标先展开最近一个已存在祖先上的符号链接，
/// 再按词法折叠剩余部分，所以工作区内的符号链接和末尾的 `..` 都不能把写入引到工作区外。
/// 返回 `None` 表示目标在工作区内或无法解析。
pub fn workspace_escape(
    cwd: &std::path::Path,
    value: impl AsRef<std::path::Path>,
) -> Option<PathBuf> {
    let supplied = value.as_ref();
    let root = std::fs::canonicalize(cwd).ok()?;
    let joined = if supplied.is_absolute() {
        supplied.to_owned()
    } else {
        cwd.join(supplied)
    };
    let landing = crate::sandbox::resolve_landing(&joined)?;
    (!landing.starts_with(&root)).then_some(landing)
}

/// 执行阶段复校验：授权入口与工具执行共用同一份沙盒策略。
///
/// 当目标路径命中当前调用在 `authorize` 阶段已验证通过的记录时直接放行；
/// 未命中（如绕过 `execute_tool` 的直接调用或派生新路径）则卸载到 blocking 池执行完整策略复检。
pub(crate) async fn ensure_path_access(
    ctx: &ToolCtx,
    value: &str,
    access: crate::sandbox::Access,
) -> Result<(), ToolError> {
    if ctx.permission.is_unsandboxed() || crate::resources::is_resource_uri(value) {
        return Ok(());
    }
    let path = std::path::Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.cwd.join(path)
    };
    if ctx
        .authorized_paths
        .iter()
        .any(|entry| entry.matches(&path, access))
    {
        return Ok(());
    }
    check_path_access_blocking(ctx, path, access).await
}

/// 强制绕过单次调用已授权缓存，在 blocking 池重新执行完整沙盒边界校验。
///
/// 用于 `create_dir_all` 之后或异步生成最终输出路径之后，防范目录创建与符号链接竞争逃逸。
pub(crate) async fn recheck_path_access(
    ctx: &ToolCtx,
    value: &str,
    access: crate::sandbox::Access,
) -> Result<(), ToolError> {
    if ctx.permission.is_unsandboxed() || crate::resources::is_resource_uri(value) {
        return Ok(());
    }
    let path = std::path::Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.cwd.join(path)
    };
    check_path_access_blocking(ctx, path, access).await
}

async fn check_path_access_blocking(
    ctx: &ToolCtx,
    path: PathBuf,
    access: crate::sandbox::Access,
) -> Result<(), ToolError> {
    let inputs = ctx.sandbox_policy_inputs();
    let target = path.clone();
    let decision = moc_shared::task::spawn_blocking(move || inputs.build().check(&target, access))
        .await
        .map_err(|error| ToolError::new("E_SANDBOX", error.to_string()))?;
    match decision {
        crate::sandbox::Decision::Allow => Ok(()),
        crate::sandbox::Decision::Ask | crate::sandbox::Decision::Deny => Err(ToolError::new(
            "E_SANDBOX_DENIED",
            format!(
                "[sandbox: file access denied under {} mode] {} is outside the allowed roots and was not approved",
                ctx.permission.as_str(),
                path.display()
            ),
        )),
    }
}

/// 异步检查路径是否命中 `sandbox.deny_read_paths`（用于会话上传目录等免授权读取路径）。
pub(crate) async fn ensure_read_not_denied(
    ctx: &ToolCtx,
    path: &std::path::Path,
) -> Result<(), ToolError> {
    if ctx.permission.is_unsandboxed() {
        return Ok(());
    }
    let inputs = ctx.sandbox_policy_inputs();
    let target = path.to_path_buf();
    let denied = moc_shared::task::spawn_blocking(move || inputs.build().denies_read(&target))
        .await
        .map_err(|error| ToolError::new("E_SANDBOX", error.to_string()))?;
    if denied {
        return Err(ToolError::new(
            "E_SANDBOX_DENIED",
            format!("read access to {} is denied by sandbox policy", path.display()),
        ));
    }
    Ok(())
}

/// 执行写入前再校验一次工作区边界，防止绕过授权入口的调用越界写入。
///
/// `full` 和 `yolo` 不受限制；`workspace` 与 `workspace-only` 都拒绝工作区外目标。生产路径使用
/// [`ensure_path_access`]，本函数保留给只检查工作区边界的调用方和测试。
pub fn ensure_workspace_write(
    cwd: &std::path::Path,
    permission: SessionPermission,
    value: impl AsRef<std::path::Path>,
) -> Result<(), ToolError> {
    if permission.is_unsandboxed() {
        return Ok(());
    }
    let Some(landing) = workspace_escape(cwd, value) else {
        return Ok(());
    };
    Err(ToolError::new(
        "E_PERMISSION_DENIED",
        format!(
            "{} is outside the session workspace and was not approved; approve the write from an interactive frontend or switch the session permission",
            landing.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(directory: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let root = directory.path().join("work");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        (
            root.canonicalize().unwrap(),
            outside.canonicalize().unwrap(),
        )
    }

    #[test]
    fn workspace_escape_only_reports_targets_outside_the_root() {
        let directory = tempfile::tempdir().unwrap();
        let (root, outside) = workspace(&directory);
        assert!(workspace_escape(&root, "src/main.rs").is_none());
        assert!(workspace_escape(&root, "src/new/deep.rs").is_none());
        assert!(workspace_escape(&root, "src/../src/main.rs").is_none());
        assert!(workspace_escape(&root, ".").is_none());
        let absolute = workspace_escape(&root, outside.join("notes.txt").display().to_string())
            .expect("绝对路径越界");
        assert_eq!(absolute, outside.join("notes.txt"));
        let parent = workspace_escape(&root, "../outside/notes.txt").expect("相对路径越界");
        assert_eq!(parent, outside.join("notes.txt"));
    }

    #[test]
    fn unresolved_parent_components_cannot_hide_an_escape() {
        let directory = tempfile::tempdir().unwrap();
        let (root, _) = workspace(&directory);
        // 末尾的组件还不存在，`..` 要等 create_dir_all 补出组件后才折叠：必须按词法折叠
        // 后的结果判断，不能因为字面路径带 `..` 就当它在工作区内。
        for value in ["z/../../x", "y/deep/../../../../x"] {
            let escape = workspace_escape(&root, value).expect("尾段 `..` 必须判为越界");
            assert!(
                !escape.starts_with(&root),
                "{value} -> {}",
                escape.display()
            );
        }
        // landing 是规范化路径：macOS 上 tempdir 在 /var，canonical 是 /private/var。
        let base = directory.path().canonicalize().unwrap();
        let absolute = root.join("z/../../x").display().to_string();
        let escape = workspace_escape(&root, &absolute).expect("绝对路径变体必须判为越界");
        assert_eq!(escape, base.join("x"));
        // 对照组：已存在组件上的 `..` 和其它越界照样拒绝，工作区内的路径不受影响。
        assert!(workspace_escape(&root, "src/new/deep.rs").is_none());
        assert_eq!(
            workspace_escape(&root, "src/../../evil2.txt").expect("已存在组件上的 `..` 越界"),
            base.join("evil2.txt")
        );
        assert_eq!(
            workspace_escape(&root, "../outside/notes.txt").expect("父级相对路径越界"),
            base.join("outside/notes.txt")
        );
    }

    #[test]
    fn unapproved_writes_outside_the_workspace_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let (root, outside) = workspace(&directory);
        let error =
            ensure_workspace_write(&root, SessionPermission::Workspace, "z/../../x").unwrap_err();
        assert_eq!(error.code, "E_PERMISSION_DENIED");
        assert!(error.message.contains("outside the session workspace"));
        assert!(
            ensure_workspace_write(
                &root,
                SessionPermission::Workspace,
                outside.join("absolute.txt")
            )
            .is_err()
        );
        assert!(
            ensure_workspace_write(
                &root,
                SessionPermission::WorkspaceOnly,
                outside.join("absolute.txt")
            )
            .is_err(),
            "workspace-only 也必须拒绝工作区外写入"
        );
        // 无沙盒权限以及工作区内的目标都不受限制。
        assert!(ensure_workspace_write(&root, SessionPermission::Full, "z/../../x").is_ok());
        assert!(
            ensure_workspace_write(&root, SessionPermission::Workspace, "src/new/deep.rs").is_ok()
        );
        assert!(
            ensure_workspace_write(
                &root,
                SessionPermission::Workspace,
                root.join("src/main.rs")
            )
            .is_ok()
        );
        // 只读的 MOC 内部 URI 不算越界：写入会被 ResourceRouter 直接拒绝。
        assert!(workspace_escape(&root, "artifact://artifacts/out.txt").is_none());
        assert!(workspace_escape(&root, "plain://dir/file").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_escape_follows_symlinks_out_of_the_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let (root, outside) = workspace(&directory);
        std::fs::write(outside.join("target.txt"), "outside\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir-link")).unwrap();
        std::os::unix::fs::symlink(outside.join("target.txt"), root.join("file-link")).unwrap();
        // 在目录链接下新建文件、写指向外部文件的链接，都必须判为越界。
        let escaped = workspace_escape(&root, "dir-link/new.txt").expect("目录链接逃逸");
        assert_eq!(escaped, outside.join("new.txt"));
        let file = workspace_escape(&root, "file-link").expect("文件链接逃逸");
        assert_eq!(file, outside.join("target.txt"));
        // 工作区内的链接照常写入，不能误报。
        std::os::unix::fs::symlink(root.join("src"), root.join("internal-link")).unwrap();
        assert!(workspace_escape(&root, "internal-link/main.rs").is_none());
    }
}
