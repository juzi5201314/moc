//! 配置文件的结构化 schema 与项目默认值。

use std::collections::BTreeMap;

use serde::Deserialize;

use super::model::ModelCatalog;
use crate::error::CoreError;
use moc_i18n::t;
use moc_protocol::SessionPermission;

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ConfigDocument {
    /// 用户界面语言：auto 跟随系统环境，或显式 zh/en。
    pub language: String,
    pub network: super::network::NetworkConfig,
    pub models: ModelCatalog,
    pub plan: PlanConfig,
    pub providers: BTreeMap<String, super::model::ProviderDocument>,
    pub tools: ToolsConfig,
    pub sandbox: SandboxConfig,
    pub compaction: CompactionConfig,
    pub limits: LimitsConfig,
    pub system_prompt: SystemPromptConfig,
    pub git: GitConfig,
    pub worktree: WorktreeConfig,
    pub context_files: ContextFilesConfig,
    pub workspace: WorkspaceConfig,
    pub session: SessionDocument,
    pub mcp: moc_mcp::McpDocument,
    pub skills: SkillsConfig,
    pub plugins: PluginsConfig,
    pub web_fetch: WebFetchConfig,
    pub agents: AgentsConfig,
    pub swarm: SwarmConfig,
    pub boost: BoostConfig,
    pub turbo: TurboConfig,
    pub features: FeaturesConfig,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BoostConfig {
    /// 包括第一轮；0 表示不限轮次。
    pub max_rounds: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurboStrategy {
    #[default]
    Auto,
    SameDirection,
    SameModel,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurboConfig {
    pub max_helpers: usize,
    pub max_worktrees: usize,
    pub max_verifications: usize,
    pub selection: moc_protocol::TurboSelection,
    pub models: Vec<String>,
    pub strategy: TurboStrategy,
}

impl Default for TurboConfig {
    fn default() -> Self {
        Self {
            max_helpers: 6,
            max_worktrees: 3,
            max_verifications: 1,
            selection: Default::default(),
            models: vec!["inherit".into()],
            strategy: Default::default(),
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlanConfig {
    pub review: ReviewConfig,
    pub unattended_strategy: UnattendedStrategy,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnattendedStrategy {
    #[default]
    Normal,
    Recommended,
    Boost,
    Swarm,
    Turbo,
}
impl UnattendedStrategy {
    pub fn resolve(
        self,
        recommended: Option<moc_protocol::PlanStrategy>,
    ) -> Option<moc_protocol::PlanStrategy> {
        use moc_protocol::PlanStrategy::*;
        Some(match self {
            Self::Normal => Normal,
            Self::Boost => Boost,
            Self::Swarm => Swarm,
            Self::Turbo => Turbo,
            Self::Recommended => recommended?,
        })
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    pub mode: ReviewMode,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    #[default]
    Manual,
    Auto,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SwarmConfig {
    pub max_members: usize,
    pub max_worktrees: usize,
    pub require_approval: bool,
    pub models: BTreeMap<moc_protocol::methods::SwarmKind, String>,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            max_members: 16,
            max_worktrees: 3,
            require_approval: false,
            models: BTreeMap::new(),
        }
    }
}

/// `[features]` 段：特性注册表自有开关的覆盖值；键=bool。
///
/// 只接受 [`moc_protocol::features::features_owned_keys`] 列出的键（当前
/// `clm`、`ptc`）；挂在已有配置段上的 flag（如 `tools.browser.enabled`）须回到
/// 原段配置，在 `[features]` 里写会被校验拒绝并指向正确路径。
pub type FeaturesConfig = BTreeMap<String, bool>;

pub(super) fn validate_features(features: &FeaturesConfig) -> Result<(), CoreError> {
    use moc_protocol::features::{FEATURES, FlagToggle, features_owned_keys};
    for key in features.keys() {
        match FEATURES.iter().find(|spec| spec.key == key.as_str()) {
            Some(spec) if spec.toggle == FlagToggle::Features => {}
            Some(spec) => {
                let FlagToggle::Existing(path) = spec.toggle else {
                    unreachable!("刚判过非 Features")
                };
                return Err(CoreError::Config(
                    t!("core.err.features_controlled_by", key = key, path = path).into_owned(),
                ));
            }
            None => {
                let keys: Vec<_> = features_owned_keys().collect();
                return Err(CoreError::Config(
                    t!(
                        "core.err.features_unknown_key",
                        key = key,
                        keys = keys.join(", ")
                    )
                    .into_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// `[agents]` 段：子代理委托约束与自动恢复配置。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsConfig {
    /// 允许的最大委托深度：`1` 表示子代理不能再 spawn（旧行为）。
    pub max_depth: u32,
    /// 子代理遭遇限流或瞬态上游故障后，内核自动探测恢复的最大窗口（秒）；`0` 表示禁用自动探测。
    pub auto_resume_window_secs: u64,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            max_depth: 1,
            auto_resume_window_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsConfig {
    pub enabled: bool,
    pub moc_user: bool,
    pub moc_project: bool,
    pub agents_user: bool,
    pub agents_project: bool,
    /// 额外扫描目录；支持 `~` 展开。
    pub dirs: Vec<String>,
    /// 按名称禁用的 skill。
    pub disable: Vec<String>,
    /// `<skills>` 目录预算：占上下文窗口的百分比（0 表示只用下限）。
    pub catalog_budget_percent: u64,
    /// `<skills>` 目录预算下限（token）；预算取比例值与它的较大者。
    pub catalog_budget_min_tokens: u64,
    /// 单条 description 的截断长度（字符）。
    pub description_max_chars: usize,
}

impl SkillsConfig {
    /// `<skills>` 目录预算（token）：上下文窗口的百分比预算与下限取较大者。
    pub fn catalog_budget_tokens(&self, context_window: u64) -> u64 {
        let by_percent = context_window.saturating_mul(self.catalog_budget_percent) / 100;
        by_percent.max(self.catalog_budget_min_tokens)
    }
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            moc_user: true,
            moc_project: true,
            agents_user: true,
            agents_project: true,
            dirs: Vec::new(),
            disable: Vec::new(),
            catalog_budget_percent: 1,
            catalog_budget_min_tokens: 8000,
            description_max_chars: 1024,
        }
    }
}

mod plugins;
pub use plugins::HOST_PLUGIN_KEYS;
pub use plugins::PluginsConfig;
pub use plugins::is_plugin_key;
pub(super) use plugins::validate_plugins;
mod tools;
pub use tools::BashConfig;
pub use tools::BrowserProfileMode;
pub use tools::BrowserToolConfig;
pub use tools::EditConfig;
pub use tools::FindConfig;
pub use tools::GrepConfig;
pub use tools::PtcConfig;
pub use tools::ReadConfig;
pub use tools::TodoConfig;
pub use tools::ToolsConfig;
pub use tools::WriteConfig;
pub(super) use tools::validate_ptc;
pub(super) use tools::validate_tools;

/// 沙盒拒绝访问时的策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnDenied {
    /// 向用户申请一次（或本会话）授权。
    #[default]
    Ask,
    /// 直接拒绝，不发起权限询问。
    Deny,
}

/// 沙盒与路径权限配置。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfig {
    /// 新会话的初始权限，默认使用工作区沙盒。
    pub default_mode: SessionPermission,
    /// 沙盒 Shell 网络总开关，关闭时不允许外部网络或宿主回环。
    pub network: bool,
    /// 允许外部联网。仅在开启网络时生效；关闭后只允许回环连接。
    pub external_network: bool,
    /// 沙盒拒绝时的策略。
    pub on_denied: OnDenied,
    /// 是否允许模型申请 `full`（沙盒外）执行一次。
    pub allow_unsandboxed: bool,
    /// Linux 下是否把 `$HOME` 挂成会话级 copy-on-write 层。
    pub overlay_home: bool,
    pub share_host_tmp: bool,
    pub share_tool_paths: bool,
    pub(crate) allowed_read_dirs: Vec<crate::sandbox::Directory>,
    /// 视同工作目录默认允许的文件夹（免确认读写及删除严格子项）；支持 `~` 与 `re:` 正则，目录暂不存在亦合法。
    pub allowed_dirs: Vec<String>,
    /// 默认免确认放行的单段命令前缀或 `re:` 正则（永不绕过 Critical 毁灭命令与语法硬拒）。
    pub allowed_commands: Vec<String>,
    /// 额外只读路径；支持 `~`，加载时必须存在。
    pub extra_read_paths: Vec<String>,
    /// 额外可读写路径；支持 `~`，加载时必须存在。
    pub extra_write_paths: Vec<String>,
    /// 强制拒绝读取的路径；优先于允许列表。
    pub deny_read_paths: Vec<String>,
    /// 强制拒绝写入的路径；优先于允许列表。
    pub deny_write_paths: Vec<String>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            default_mode: SessionPermission::Workspace,
            network: true,
            external_network: true,
            on_denied: OnDenied::Ask,
            allow_unsandboxed: true,
            overlay_home: false,
            share_host_tmp: true,
            share_tool_paths: true,
            allowed_read_dirs: Vec::new(),
            allowed_dirs: Vec::new(),
            allowed_commands: Vec::new(),
            extra_read_paths: Vec::new(),
            extra_write_paths: Vec::new(),
            deny_read_paths: Vec::new(),
            deny_write_paths: Vec::new(),
        }
    }
}

/// 上下文压缩的实现。
///
/// `moc` 是「先本地修剪、不足时再摘要」管线：先 `shake` 裁剪旧工具结果，腾不出空间再用
/// `soft` 保留尾部 + 8 段摘要。`grok_build` 复刻 Grok Build：9 段摘要 +
/// full-replace 历史 + 阈值前预火两遍，不做本地修剪。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMethod {
    /// moc 自有管线：shake → soft。
    #[default]
    Moc,
    /// Grok Build 复刻管线。
    GrokBuild,
    /// NVIDIA EoCC 实验算法：有界任务原文与面向剩余工作的交接状态。
    Eocc,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionConfig {
    /// 总开关；关闭后手动与自动压缩一并禁用。
    pub enabled: bool,
    /// 压缩实现；仅 `moc` 先做本地修剪，其他算法直接生成交接状态。
    pub method: CompactionMethod,
    /// 自动压缩触发线；moc 仅在占用降至 `shake.target` 与可用额度一半以内时才允许本地结束。
    pub threshold: CompactionThreshold,
    /// 近期对话预算；本地折叠重复写入后，扣除固定开销的占用最多为此值的两倍。
    pub keep_recent_tokens: u32,
    pub protect_recent_tool_tokens: u32,
    pub mid_prompt: bool,
    /// 阈值自动触发开关；关闭后仅剩手动压缩与 Overflow 恢复，不影响 [`Self::enabled`]。
    pub auto: bool,
    pub auto_continue: bool,
    pub shake: ShakeConfig,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            method: CompactionMethod::default(),
            threshold: CompactionThreshold::default(),
            keep_recent_tokens: 20_000,
            protect_recent_tool_tokens: 20_000,
            mid_prompt: true,
            auto: true,
            auto_continue: true,
            shake: ShakeConfig::default(),
        }
    }
}

/// 百分比与固定 token 二选一，不使用哨兵值或输出上限推导阈值。
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(
    tag = "mode",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum CompactionThreshold {
    Percent(u64),
    Tokens(u64),
}

impl Default for CompactionThreshold {
    fn default() -> Self {
        Self::Percent(85)
    }
}

pub(super) fn validate_compaction(config: &CompactionConfig) -> Result<(), CoreError> {
    match config.threshold {
        CompactionThreshold::Percent(1..=100) | CompactionThreshold::Tokens(1..) => {}
        _ => {
            return Err(CoreError::Config(
                t!("core.err.compaction_threshold_invalid").into_owned(),
            ));
        }
    }
    match config.shake.target {
        ShakeTarget::NetPercent(1..=100)
        | ShakeTarget::Percent(1..=100)
        | ShakeTarget::Tokens(1..) => Ok(()),
        _ => Err(CoreError::Config(
            t!("core.err.shake_target_invalid").into_owned(),
        )),
    }
}

pub(super) fn validate_skills(config: &SkillsConfig) -> Result<(), CoreError> {
    if config.catalog_budget_percent > 100 {
        return Err(CoreError::Config(
            t!("core.err.skills_budget_percent_invalid").into_owned(),
        ));
    }
    Ok(())
}

/// web_fetch 的本地抓取配置。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebFetchConfig {
    /// 关闭后 web_fetch 工具不再向模型定义暴露。
    pub enabled: bool,
    /// 单次请求（含站点 API 调用）的最长等待时间。
    pub timeout_secs: u64,
    /// 单页原始响应的最大字节数。
    pub max_bytes: usize,
    /// 单页预览的字符上限；正文快照不裁切，仍受响应字节上限约束。
    pub max_chars: usize,
}

impl Default for WebFetchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_secs: 30,
            max_bytes: 50 * 1024 * 1024,
            max_chars: 500_000,
        }
    }
}

pub(super) fn validate_web_fetch(config: &WebFetchConfig) -> Result<(), CoreError> {
    if config.timeout_secs == 0 {
        return Err(CoreError::Config(
            t!("core.err.webfetch_timeout").into_owned(),
        ));
    }
    if config.max_bytes == 0 {
        return Err(CoreError::Config(
            t!("core.err.webfetch_max_bytes").into_owned(),
        ));
    }
    if config.max_chars == 0 {
        return Err(CoreError::Config(
            t!("core.err.webfetch_max_chars").into_owned(),
        ));
    }
    Ok(())
}

/// 纯 `shake` 直接结束（跳过摘要）的压后目标上限；实际放行线仍不超过 `min(threshold, context_window) / 2`。
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(
    tag = "mode",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ShakeTarget {
    /// 扣除 `fixed_tokens` 后净可用容量的百分比（默认 `17%`，兼容小窗口并贴近 300k→60k / 500k→89k）。
    NetPercent(u64),
    /// 模型上下文窗口的百分比。
    Percent(u64),
    /// 固定 token 数上限。
    Tokens(u64),
}

impl Default for ShakeTarget {
    fn default() -> Self {
        Self::NetPercent(17)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShakeConfig {
    /// 是否在 `moc` 压缩前先执行本地裁剪；关闭后跳过裁剪，直接调用模型生成摘要。
    pub enabled: bool,
    /// 自动压缩时纯 `shake` 直接结束的压后占用上限。
    pub target: ShakeTarget,
    pub soft_trim_chars: usize,
    pub head_chars: usize,
    pub tail_chars: usize,
    /// 按工具输出 token 距离进入硬清理区；区内短证据有独立限额，设为 0 则无额外保留。
    pub hard_clear_tool_tokens: u32,
    pub supersede_reads: bool,
}

impl Default for ShakeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            target: ShakeTarget::default(),
            soft_trim_chars: 4000,
            head_chars: 1500,
            tail_chars: 1500,
            hard_clear_tool_tokens: 60_000,
            supersede_reads: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    pub max_length_continues: usize,
    pub loop_detection: bool,
    /// 单次请求连接与重试阶段的硬时限（秒）；模型生成阶段不受此约束。
    pub connect_deadline_secs: u64,
    /// 单次请求耗时警告阈值（秒）：到点只发一条通知，不终止请求。
    pub request_warn_secs: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_length_continues: 2,
            loop_detection: true,
            connect_deadline_secs: 900,
            request_warn_secs: 900,
        }
    }
}

impl LimitsConfig {
    pub fn stream_guard(&self) -> moc_llm::StreamGuardConfig {
        moc_llm::StreamGuardConfig {
            loop_detection: self.loop_detection,
        }
    }
}

pub(super) fn validate_limits(config: &LimitsConfig) -> Result<(), CoreError> {
    if config.connect_deadline_secs == 0 || config.request_warn_secs == 0 {
        return Err(CoreError::Config(
            t!("core.err.limits_positive").into_owned(),
        ));
    }
    if config.connect_deadline_secs > 604_800 {
        return Err(CoreError::Config(
            t!("core.err.limits_max_days").into_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_agents(config: &AgentsConfig) -> Result<(), CoreError> {
    if config.max_depth == 0 {
        return Err(CoreError::Config(
            t!("core.err.agents_max_depth").into_owned(),
        ));
    }
    if config.auto_resume_window_secs > 86_400 {
        return Err(CoreError::Config(
            t!("core.err.agents_auto_resume_window").into_owned(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SystemPromptConfig {
    #[serde(rename = "override")]
    pub override_text: String,
    pub append: String,
}

/// `[git]` 段：Git 提交协作相关配置。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    /// 开启后，创建 git commit 时追加 `Co-authored-by: myowncode-agent[bot]` 协作者 trailer。
    pub co_author: bool,
}

/// Rust Cargo `target/` 缓存复用策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CargoTargetStrategy {
    /// 共享主仓库的 `target/`，由 Cargo 的文件锁协调并发构建。
    #[default]
    SharedMain,
    /// 尝试以写时复制方式克隆主仓库的 `target/`，未能克隆时共享该目录。
    CowOrShared,
    /// 同一仓库的工作树共享 `<worktree_dir>/<repo-key>/.shared-target`。
    SharedPool,
    /// 不共享，每个工作树使用独立 `target/`。
    Isolated,
}

/// `[worktree]` 受管工作树与分层缓存配置。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorktreeConfig {
    /// 受管工作树根目录；为空时默认 `~/.moc/worktrees`。
    pub base_dir: String,
    /// 自动生成分支名前缀（默认 `moc/`）。
    pub branch_prefix: String,
    /// Rust Cargo `target/` 复用策略。
    pub cargo_target: CargoTargetStrategy,
    /// 尝试用写时复制克隆 `node_modules`、`.venv` 等依赖目录。
    pub cow_clone_deps: bool,
    /// 依赖目录未能克隆时，按锁文件用 `pnpm`、`bun` 或 `uv` 离线安装。
    pub offline_install_fallback: bool,
    /// 从主仓库复制到新工作树的文件名或 glob。
    pub copy_ignored: Vec<String>,
    /// 链接到主仓库的相对路径。
    pub symlink: Vec<String>,
    /// 工作树内的 Bash 工具、手动命令和 WebUI 终端共用的环境变量。
    pub env: BTreeMap<String, String>,
    /// 依赖准备好后依次执行的命令。
    pub setup: Vec<String>,
    /// 自动清理空闲、无本地改动、已合并或没有新提交的工作树，保留会话历史。
    pub auto_gc_enabled: bool,
    /// 没有新提交的工作树和闲置共享缓存的回收宽限期（小时）。
    pub auto_gc_grace_hours: u64,
    /// 单个仓库的工作树数量提醒阈值（0 表示关闭）。
    pub warn_max_per_repo: u32,
    /// 工作树占用提醒和闲置共享缓存的清理阈值（MiB，0 表示关闭容量检查）。
    pub warn_max_disk_mib: u64,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            base_dir: String::new(),
            branch_prefix: "moc/".into(),
            cargo_target: CargoTargetStrategy::SharedMain,
            cow_clone_deps: true,
            offline_install_fallback: true,
            copy_ignored: vec![".env".into(), ".env.local".into(), ".env.*.local".into()],
            symlink: Vec::new(),
            env: BTreeMap::new(),
            setup: Vec::new(),
            auto_gc_enabled: true,
            auto_gc_grace_hours: 24,
            warn_max_per_repo: 5,
            warn_max_disk_mib: 2048,
        }
    }
}

pub(super) fn validate_worktree(config: &WorktreeConfig) -> Result<(), CoreError> {
    let prefix = config.branch_prefix.trim();
    if prefix
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
        || prefix.contains("..")
        || prefix.starts_with('/')
        || prefix.contains('\\')
    {
        return Err(CoreError::Config(
            t!("core.worktree.err_invalid_branch_prefix", prefix = prefix).into_owned(),
        ));
    }
    for entry in &config.symlink {
        let trimmed = entry.trim();
        let path = std::path::Path::new(trimmed);
        if trimmed.is_empty()
            || path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CoreError::Config(
                t!("core.worktree.err_invalid_relative_path", path = entry).into_owned(),
            ));
        }
    }
    for key in config.env.keys() {
        if key.trim().is_empty() || key.contains('=') || key.chars().any(char::is_control) {
            return Err(CoreError::Config(
                t!("core.worktree.err_invalid_env_key", key = key).into_owned(),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextFilesConfig {
    pub enabled: bool,
    pub user: bool,
    pub project: bool,
    pub max_tokens: u64,
    pub import_depth: usize,
}

impl Default for ContextFilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            user: true,
            project: true,
            max_tokens: 16_000,
            import_depth: 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub max_scan_entries: usize,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            max_scan_entries: 100_000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionDocument {
    pub dir: String,
    /// 新建会话是否使用 zstd 压缩；默认开启，已有会话保持原格式。
    pub compress: bool,
    /// 会话标题生成语言：`auto` 跟随用户首条消息语言，也可填预设或自定义语言描述。
    pub title_language: String,
    pub retention: RetentionConfig,
}

impl Default for SessionDocument {
    fn default() -> Self {
        Self {
            dir: "~/.moc/sessions".into(),
            compress: true,
            title_language: "auto".into(),
            retention: RetentionConfig::default(),
        }
    }
}

/// 文件容量与工具输出预算属于公共工具策略，不归某个具体工具所有。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub head_bytes: usize,
    pub tail_bytes: usize,
    pub max_file_bytes: u64,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            head_bytes: 20_480,
            tail_bytes: 20_480,
            max_file_bytes: 104_857_600,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOverflow {
    Error,
    Wait,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobConfig {
    pub enabled: bool,
    /// 每个会话可同时运行的后台任务数。
    pub max_running: usize,
    /// `job wait` 单次最多阻塞的秒数。
    pub max_wait_secs: u64,
    pub overflow: JobOverflow,
}

impl Default for JobConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_running: 8,
            max_wait_secs: 600,
            overflow: JobOverflow::Error,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionConfig {
    pub enabled: bool,
    pub artifacts_days: u64,
    pub logs_days: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            artifacts_days: 30,
            logs_days: 14,
        }
    }
}

#[cfg(test)]
mod bash_config_tests;
