//! 运行时配置加载、合并与解析。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use globset::GlobBuilder;
use moc_i18n::t;
use moc_llm::LlmConfig;
use moc_protocol::SessionPermission;
use moc_protocol::features::{FeatureFlag, FeatureStates};
use toml::Value;

use crate::CoreConfig;
use crate::error::CoreError;
use crate::system_prompt::context_files::ProjectPaths;
use model::{
    FusionDefaults, ModelRoles, ResolvedModel, all_image_models, all_models, resolve_catalog,
    resolve_image_one, resolve_selector, resolve_title_model, validate_models,
};
use schema::{
    ConfigDocument, SandboxConfig, validate_compaction, validate_plugins, validate_skills,
};

pub use moc_shared::catalog;
pub mod discovery;
pub mod editor;
pub mod model;
pub mod network;
pub(crate) mod policy;
pub(crate) use moc_shared::parameters;
pub use moc_shared::presets;
mod request_parameters;
mod schema;
pub use schema::{TurboConfig, TurboStrategy};
pub mod selection;
pub mod web;
pub mod web_session_meta;

pub use model::{ModelCapabilities, ROLE_INHERIT, ROLE_LOCAL, ThinkingLevel};
pub use schema::{
    BashConfig, BrowserProfileMode, BrowserToolConfig, CargoTargetStrategy, CompactionConfig,
    CompactionMethod, CompactionThreshold, ContextFilesConfig, EditConfig, FeaturesConfig,
    FindConfig, GitConfig, GrepConfig, HOST_PLUGIN_KEYS, JobConfig, JobOverflow, LimitsConfig,
    OnDenied, OutputConfig, PluginsConfig, PtcConfig, ReadConfig, RetentionConfig, ShakeConfig,
    ShakeTarget, SkillsConfig, SystemPromptConfig, TodoConfig, ToolsConfig, WebFetchConfig,
    WorkspaceConfig, WorktreeConfig, WriteConfig, is_plugin_key,
};

/// 会话文件与保留策略；跨进程锁始终启用。
#[derive(Debug, Clone)]
pub struct SessionSettings {
    pub dir: PathBuf,
    pub compress: bool,
    pub title_language: String,
    pub retention: RetentionConfig,
}

/// web_fetch 本地抓取的运行时配置。
#[derive(Debug, Clone)]
pub struct ResolvedWebFetch {
    pub enabled: bool,
    pub timeout_secs: u64,
    pub max_bytes: usize,
    pub max_chars: usize,
}

/// 已展开、去重并校验过的沙盒配置。
#[derive(Debug, Clone)]
pub struct ResolvedSandboxConfig {
    pub default_mode: SessionPermission,
    pub network: bool,
    pub external_network: bool,
    pub on_denied: OnDenied,
    pub allow_unsandboxed: bool,
    pub overlay_home: bool,
    pub(crate) host: std::sync::Arc<crate::sandbox::HostPaths>,
    pub(crate) allowed_read_dirs: Vec<crate::sandbox::Directory>,
    pub allowed_dirs: Vec<crate::sandbox::AllowedDirRule>,
    pub allowed_commands: Vec<crate::sandbox::AllowedCommandRule>,
    pub extra_read_paths: Vec<PathBuf>,
    pub extra_write_paths: Vec<PathBuf>,
    pub deny_read_paths: Vec<PathBuf>,
    pub deny_write_paths: Vec<PathBuf>,
}

impl ResolvedSandboxConfig {
    pub(crate) fn shell_network(&self) -> moc_shared::sandbox::ShellNetwork {
        use moc_shared::sandbox::ShellNetwork;
        match (self.network, self.external_network) {
            (false, _) => ShellNetwork::Off,
            (true, false) => ShellNetwork::Loopback,
            (true, true) => ShellNetwork::Open,
        }
    }
    /// 判定单条 bash 命令是否命中持久化允许命令规则（前缀或严格单段正则）。
    pub(crate) fn matches_allowed_command(
        &self,
        command: &str,
        shell_kind: Option<crate::shell::ShellKind>,
    ) -> bool {
        self.allowed_commands
            .iter()
            .any(|rule| rule.matches(command, shell_kind))
    }
}

/// 一次完成路径合并、密钥解析与 provider/model 校验的运行时配置。
#[derive(Clone)]
pub struct ResolvedConfig {
    pub home: PathBuf,
    pub cwd: PathBuf,
    /// `.agents` 用户级约定（`~/.agents/mcp.json`、`~/.agents/skills`）的挂靠
    /// 目录；来自 [`CoreConfig::user_home`]，未配置时取真实用户主目录。
    pub user_home: Option<PathBuf>,
    pub network: std::sync::Arc<network::Network>,
    pub(crate) fetch_pool: std::sync::Arc<std::sync::OnceLock<reqwest::Client>>,
    pub roles: ModelRoles,
    pub auto_plan_review: bool,
    pub unattended_strategy: schema::UnattendedStrategy,
    /// `[models.fusion]` 的默认组合；两侧都为空表示未配置。
    pub fusion: FusionDefaults,
    /// `[models.pricing]`：在线模型价格自动匹配与定时更新配置。
    pub pricing: crate::pricing::PricingConfig,
    /// `[models] recent`：最近使用模型最多保留几条；0 表示不记录。
    pub recent_limit: usize,
    pub tools: ToolsConfig,
    pub sandbox: ResolvedSandboxConfig,
    pub(crate) policy: policy::PolicySnapshot,
    pub compaction: CompactionConfig,
    pub limits: LimitsConfig,
    pub system_prompt: SystemPromptConfig,
    pub git: GitConfig,
    pub worktree: WorktreeConfig,
    /// 已展开的受管工作树根目录（默认 `~/.moc/worktrees`）。
    pub worktree_dir: PathBuf,
    pub context_files: ContextFilesConfig,
    pub workspace: WorkspaceConfig,
    pub session: SessionSettings,
    pub mcp: moc_mcp::McpDocument,
    pub skills: SkillsConfig,
    pub plugins: PluginsConfig,
    pub web_fetch: ResolvedWebFetch,
    pub agents: schema::AgentsConfig,
    pub swarm: schema::SwarmConfig,
    pub boost: schema::BoostConfig,
    pub turbo: TurboConfig,
    /// 用户界面语言（`auto`/`zh`/`en`）；`auto` 由前端按系统环境解析。
    pub language: String,
    /// 特性开关状态快照：`[features]` 覆盖与各段 `enabled` 合成，加载时定死。
    pub features: FeatureStates,
    providers: BTreeMap<String, model::ResolvedProvider>,
    base_raw: Value,
    overlays: Vec<PathBuf>,
}

/// 运行时由 BashConfig 提供默认正则，合并后的字段是否存在即表示用户是否配置过。
fn use_bash_rule_defaults(defaults: &mut Value) {
    defaults["tools"]["bash"]
        .as_table_mut()
        .unwrap()
        .remove("deny_patterns");
}

impl ResolvedConfig {
    pub(crate) fn browser_config(&self) -> moc_browser::BrowserConfig {
        self.tools
            .browser
            .to_runtime_config(&self.home, &self.network.browser)
    }

    /// 读取内置默认、全局配置与命令行覆盖层。
    pub fn load(config: &CoreConfig) -> Result<Self, CoreError> {
        Self::load_with_settings(config, None)
    }

    pub(crate) fn load_with_settings(
        config: &CoreConfig,
        settings: Option<Value>,
    ) -> Result<Self, CoreError> {
        let home = expand_home_path(&config.home);
        let mut base_raw: Value =
            toml::from_str(include_str!("defaults.toml")).map_err(|error| {
                CoreError::Config(t!("core.err.defaults_invalid", error = error).into_owned())
            })?;
        use_bash_rule_defaults(&mut base_raw);
        let memory = settings.is_some();
        let global = match settings {
            Some(value) => Some(value),
            None => policy::optional(&home.join("config.toml"))?,
        };
        let overrides = policy::overlays(&config.overlays)?;
        let layers = policy::Layers::new(memory, global.as_ref(), &overrides);
        if let Some(global) = global {
            merge_value(&mut base_raw, global);
        }
        let legacy_model = base_raw
            .get("models")
            .and_then(|models| models.get("roles"))
            .and_then(|roles| roles.get("default"))
            .and_then(Value::as_str)
            .filter(|selector| !selector.is_empty())
            .map(str::to_owned);
        let mut raw = base_raw.clone();
        for overlay in overrides {
            request_parameters::merge_layer(&mut raw, overlay)?;
        }
        let resolved = Self::from_merged(
            raw,
            base_raw,
            home,
            expand_home_path(&config.cwd),
            config.user_home.clone().or_else(crate::paths::home_dir),
            config.overlays.clone(),
            layers,
        )?;
        if let Some(selector) = legacy_model
            && let Ok(model) = resolved.resolve_model(&selector)
        {
            selection::migrate(&resolved.home, &model.selector)?;
        }
        Ok(resolved)
    }

    /// 以项目配置覆盖全局配置，再按原顺序合并 CLI 覆盖层。
    ///
    /// 受管工作树沿用主仓库的项目层，不执行新检出分支提供的本地配置。
    pub fn for_project(&self, cwd: impl AsRef<Path>) -> Result<Self, CoreError> {
        let cwd = expand_home_path(cwd.as_ref());
        let (raw, layers) = self.project_layers(&cwd)?;
        Self::from_merged(
            raw,
            self.base_raw.clone(),
            self.home.clone(),
            cwd,
            self.user_home.clone(),
            self.overlays.clone(),
            layers,
        )
    }

    /// 按 provider/model[:level] 或 Fusion selector 解析可调用模型。
    pub fn resolve_model(&self, selector: &str) -> Result<ResolvedModel, CoreError> {
        resolve_selector(&self.providers, &self.fusion, selector)
    }

    /// 解析会话标题生成模型；`local` 返回 `None`，未指定等级时优先用模型支持的 `off`。
    pub fn resolve_title_model(
        &self,
        session_selector: &str,
    ) -> Result<Option<ResolvedModel>, CoreError> {
        resolve_title_model(
            &self.providers,
            &self.fusion,
            &self.roles.title,
            session_selector,
        )
    }

    /// 仅在专用标题模型失败后解析，继承主模型的规则与 `title = "inherit"` 一致。
    pub(crate) fn resolve_title_fallback(
        &self,
        session_selector: &str,
        primary: &ResolvedModel,
    ) -> Result<Option<ResolvedModel>, CoreError> {
        if !self.roles.title_fallback_to_main
            || matches!(self.roles.title.as_str(), ROLE_INHERIT | ROLE_LOCAL)
        {
            return Ok(None);
        }
        let main = resolve_title_model(
            &self.providers,
            &self.fusion,
            ROLE_INHERIT,
            session_selector,
        )?;
        Ok(main.filter(|model| model.id != primary.id && model.capabilities.text))
    }

    /// 每次从共享文件读取，保证不同前端进程能看到最新选择。
    pub fn last_model(&self) -> Result<Option<ResolvedModel>, CoreError> {
        Ok(selection::load(&self.home)?.and_then(|selector| self.resolve_model(&selector).ok()))
    }

    /// 记一次用户主动选择：更新新会话默认模型、最近使用列表与按模型思考等级记忆。
    pub fn remember_model(&self, model: &ResolvedModel) -> Result<(), CoreError> {
        let level_updates = self.resolved_reasoning_levels(model);
        selection::save_with_levels(
            &self.home,
            &model.selector,
            self.recent_limit,
            |selector| match self.resolve_model(selector) {
                Ok(resolved) if resolved.fusion.is_none() => resolved.id,
                _ => selector.to_owned(),
            },
            &level_updates,
            |selector| self.selector_reasoning_levels(selector),
        )
    }

    /// 最近使用且可用的模型，新到旧，保留未支持固定分组前端的原有语义。
    pub fn recent_models(&self) -> Result<Vec<ResolvedModel>, CoreError> {
        self.recent_models_filtered(false)
    }

    /// 排除固定项后补足 `recent_limit` 名额，供显示独立固定分组的前端使用。
    pub fn unpinned_recent_models(&self) -> Result<Vec<ResolvedModel>, CoreError> {
        self.recent_models_filtered(true)
    }

    fn recent_models_filtered(
        &self,
        exclude_pinned: bool,
    ) -> Result<Vec<ResolvedModel>, CoreError> {
        let snapshot = selection::load_snapshot(&self.home)?;
        Ok(snapshot
            .recent
            .iter()
            .filter_map(|selector| self.resolve_model(selector).ok())
            .filter(|model| {
                !exclude_pinned || model.fusion.is_some() || !snapshot.pinned.contains(&model.id)
            })
            .take(self.recent_limit)
            .collect())
    }

    /// 当前可用的固定模型 ID，保持用户固定顺序，不绑定思考等级。
    pub fn pinned_models(&self) -> Result<Vec<String>, CoreError> {
        Ok(selection::load_snapshot(&self.home)?
            .pinned
            .into_iter()
            .filter(|id| self.resolve_model(id).is_ok())
            .collect())
    }

    /// 只接受可用的裸模型 ID；Fusion 组合与带等级的 selector 不属于固定模型。
    pub fn set_model_pinned(&self, model_id: &str, pinned: bool) -> Result<(), CoreError> {
        let model = self.resolve_model(model_id)?;
        if model.fusion.is_some() || model.id != model_id {
            return Err(CoreError::Config(
                moc_i18n::t!("core.err.model_fmt_bad", value = model_id).into_owned(),
            ));
        }
        selection::set_pinned(&self.home, model_id, pinned)
    }

    /// 按模型 ID 记忆的思考等级（仅返回当前启用、支持推理且等级仍合法的模型）。
    pub fn model_levels(&self) -> Result<BTreeMap<String, String>, CoreError> {
        let snapshot = selection::load_snapshot(&self.home)?;
        let mut raw = snapshot.levels;
        // 兼容尚未生成 `[levels]` 的旧版记忆文件：按新到旧从 `model` / `recent` 补齐缺失项。
        for selector in snapshot.model.iter().chain(snapshot.recent.iter()) {
            for (model_id, level) in self.selector_reasoning_levels(selector) {
                raw.entry(model_id).or_insert(level);
            }
        }
        let mut valid = BTreeMap::new();
        for (model_id, level) in raw {
            if let Ok(resolved) = self.resolve_model(&format!("{model_id}:{level}"))
                && resolved.capabilities.reasoning
            {
                valid.insert(resolved.id, resolved.thinking_level.as_str().to_owned());
            }
        }
        Ok(valid)
    }

    /// 仅清理本次配置保存中由 `previous` 明确移除的模型记忆，避免误删其他项目专属模型的记忆。
    pub fn prune_removed_models(&self, previous: &Self) -> Result<(), CoreError> {
        let was_removed =
            |id: &str| previous.has_configured_model(id) && !self.has_configured_model(id);
        let single_removed = |selector: &str| {
            if previous.has_configured_model(selector) {
                return !self.has_configured_model(selector);
            }
            let Some((base, level)) = selector.rsplit_once(':') else {
                return false;
            };
            level.parse::<ThinkingLevel>().is_ok() && was_removed(base)
        };
        let selector_removed = |selector: &str| {
            if let Some(rest) = selector.strip_prefix(model::FUSION_PREFIX) {
                let Some((lead, sidekick)) = rest.split_once('+') else {
                    return false;
                };
                return single_removed(lead) || single_removed(sidekick);
            }
            single_removed(selector)
        };
        selection::prune(
            &self.home,
            |id| !was_removed(id),
            |selector| !selector_removed(selector),
        )
    }

    fn has_configured_model(&self, id: &str) -> bool {
        let Some((provider_id, model_id)) = id.split_once('/') else {
            return false;
        };
        self.providers
            .get(provider_id)
            .is_some_and(|provider| provider.contains_model(model_id))
    }

    fn resolved_reasoning_levels(&self, model: &ResolvedModel) -> Vec<(String, String)> {
        if let Some(fusion) = &model.fusion {
            let mut updates = Vec::with_capacity(2);
            for side in [&fusion.lead, &fusion.sidekick] {
                if let Ok(resolved) = self.resolve_model(side)
                    && resolved.capabilities.reasoning
                {
                    updates.push((resolved.id, resolved.thinking_level.as_str().to_owned()));
                }
            }
            return updates;
        }
        if model.capabilities.reasoning {
            vec![(model.id.clone(), model.thinking_level.as_str().to_owned())]
        } else {
            Vec::new()
        }
    }

    fn selector_reasoning_levels(&self, selector: &str) -> Vec<(String, String)> {
        self.resolve_model(selector)
            .map(|resolved| self.resolved_reasoning_levels(&resolved))
            .unwrap_or_default()
    }

    pub fn require_last_model(&self) -> Result<ResolvedModel, CoreError> {
        self.last_model()?
            .ok_or_else(|| CoreError::Config(t!("core.err.select_model_first").into_owned()))
    }

    /// 列出已启用的对话模型（不含生图和决策模型），按供应商与模型 ID 排序。
    pub fn available_models(&self) -> Vec<ResolvedModel> {
        all_models(&self.providers)
    }

    /// 列出 provider 配置中的全部图片生成模型（`image_gen = true`），供 Image Playground 使用。
    pub fn available_image_models(&self) -> Vec<ResolvedModel> {
        all_image_models(&self.providers)
    }

    /// 解析 Image Playground 或 `image_gen` 工具的图片生成模型（格式 `provider/model`）。
    pub fn resolve_image_model(&self, selector: &str) -> Result<ResolvedModel, CoreError> {
        resolve_image_one(&self.providers, selector)
    }

    /// 解析 Agent `image_gen` 角色配置的默认图片生成模型；未启用（`none`）时返回 `None`。
    pub fn image_gen_model(&self) -> Option<ResolvedModel> {
        if self.roles.image_gen == model::ROLE_NONE {
            return None;
        }
        self.resolve_image_model(&self.roles.image_gen).ok()
    }

    /// Agent 侧图片生成工具与内置 `image-gen` Skill 是否可用（需在 `[models.roles].image_gen` 显式选定生图模型）。
    pub fn image_gen_enabled(&self) -> bool {
        self.image_gen_model().is_some()
    }

    /// 返回指定模型的协议配置；输出上限由模型自身配置决定。
    pub fn llm_config(&self, model: &ResolvedModel) -> LlmConfig {
        model.llm.clone()
    }

    /// 返回已配置供应商的 `base_url`（即使该供应商当前停用或模型已被移除，仍可用于历史用量定价推断）。
    pub fn provider_base_url(&self, provider_id: &str) -> Option<&str> {
        self.providers
            .get(provider_id)
            .map(|provider| provider.base_url())
    }

    fn from_merged(
        mut raw: Value,
        base_raw: Value,
        home: PathBuf,
        cwd: PathBuf,
        user_home: Option<PathBuf>,
        overlays: Vec<PathBuf>,
        layers: policy::Layers,
    ) -> Result<Self, CoreError> {
        selection::remove_legacy_roles(&mut raw);
        apply_model_defaults(&mut raw)?;
        remove_deprecated_keys(&mut raw);
        request_parameters::normalize(&mut raw, None)?;
        model::expand_role_references(&mut raw)?;
        let explicit_deny_patterns = raw
            .get("tools")
            .and_then(|t| t.get("bash"))
            .is_some_and(|bash| bash.get("deny_patterns").is_some());
        let mut document: ConfigDocument = raw.try_into().map_err(|error| {
            CoreError::Config(t!("core.err.field_invalid", error = error).into_owned())
        })?;
        document.tools.bash.explicit_deny_patterns = explicit_deny_patterns;
        crate::pricing::validate_pricing_config(&document.models.pricing)?;
        let network = document.network.resolve()?;
        let providers = resolve_catalog(&document.providers, &network.models)?;
        validate_models(&document.models, &providers)?;
        let turbo = &document.turbo;
        if [
            turbo.max_helpers,
            turbo.max_worktrees,
            turbo.max_verifications,
        ]
        .into_iter()
        .any(|n| !(1..=64).contains(&n))
            || turbo.models.is_empty()
            || turbo.models.iter().any(|m| m.trim().is_empty())
        {
            return Err(CoreError::Config(t!("core.turbo.limits").into_owned()));
        }
        if turbo.strategy == TurboStrategy::SameDirection
            && turbo.models.iter().all(|m| m == &turbo.models[0])
        {
            return Err(CoreError::Config(t!("core.turbo.models").into_owned()));
        }
        if document.swarm.max_members == 0 {
            return Err(CoreError::Config(t!("core.swarm.limit").into_owned()));
        }
        for (kind, selector) in &document.swarm.models {
            // 角色的具体模型已由 validate_models 校验，继承协调者的引用留到分工时解析。
            let role = document.models.roles.swarm_role(selector).map_err(|e| {
                CoreError::Config(format!("swarm.models.{}: {}", kind.key(), e.detail()))
            })?;
            if selector != ROLE_INHERIT && role.is_none() {
                let model = resolve_selector(&providers, &document.models.fusion, selector)
                    .map_err(|e| CoreError::Config(format!("swarm.models.{}: {e}", kind.key())))?;
                if model.fusion.is_some() || model.image_gen {
                    return Err(CoreError::Config(format!(
                        "swarm.models.{}: {}",
                        kind.key(),
                        t!("core.swarm.invalid_model")
                    )));
                }
            }
        }
        if !matches!(document.language.as_str(), "" | "auto" | "zh" | "en") {
            return Err(CoreError::Config(t!("core.config.invalid_language").into()));
        }
        let title_language = document.session.title_language.trim().to_owned();
        if title_language.chars().any(char::is_control) {
            return Err(CoreError::Config(
                t!("core.config.invalid_title_language").into(),
            ));
        }
        validate_compaction(&document.compaction)?;
        schema::validate_tools(&document.tools)?;
        validate_skills(&document.skills)?;
        validate_plugins(&document.plugins)?;
        schema::validate_web_fetch(&document.web_fetch)?;
        schema::validate_ptc(&document.tools.ptc)?;
        schema::validate_agents(&document.agents)?;
        schema::validate_limits(&document.limits)?;
        schema::validate_worktree(&document.worktree)?;
        let features = resolve_features(&document)?;
        if document.tools.job.max_running == 0 || document.tools.job.max_wait_secs == 0 {
            return Err(CoreError::Config(
                t!("core.err.tools_job_positive").into_owned(),
            ));
        }
        let session_dir = expand_config_path(&document.session.dir, &home)?;
        let worktree_dir = if document.worktree.base_dir.trim().is_empty() {
            home.join("worktrees")
        } else {
            expand_config_path(document.worktree.base_dir.trim(), &home)?
        };
        let sandbox = resolve_sandbox(&document.sandbox)?;
        validate_sandbox_boundaries(&sandbox, &cwd, &worktree_dir)?;
        Ok(Self {
            policy: policy::PolicySnapshot::new(
                layers,
                &cwd,
                &sandbox,
                &document.sandbox,
                #[cfg(windows)]
                &document.tools.bash.shell,
            ),
            home,
            cwd,
            user_home,
            network: std::sync::Arc::new(network),
            fetch_pool: Default::default(),
            roles: document.models.roles,
            auto_plan_review: document.plan.review.mode == schema::ReviewMode::Auto,
            // 项目配置不能授权额外模型用量。
            unattended_strategy: base_raw
                .get("plan")
                .and_then(|p| p.get("unattended_strategy"))
                .cloned()
                .map(|x| x.try_into())
                .transpose()
                .map_err(|e| crate::CoreError::Config(e.to_string()))?
                .unwrap_or_default(),
            swarm: document.swarm,
            boost: document.boost,
            turbo: document.turbo,
            fusion: document.models.fusion,
            pricing: document.models.pricing,
            recent_limit: document.models.recent,
            tools: document.tools,
            sandbox,
            compaction: document.compaction,
            limits: document.limits,
            system_prompt: document.system_prompt,
            git: document.git,
            worktree: document.worktree,
            worktree_dir,
            context_files: document.context_files,
            workspace: document.workspace,
            session: SessionSettings {
                dir: session_dir,
                compress: document.session.compress,
                title_language: if title_language.is_empty() {
                    "auto".into()
                } else {
                    title_language
                },
                retention: document.session.retention,
            },
            mcp: document.mcp,
            skills: document.skills,
            plugins: document.plugins,
            web_fetch: ResolvedWebFetch {
                enabled: document.web_fetch.enabled,
                timeout_secs: document.web_fetch.timeout_secs,
                max_bytes: document.web_fetch.max_bytes,
                max_chars: document.web_fetch.max_chars,
            },
            agents: document.agents,
            language: document.language,
            features,
            providers,
            base_raw,
            overlays,
        })
    }

    /// 从注册表快照查询特性开关是否启用。
    pub fn feature_enabled(&self, flag: FeatureFlag) -> bool {
        self.features.enabled(flag)
    }

    /// 汇总该项目的全部 MCP server 配置：TOML `[mcp.servers]`、用户
    /// `~/.moc/mcp.json` 与 `~/.agents/mcp.json`，以及需显式开启
    /// `[mcp] project_config` 才加载的项目级 `.mcp.json` / `mcp.json` /
    /// `.agents/mcp.json`（cwd 向上到 git root）。
    pub fn mcp_servers(&self) -> Result<Vec<moc_mcp::ServerConfig>, CoreError> {
        self.mcp_servers_for(&ProjectPaths::new(&self.cwd))
    }

    pub(crate) fn mcp_servers_for(
        &self,
        project: &ProjectPaths,
    ) -> Result<Vec<moc_mcp::ServerConfig>, CoreError> {
        if !self.mcp.enabled {
            return Ok(Vec::new());
        }
        let project_files = if self.mcp.project_config {
            moc_mcp::discover_project_json(&self.cwd, project.git_root())
        } else {
            Vec::new()
        }
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap_or_default();
            let servers = moc_mcp::parse_mcp_json(&text).map_err(|error| {
                CoreError::Config(
                    t!(
                        "core.err.parse_path",
                        path = path.display().to_string(),
                        error = error
                    )
                    .into_owned(),
                )
            });
            servers.map(|servers| (path, servers))
        })
        .collect::<Result<Vec<_>, CoreError>>()?;
        let user_files = if self.mcp.user_config {
            let mut candidates = vec![moc_mcp::user_json_path(&self.home)];
            if let Some(user_home) = &self.user_home {
                candidates.push(moc_mcp::agents_user_json_path(user_home));
            }
            candidates
                .into_iter()
                .filter(|path| path.is_file())
                .map(|path| {
                    let text = fs::read_to_string(&path).map_err(|error| {
                        CoreError::Config(
                            t!(
                                "core.err.read_path",
                                path = path.display().to_string(),
                                error = error
                            )
                            .into_owned(),
                        )
                    })?;
                    let servers = moc_mcp::parse_mcp_json(&text).map_err(|error| {
                        CoreError::Config(
                            t!(
                                "core.err.parse_path",
                                path = path.display().to_string(),
                                error = error
                            )
                            .into_owned(),
                        )
                    })?;
                    Ok((path, servers))
                })
                .collect::<Result<Vec<_>, CoreError>>()?
        } else {
            Vec::new()
        };
        let source = moc_mcp::JsonSource {
            project_files,
            user_files,
        };
        Ok(moc_mcp::resolve_all(&self.mcp, &source))
    }
}

/// 把 `[features]` 覆盖与各段 `enabled` 合成注册表快照。
///
/// `Existing` 开关读原配置段（保持单点来源）；`Features` 自有开关读 `[features]`
/// 覆盖值、缺省用注册表默认。
fn resolve_features(document: &ConfigDocument) -> Result<FeatureStates, CoreError> {
    schema::validate_features(&document.features)?;
    Ok(FeatureStates::resolve(|flag| match flag {
        FeatureFlag::Clm | FeatureFlag::Ptc => document
            .features
            .get(flag.spec().key)
            .copied()
            .unwrap_or(flag.spec().default_enabled),
        FeatureFlag::Plugins => document.plugins.enabled,
        FeatureFlag::Mcp => document.mcp.enabled,
        FeatureFlag::Skills => document.skills.enabled,
        FeatureFlag::WebFetch => document.web_fetch.enabled,
        FeatureFlag::Browser => document.tools.browser.enabled,
        FeatureFlag::Report => document.tools.report.enabled,
    }))
}

/// 解析配置中的所有 provider/model，供 CLI 列表与配置检查使用。
pub fn resolve_models(config: &CoreConfig) -> anyhow::Result<Vec<ResolvedModel>> {
    Ok(ResolvedConfig::load(config)?.available_models())
}

/// 展开 `~` 前缀的用户路径（`[skills] dirs` 等扩展配置使用）。
pub use moc_shared::paths::expand_user_path;

fn expand_home_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return crate::paths::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\"))
        && let Some(home) = crate::paths::home_dir()
    {
        return home.join(rest);
    }
    path.to_owned()
}

fn expand_config_path(value: &str, moc_home: &Path) -> Result<PathBuf, CoreError> {
    if matches!(value, "~/.moc" | "~\\.moc") {
        return Ok(moc_home.to_owned());
    }
    if let Some(rest) = value
        .strip_prefix("~/.moc/")
        .or_else(|| value.strip_prefix("~\\.moc\\"))
    {
        return Ok(moc_home.join(rest));
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        let home = crate::paths::home_dir()
            .ok_or_else(|| CoreError::Config(t!("core.err.expand_home").into_owned()))?;
        return Ok(home.join(rest));
    }
    let path = PathBuf::from(value);
    Ok(if path.is_absolute() {
        path
    } else {
        moc_home.join(path)
    })
}

/// 展开沙盒路径列表：支持 `~`，展开后必须是绝对路径；允许路径必须存在。
fn resolve_sandbox(config: &SandboxConfig) -> Result<ResolvedSandboxConfig, CoreError> {
    // 项目配置也走这里；YOLO 只从用户的会话选择或前端偏好启用。
    if config.default_mode == SessionPermission::Yolo {
        return Err(CoreError::Config(
            t!("core.err.yolo_not_sandbox_mode").into_owned(),
        ));
    }
    Ok(ResolvedSandboxConfig {
        default_mode: config.default_mode,
        network: config.network,
        external_network: config.external_network,
        on_denied: config.on_denied,
        allow_unsandboxed: config.allow_unsandboxed,
        overlay_home: config.overlay_home,
        host: std::sync::Arc::new(crate::sandbox::HostPaths::discover(
            config.share_host_tmp,
            config.share_tool_paths,
        )),
        allowed_read_dirs: config.allowed_read_dirs.clone(),
        allowed_dirs: crate::sandbox::rules::parse_allowed_dirs(&config.allowed_dirs)?,
        allowed_commands: crate::sandbox::rules::parse_allowed_commands(&config.allowed_commands)?,
        extra_read_paths: resolve_sandbox_paths(
            "sandbox.extra_read_paths",
            &config.extra_read_paths,
            true,
        )?,
        extra_write_paths: resolve_sandbox_paths(
            "sandbox.extra_write_paths",
            &config.extra_write_paths,
            true,
        )?,
        deny_read_paths: resolve_sandbox_paths(
            "sandbox.deny_read_paths",
            &config.deny_read_paths,
            false,
        )?,
        deny_write_paths: resolve_sandbox_paths(
            "sandbox.deny_write_paths",
            &config.deny_write_paths,
            false,
        )?,
    })
}

fn validate_sandbox_boundaries(
    sandbox: &ResolvedSandboxConfig,
    cwd: &Path,
    worktree_dir: &Path,
) -> Result<(), CoreError> {
    let workspace = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let canonical_wt =
        std::fs::canonicalize(worktree_dir).unwrap_or_else(|_| worktree_dir.to_path_buf());
    let in_managed_worktree =
        workspace != canonical_wt && crate::sandbox::is_within(&workspace, &canonical_wt);
    for (field, paths) in [
        ("sandbox.deny_read_paths", &sandbox.deny_read_paths),
        ("sandbox.deny_write_paths", &sandbox.deny_write_paths),
    ] {
        for path in paths {
            // 若用户将 `~/.moc` 加入拒绝列表，不阻断其下受管工作树会话的加载；
            // 沙盒挂载阶段会继续遮蔽 `~/.moc` 其余目录，仅精确放行当前 worktree 工作区。
            if in_managed_worktree
                && path != &workspace
                && (path == &canonical_wt || crate::sandbox::is_within(&canonical_wt, path))
            {
                continue;
            }
            if path == &workspace || crate::sandbox::is_within(&workspace, path) {
                return Err(CoreError::Config(
                    t!(
                        "core.err.sandbox_deny_workspace",
                        field = field,
                        workspace = workspace.display().to_string(),
                        path = path.display().to_string()
                    )
                    .into_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn resolve_sandbox_paths(
    field: &str,
    values: &[String],
    must_exist: bool,
) -> Result<Vec<PathBuf>, CoreError> {
    let mut paths = Vec::with_capacity(values.len());
    for value in values {
        let expanded = expand_home_path(Path::new(value));
        if !expanded.is_absolute() {
            return Err(CoreError::Config(
                t!("core.err.sandbox_path_abs", field = field, value = value).into_owned(),
            ));
        }
        if must_exist && !expanded.exists() {
            return Err(CoreError::Config(
                t!(
                    "core.err.sandbox_path_missing",
                    field = field,
                    path = expanded.display().to_string()
                )
                .into_owned(),
            ));
        }
        #[cfg(windows)]
        let canonical = crate::sandbox::windows::landing(&expanded)
            .map_err(|e| CoreError::Config(format!("{field}: {e}")))?;
        #[cfg(not(windows))]
        let canonical = crate::sandbox::resolve_access_path(&expanded).ok_or_else(|| {
            CoreError::Config(
                t!("core.err.sandbox_path_abs", field = field, value = value).into_owned(),
            )
        })?;
        if !paths.contains(&canonical) {
            paths.push(canonical);
        }
    }
    paths.sort();
    Ok(paths)
}

fn merge_optional_file(target: &mut Value, path: &Path) -> Result<(), CoreError> {
    if let Some(overlay) = policy::optional(path)? {
        merge_value(target, overlay);
    }
    Ok(())
}

fn merge_value(target: &mut Value, overlay: Value) {
    match (target, overlay) {
        (Value::Table(target), Value::Table(overlay)) => {
            for (key, value) in overlay {
                match target.get_mut(&key) {
                    Some(current) => merge_value(current, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, overlay) => *target = overlay,
    }
}

/// 清理已移除的配置键；其余未知字段仍由 schema 拒绝。
fn remove_deprecated_keys(raw: &mut Value) {
    if let Some(table) = raw.as_table_mut() {
        table.remove("workflow");
    }
    // 设置页读取原始 TOML，须与会话反序列化的旧权限别名保持一致。
    if let Some(Value::String(mode)) = raw
        .get_mut("sandbox")
        .and_then(|s| s.get_mut("default_mode"))
        && mode == "landlock"
    {
        *mode = "workspace".into();
    }
    if let Some(todo) = raw
        .get_mut("tools")
        .and_then(|tools| tools.get_mut("todo"))
        .and_then(Value::as_table_mut)
    {
        // 旧值限制每个提示的提醒总次数，不能当作工具调用间隔使用。
        todo.remove("reminders_max");
    }
    if let Some(retention) = raw
        .get_mut("session")
        .and_then(|session| session.get_mut("retention"))
        .and_then(Value::as_table_mut)
    {
        for key in [
            "archive_after_days",
            "retain_newest_global",
            "retain_newest_per_workspace",
        ] {
            retention.remove(key);
        }
    }
    if let Some(shake) = raw
        .get_mut("compaction")
        .and_then(|compaction| compaction.get_mut("shake"))
        .and_then(Value::as_table_mut)
    {
        for key in ["keep_last_prompts", "hard_clear_prompts"] {
            shake.remove(key);
        }
    }
    if let Some(swarm_models) = raw
        .get_mut("swarm")
        .and_then(|swarm| swarm.get_mut("models"))
        .and_then(Value::as_table_mut)
    {
        swarm_models.remove("narrator");
    }
}

fn apply_model_defaults(raw: &mut Value) -> Result<(), CoreError> {
    // `defaults` 是给模型补缺省字段的指令，不属于类型化配置：无论能否用上，
    // 都要在解析前摘除，否则 deny_unknown_fields 会把整个 [defaults] 段判成非法字段。
    let Some(defaults) = raw
        .as_table_mut()
        .and_then(|table| table.remove("defaults"))
    else {
        return Ok(());
    };
    // 空的 [defaults] 表没有任何默认值可用，与「没有 defaults 段」等价。
    let Some(models) = defaults.get("models") else {
        return Ok(());
    };
    let defaults_models = models
        .as_table()
        .cloned()
        .ok_or_else(|| CoreError::Config(t!("core.err.defaults_models_table").into_owned()))?;
    for pattern in defaults_models.keys() {
        GlobBuilder::new(pattern)
            .literal_separator(false)
            .build()
            .map_err(|error| {
                CoreError::Config(
                    t!(
                        "core.err.defaults_models_glob",
                        pattern = pattern,
                        error = error
                    )
                    .into_owned(),
                )
            })?;
    }

    let providers = raw
        .get_mut("providers")
        .and_then(Value::as_table_mut)
        .ok_or_else(|| CoreError::Config(t!("core.err.providers_table").into_owned()))?;
    for (_, provider) in providers.iter_mut() {
        let api = provider
            .get("api")
            .and_then(|v| v.clone().try_into::<moc_llm::Protocol>().ok());
        let Some(models) = provider.get_mut("models").and_then(Value::as_table_mut) else {
            continue;
        };
        for (model_id, explicit) in models.iter_mut() {
            let mut matching = defaults_models
                .iter()
                .filter_map(|(pattern, value)| {
                    let glob = GlobBuilder::new(pattern)
                        .literal_separator(false)
                        .build()
                        .expect("defaults.models 匹配模式已在上方校验");
                    glob.compile_matcher().is_match(model_id).then_some((
                        !pattern.contains(['*', '?', '[', '{']),
                        pattern.len(),
                        pattern.as_str(),
                        value,
                    ))
                })
                .collect::<Vec<_>>();
            matching.sort_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then(left.1.cmp(&right.1))
                    .then(left.2.cmp(right.2))
            });
            // 不同通配规则可使用不同协议的字段名，须先转换再按匹配优先级覆盖。
            let layers = matching
                .iter()
                .map(|item| item.3)
                .chain(std::iter::once(&*explicit));
            let chat = api.filter(|_| {
                !["image_gen", "decision"].iter().any(|&key| {
                    layers
                        .clone()
                        .rev()
                        .find_map(|v| v.get(key))
                        .and_then(Value::as_bool)
                        == Some(true)
                })
            });
            let mut merged = Value::Table(Default::default());
            for mut layer in layers.cloned() {
                if let Some(api) = chat
                    && let Some(compat) = layer.get_mut("compat")
                {
                    request_parameters::normalize_request(api, compat)?;
                }
                merge_value(&mut merged, layer);
            }
            *explicit = merged;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
