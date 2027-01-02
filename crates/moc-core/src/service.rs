//! core 的公开入口、生命周期管理和 JSON-RPC 服务实现。

pub(crate) mod plugin_events;
mod plugin_persistence;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use moc_llm::Client;
use moc_protocol::methods::{ClientCapabilities, ClientInfo, SkillsCompactSnapshot};
use moc_protocol::{RpcError, UpdateSink};
use parking_lot::RwLock;
use tokio::sync::Mutex;

use crate::CoreConfig;
use crate::config::ResolvedConfig;
use crate::error::CoreError;
use crate::session::SessionTable;
use crate::tools::{JobManager, ToolRegistry};

/// 单轮提示以 `FINISH_SUSPENDED` 结束时的结构化元信息，供子代理收尾与自动恢复监督器消费。
#[derive(Debug, Clone)]
pub(crate) struct SuspendExecutionMeta {
    pub reason: moc_protocol::methods::SuspendReasonKind,
    pub detail: Option<String>,
    pub rate_key: crate::concurrency::RateKey,
    pub retry_after: Option<std::time::Duration>,
    pub max_attempts: u32,
    pub max_backoff_secs: f64,
    pub max_concurrency: Option<usize>,
    pub auto_resume_window_secs: u64,
}

/// 已加载会话的运行时状态，只在内存里，不写入 JSONL。
pub(crate) struct SessionRuntime {
    pub approval: parking_lot::Mutex<approval::Task>,
    /// 仅蜂群根会话按需创建；所有成员共用这一把串行提交锁。
    pub swarm: std::sync::OnceLock<Arc<Mutex<crate::swarm::Store>>>,
    pub turbo: crate::turbo::Runtime,
    pub turbo_boundary: parking_lot::RwLock<Option<Arc<crate::turbo::Boundary>>>,
    pub anchors: Arc<crate::hashline::AnchorStore>,
    pub jobs: Arc<JobManager>,
    /// 主对话独占的 Responses 连接；不同会话和子代理不能共享续接状态。
    pub responses: moc_llm::ResponsesSession,
    pub image_limits: prompt::recovery::LearnedLimits,
    context_files: parking_lot::Mutex<Arc<runtime::ContextFilesCache>>,
    pub plugin_prompt: parking_lot::Mutex<Option<prompt::prefix::PluginPrompt>>,
    pub reminders: tokio::sync::Mutex<crate::system_prompt::reminder::ReminderState>,
    pub loaded_skills: Arc<RwLock<crate::skills::LoadedSkills>>,
    pub steering: Mutex<management::Steering>,
    /// 代理间消息的收件箱。运行中的提示在两轮之间取走消息并写入会话。
    pub agent_inbox: Mutex<crate::agents::AgentInbox>,
    /// 子代理提示锁先于 finish 释放；收尾屏障阻止下一轮 prepare 与旧 finish 交错。
    pub agent_finishing: AtomicBool,
    pub agent_finish_notify: tokio::sync::Notify,
    #[cfg(test)]
    pub agent_finish_gate: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    pub guard: parking_lot::Mutex<Option<Arc<prompt::guard::PromptGuard>>>,
    /// 本进程是否允许该会话的目标自动续跑；不落库，会话加载时恒为 `false`，
    /// 由 `session/goal` 的 create/resume 或 `create_goal`/`update_goal` 工具置位。
    /// armed 位与代际打包在同一个字，见 [`crate::goal::GoalArmed`]。
    pub goal_armed: crate::goal::GoalArmed,
    /// 仅保留自动续跑的证据指纹，不参与续跑判定或持久化。
    pub goal_progress: crate::goal::progress::Progress,
    /// 正在跑的 goal 目标 ID（覆盖 `/goal <objective>` 首轮与后续 `goal_round`）；
    /// `/goal pause` 用它识别该不该中止当前提示。
    pub goal_active_id: parking_lot::Mutex<Option<String>>,
    /// 目标操作串行化：RPC 与工具侧的读-改-写互斥。
    pub goal_op: tokio::sync::Mutex<()>,
    /// Grok Build 两遍压缩中提前摘要（prefire）的状态；用同步原语实现，不跨任务持有异步锁。
    pub grok_prefire: crate::compact::grok_build::prefire::PrefireState,
    /// 临时授权按根权限代次隔离，迟到的审批只能写进已失效的旧集合。
    sandbox_grants: parking_lot::Mutex<runtime::SessionGrants>,
    /// 会话级临时目录与 HOME overlay；runner 不可用时为空。
    pub sandbox_scratch: Option<Arc<crate::sandbox::SandboxScratch>>,
    /// 最近一次在线 `control` 连接的能力快照，供离线后台续跑参考。
    pub last_control_caps: parking_lot::Mutex<Option<operation::ClientCapabilitySnapshot>>,
    /// 本轮以 `FINISH_SUSPENDED` 退出时的瞬态上下文，由 `agents::lifecycle::finish` 消费。
    pub pending_suspend: parking_lot::Mutex<Option<SuspendExecutionMeta>>,
}

pub(crate) mod approval;
pub(crate) mod control;
pub(crate) mod events;
pub(crate) mod interactions;
pub(crate) mod operation;
pub(crate) mod pause;
mod plugin_support;
pub(crate) mod queue;
pub(crate) use plugin_support::emit_session_config_changed;
pub(crate) use plugin_support::flush_plugin_notices;
pub(crate) use plugin_support::plugin_context;
pub(crate) use plugin_support::plugin_tools_of;
mod bootstrap;
mod observation;
pub use observation::{CallOutcome, CallPhase, ModelCall};
mod decision;
mod errors;
mod frontend;
mod runtime;
pub(crate) use errors::invalid_params;
pub(crate) use errors::protocol_to_rpc;
pub(crate) use errors::to_rpc;

struct CachedPluginHost {
    canonical_cwd: PathBuf,
    host: Arc<moc_plugin::PluginHost>,
    last_checked: tokio::time::Instant,
}

/// 项目级插件宿主缓存：记录单调检查时间与原始 cwd 到规范化键的映射，
/// 使新鲜度窗口内的热查找以 O(1) 内存命中返回，零文件系统系统调用。
#[derive(Default)]
pub(crate) struct PluginHostCache {
    entries: HashMap<PathBuf, CachedPluginHost>,
    canonical_keys: HashMap<PathBuf, PathBuf>,
    generation: u64,
}

impl PluginHostCache {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn expire_all_for_test(&mut self) {
        let expired = tokio::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .unwrap_or_else(tokio::time::Instant::now);
        for entry in self.entries.values_mut() {
            entry.last_checked = expired;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.canonical_keys.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn remove(&mut self, scope_key: &std::path::Path) {
        self.entries.remove(scope_key);
        self.canonical_keys
            .retain(|_, target| target.as_path() != scope_key);
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn remove_if_same(
        &mut self,
        scope_key: &std::path::Path,
        expected: &Arc<moc_plugin::PluginHost>,
    ) {
        if self
            .entries
            .get(scope_key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.host, expected))
        {
            self.remove(scope_key);
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn get(&self, scope_key: &std::path::Path) -> Option<Arc<moc_plugin::PluginHost>> {
        if let Some(entry) = self.entries.get(scope_key) {
            return Some(Arc::clone(&entry.host));
        }
        let key = self.canonical_keys.get(scope_key)?;
        self.entries.get(key).map(|entry| Arc::clone(&entry.host))
    }

    pub(crate) fn get_fresh(
        &self,
        raw_scope_key: &std::path::Path,
        now: tokio::time::Instant,
        ttl: std::time::Duration,
    ) -> Option<(PathBuf, Arc<moc_plugin::PluginHost>)> {
        if let Some(entry) = self.entries.get(raw_scope_key) {
            if now.saturating_duration_since(entry.last_checked) < ttl {
                return Some((entry.canonical_cwd.clone(), Arc::clone(&entry.host)));
            }
            return None;
        }
        let key = self.canonical_keys.get(raw_scope_key)?;
        let entry = self.entries.get(key)?;
        if now.saturating_duration_since(entry.last_checked) < ttl {
            return Some((entry.canonical_cwd.clone(), Arc::clone(&entry.host)));
        }
        None
    }

    pub(crate) fn refresh_if_matching(
        &mut self,
        raw_scope_key: &std::path::Path,
        scope_key: &std::path::Path,
        stamp: u64,
        now: tokio::time::Instant,
    ) -> Option<Arc<moc_plugin::PluginHost>> {
        let entry = self.entries.get_mut(scope_key)?;
        if entry.host.stamp() != stamp {
            return None;
        }
        entry.last_checked = now;
        let host = Arc::clone(&entry.host);
        if raw_scope_key != scope_key {
            self.canonical_keys
                .insert(raw_scope_key.to_path_buf(), scope_key.to_path_buf());
        }
        Some(host)
    }

    pub(crate) fn insert(
        &mut self,
        raw_scope_key: &std::path::Path,
        scope_key: PathBuf,
        canonical_cwd: PathBuf,
        host: Arc<moc_plugin::PluginHost>,
        now: tokio::time::Instant,
        expected_generation: u64,
    ) {
        if self.generation != expected_generation {
            return;
        }
        if raw_scope_key != scope_key.as_path() {
            self.canonical_keys
                .insert(raw_scope_key.to_path_buf(), scope_key.clone());
        }
        self.entries.insert(
            scope_key,
            CachedPluginHost {
                canonical_cwd,
                host,
                last_checked: now,
            },
        );
    }
}

/// core 进程内共享状态。
pub(crate) struct CoreInner {
    pub(super) frontends: frontend::Frontends,
    pub config: RwLock<Arc<ResolvedConfig>>,
    pub boot: CoreConfig,
    pub injected_settings: Option<toml::Value>,
    pub config_write: Mutex<()>,
    pub config_epoch: tokio::sync::RwLock<()>,
    /// 不跨 await；发布配置与实际创建受控进程时的共同提交点。
    pub policy_epoch: RwLock<u64>,
    pub provider_gates: RwLock<HashMap<String, Arc<crate::concurrency::ProviderGate>>>,
    pub client: Client,
    model_observer: std::sync::OnceLock<observation::Observer>,
    pub context_views: parking_lot::Mutex<context::Views>,
    pub history_transfers: parking_lot::Mutex<history::Transfers>,
    pub sessions: Arc<SessionTable>,
    pub tools: ToolRegistry,
    /// 进程内全局单调递增的连接号分配器，确保多 `CoreServer` 或重连下 ID 不碰撞。
    pub next_connection: AtomicU64,
    pub capabilities: RwLock<HashMap<u64, ClientCapabilities>>,
    pub clients: RwLock<HashMap<u64, ClientInfo>>,
    /// 接收全局通知（`session/status_updated`、`skills/progress`）的连接表。
    pub global_sinks: Arc<parking_lot::Mutex<HashMap<u64, UpdateSink>>>,
    /// 每会话事件中心与运行投影（同步锁访问，避免提交钩子与附着阻塞）。
    pub session_hubs: parking_lot::Mutex<HashMap<String, Arc<events::SessionEventHub>>>,
    /// 每个会话曾经分配过的最大 epoch，确保卸载再加载时 epoch 严格递增。
    pub session_epochs: parking_lot::Mutex<HashMap<String, u64>>,
    /// 进程内全局单调递增的会话状态版本号分配器（从 1 起，保留 0 给磁盘冷扫描），
    /// 确保会话经空闲维护或 unload 重建 `SessionEventHub` 后 `status_version` 永不回退。
    pub next_status_version: Arc<AtomicU64>,
    /// Core 同步操作注册表（准入、取消、原子交接）。
    pub operations: Arc<operation::OperationRegistry>,
    /// Core 统一待决交互协调器（ask / 权限确认）。
    pub interactions: Arc<interactions::InteractionRegistry>,
    /// 进程级 `skills/compact` 当前/最近投影快照。
    pub skills_compact: parking_lot::Mutex<Option<SkillsCompactSnapshot>>,
    pub runtimes: Mutex<HashMap<String, Arc<SessionRuntime>>>,
    pub project_configs: Arc<RwLock<HashMap<PathBuf, Arc<ResolvedConfig>>>>,
    /// 每个项目（cwd）一个 MCP 管理器，键与 `project_configs` 相同。
    pub mcp_managers: Mutex<HashMap<PathBuf, Arc<moc_mcp::McpManager>>>,
    /// 每个项目的 MCP 配置解析错误（例如 `mcp.json` 语法错误）；成功解析后清除。
    pub mcp_config_errors: RwLock<HashMap<PathBuf, String>>,
    /// 接收 `mcp/status_updated` 扇出的连接表；死连接在发送失败时惰性剔除。
    pub mcp_status_sinks: Arc<parking_lot::Mutex<HashMap<u64, (u64, UpdateSink)>>>,
    /// 监听各项目 MCP 状态版本号并扇出给前端的后台任务。
    pub mcp_watchers: Mutex<tokio::task::JoinSet<()>>,
    pub skill_indexes: Arc<RwLock<HashMap<PathBuf, Arc<crate::skills::SkillIndex>>>>,
    /// 技能目录监听器及其已注册的根目录，由 Core 与阻塞任务共享。
    skill_watcher: Arc<parking_lot::Mutex<runtime::SkillWatcher>>,
    /// 各活跃工作区的常驻增量文件索引与 OS 文件监听器，供 `@` 文件补全零遍历查询。
    pub workspace_files: Arc<crate::resources::workspace_index::WorkspaceFileIndex>,
    /// 每个项目一个插件宿主，键与 `project_configs` 相同；内置短新鲜度 TTL 与规范化路径缓存。
    pub plugin_hosts: Mutex<PluginHostCache>,
    #[cfg(test)]
    pub(crate) plugin_scan_count: std::sync::atomic::AtomicUsize,
    pub ptc_host: Mutex<Option<Arc<crate::tools::ptc::PtcHost>>>,
    /// 本进程内子代理的运行状态。历史以持久化的 transcript 为准。
    pub agents: Mutex<crate::agents::AgentRegistry>,
    /// 进程级子代理自动恢复监督器（处理上游 429 与瞬态故障）。
    pub supervisor: Arc<crate::agents::AgentSupervisor>,
    /// 内置 agent preset 注册表；插件 preset 按工作区在 spawn 时并入。
    pub agent_presets: crate::agents::PresetRegistry,
    pub agent_tasks: Mutex<tokio::task::JoinSet<()>>,
    pub prompts: Mutex<tokio::task::JoinSet<()>>,
    pub shutdown: tokio_util::sync::CancellationToken,
    /// 进程级优雅停机休眠标志：置位后取消信号按休眠保存（`Suspended`）而非人工终止（`Stopped`）。
    pub hibernating: AtomicBool,
    /// 正在休眠的会话树 ID 集合。
    pub hibernating_sessions: RwLock<std::collections::HashSet<String>>,
    /// 用户显式发起 `session/cancel` 正在收尾中的会话 ID 集合（优先于休眠，确保 Esc 必为 Cancelled）。
    pub user_cancelled_sessions: RwLock<std::collections::HashSet<String>>,
    pub sandbox_support: crate::sandbox::SandboxSupport,
    /// 读过 `web/state` 的连接的 `web/state_updated` 扇出表；键为连接号。
    /// 连接断开没有回调，死连接在下次扇出发送失败时剔除。
    pub web_state_sinks: parking_lot::Mutex<HashMap<u64, UpdateSink>>,
    /// 读过 `web/session_meta` 的连接的 `web/session_meta_updated` 扇出表；键为连接号。
    pub web_session_meta_sinks: parking_lot::Mutex<HashMap<u64, UpdateSink>>,
    /// 串行化 `workspace/git_switch`，避免并发切换/暂存互相踩踏。
    pub git_switch_lock: Mutex<()>,
    /// 进程级共享浏览器实例管理器（懒启动单 Chromium + 按根会话隔离标签页/上下文）。
    pub browser: Arc<moc_browser::BrowserManager>,
    /// 浏览器事件广播任务是否已启动（惰性启动，兼容同步构造测试）。
    pub browser_fanout_started: AtomicBool,
    /// 后台空闲资源回收循环是否已启动（惰性启动，兼容同步构造测试）。
    pub maintenance_started: AtomicBool,
    /// 各项目工作区（规范化 cwd）最近一次被访问的时间戳，用于回收长期未用的项目级缓存。
    pub cwd_last_used: parking_lot::Mutex<HashMap<PathBuf, std::time::Instant>>,
    /// 工具问题反馈的异步压缩去重写入器（按月写入 `$MOC_HOME/reports/`）。
    pub report_sink: crate::tools::report::ReportSink,
    /// 在线模型价格目录与本地缓存管理器。
    pub pricing: Arc<crate::pricing::PricingService>,
    /// 后台在线模型价格定时同步循环是否已启动。
    pub pricing_sync_started: AtomicBool,
    /// 上次后台检查工作树回收条件的时间（Unix 毫秒）。
    pub last_worktree_gc_ms: AtomicU64,
    pub worktree_report: parking_lot::Mutex<(u64, u32, u64)>,
    pub swarm_cleanup: parking_lot::Mutex<HashMap<u64, crate::worktree::swarm::cleanup::Ticket>>,
    pub worktree_departures: parking_lot::Mutex<std::collections::HashSet<String>>,
}

/// 代理运行时，通过协议层的 [`moc_protocol::AgentService`] 对外提供服务。
#[derive(Clone)]
pub struct Core {
    pub(crate) inner: Arc<CoreInner>,
    pub(crate) frontend: Option<Arc<frontend::Registration>>,
}

/// 各前端共用的具体服务端句柄（协议层 `Server` 已按 `dyn AgentService` 类型擦除）。
#[derive(Clone)]
pub struct CoreServer {
    server: Arc<moc_protocol::Server>,
}

/// 把一次完成的模型请求计入会话用量统计；统计 entry 不会出现在模型看到的历史里。
///
/// `ttft_ms` 是首 token 等待；非流式请求与失败请求没有首 token，传 `None`，
/// 这样平均值不会被吞掉一次请求的整段等待。
pub(crate) async fn record_model_usage(
    inner: &CoreInner,
    session_id: &str,
    model: &str,
    usage: moc_llm::Usage,
    active_ms: u64,
    ttft_ms: Option<u64>,
    outcome: CallOutcome,
) -> Result<(), CoreError> {
    inner
        .sessions
        .append(
            session_id,
            crate::session::entries::EntryPayload::Usage {
                model: model.to_owned(),
                usage,
                active_ms,
                ttft_ms,
                outcome,
            },
        )
        .await
        .map(|_| ())
}

/// `session_usage` 的聚合范围：仅扫描根会话子树并按 `parent_session_id` 广度优先遍历
/// 全部后代；被各层父会话标记为孤儿的子树整体排除（与回退后自身用量收缩同口径）。
/// 直接返回携带轻量用量投影的摘要，避免为统计把子会话逐个加载进内存。
async fn usage_descendants(
    inner: &CoreInner,
    root: &str,
) -> Result<
    Vec<(
        moc_protocol::methods::UsageSource,
        crate::session::store::PersistedSessionSummary,
    )>,
    RpcError,
> {
    use moc_protocol::methods::UsageSource;
    let descendants = inner
        .sessions
        .descendant_summaries(root)
        .await
        .map_err(to_rpc)?;
    let mut by_parent: std::collections::HashMap<
        String,
        Vec<crate::session::store::PersistedSessionSummary>,
    > = std::collections::HashMap::new();
    for summary in descendants {
        if let Some(parent_id) = summary.info.parent_session_id.clone() {
            by_parent.entry(parent_id).or_default().push(summary);
        }
    }
    let mut found = Vec::new();
    let mut queue: VecDeque<String> = VecDeque::from([root.to_owned()]);
    let mut seen: BTreeSet<String> = BTreeSet::from([root.to_owned()]);
    while let Some(parent) = queue.pop_front() {
        let Some(children) = by_parent.remove(&parent) else {
            continue;
        };
        let orphans = inner.sessions.orphan_marks(&parent).await;
        for child in children {
            if orphans.contains(&child.info.id) || !seen.insert(child.info.id.clone()) {
                continue;
            }
            let source = if child.info.agent_preset.as_deref()
                == Some(crate::agents::preset::SIDEKICK_PRESET)
            {
                UsageSource::Sidekick
            } else {
                UsageSource::Subagent
            };
            queue.push_back(child.info.id.clone());
            found.push((source, child));
        }
    }
    Ok(found)
}

pub(crate) mod browser_api;
mod config_api;
mod debug_info;
pub(crate) mod export;
pub(crate) mod git;
pub(crate) use git::git_ignore_paths;
mod inspect;
mod mcp_api;
pub(crate) mod permissions;
mod plugin_api;
mod resource_api;
mod session_api;
mod session_config;
mod skills_api;
mod usage;
mod worktree_api;

mod protocol;

/// load 系结果的 armed 补丁：`SessionTable` 读不到本进程 runtime，这里统一补；
/// 冷加载会话没有 runtime 记录，armed 天然为 `false`（续跑不自行复活）。
async fn goal_with_armed(
    inner: &Arc<CoreInner>,
    session_id: &str,
    record: &Arc<crate::session::SessionRecord>,
) -> Option<moc_protocol::methods::GoalView> {
    let runtime = inner.runtime(session_id).await;
    let state = record.state.lock().await;
    crate::goal::view(
        state.goal.as_ref(),
        state.goal_rounds_started,
        runtime.goal_armed.is_armed(),
    )
}

#[cfg(test)]
mod compression_tests;

mod bash;
mod btw;
mod context;
pub(crate) mod contract;
mod executables;
mod history;
pub(crate) mod management;
pub(crate) mod mode;
pub(crate) mod model;
pub(crate) mod prompt;
