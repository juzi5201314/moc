//! moc-core：会话持久化、工具执行和提示编排。
//!
//! [`moc_protocol`] 是稳定的前端 JSON-RPC 边界，[`moc_llm`] 负责兼容上游协议；
//! 本 crate 管理会话状态、工具和上下文的生命周期。

// 单元测试复用集成测试的 RPC harness，并保留对内部同步点的访问。
#[cfg(test)]
extern crate self as moc_core;

/// 所有前端与自更新共用的产品版本；发布构建由 `moc-cli` 在入口处注入。
/// 核心库不再直接读取 `option_env!("MOC_RELEASE_VERSION")`，避免新 tag 触发全量重编。
pub fn version() -> &'static str {
    moc_shared::version()
}

pub(crate) mod agents;
pub(crate) use moc_shared::cache;
pub(crate) use moc_chart as chart;
pub(crate) mod clm;
pub mod compact;
mod concurrency;
pub mod config;
pub mod error;
pub(crate) mod fs;
mod fusion_view;
pub(crate) mod goal;
pub(crate) mod grill;
pub use moc_hashline as hashline;
pub use moc_shared::i18n;
pub mod ids;
pub(crate) mod limits;
pub use moc_shared::logging;
pub(crate) use moc_shared::paths;
pub(crate) mod pricing;
pub use moc_shared::procstats;
pub(crate) mod resources;
pub mod sandbox;
pub mod service;
pub mod session;
pub use moc_shared::shell;
pub(crate) mod skills;
mod swarm;
pub mod system_prompt;
mod tips;
pub mod tools;
pub(crate) mod turbo;
pub mod worktree;
pub use service::{Core, CoreServer};

pub use config::model::{ModelCapabilities, ResolvedDecisionModel, ResolvedModel, ThinkingLevel};
pub use config::{ResolvedConfig, resolve_models};
pub use error::CoreError;
pub use moc_web_host::browser_dto::{
    map_action_hint as browser_action_hint_dto, map_state_snapshot as browser_state_dto,
    probe_report as browser_probe,
};

/// [`CoreConfig`] 未显式提供时使用的路径与连接配置。
#[derive(Clone)]
pub struct CoreConfig {
    /// 全局配置、会话与 sidecar 所在目录（`$MOC_HOME` 或 `~/.moc`）。
    pub home: std::path::PathBuf,
    /// `session/new` 未指定工作目录时使用的进程当前目录。
    pub cwd: std::path::PathBuf,
    /// `.agents` 用户级约定（`~/.agents/mcp.json`、`~/.agents/skills`）的挂靠
    /// 目录。`None` 取真实用户主目录；测试注入隔离目录，避免扫到宿主机环境。
    pub user_home: Option<std::path::PathBuf>,
    /// 按给定顺序合并的命令行配置覆盖层。
    pub overlays: Vec<std::path::PathBuf>,
    /// 会话存储目录覆盖，用于 CLI `--session-dir`。
    pub session_dir: Option<std::path::PathBuf>,
    /// 可注入的 LLM 客户端。
    pub client: moc_llm::Client,
    /// `execute` 使用的独立 QuickJS worker 可执行文件；未配置时 PTC 不可用。
    pub ptc_worker: Option<PtcWorkerCommand>,
}

/// 启动 PTC worker 的命令。CLI 默认复用当前 `moc` 并传入隐藏 worker 参数。
#[derive(Clone, Debug)]
pub struct PtcWorkerCommand {
    pub program: std::path::PathBuf,
    pub args: Vec<std::ffi::OsString>,
}

impl PtcWorkerCommand {
    /// 内置入口使用进程启动时固定的可执行对象，自定义命令不启用扩展协议。
    pub fn builtin(program: std::path::PathBuf) -> Self {
        #[cfg(target_os = "linux")]
        {
            let _ = program;
            Self {
                program: "/proc/self/exe".into(),
                args: vec!["--ptc-worker".into(), "--builtin".into()],
            }
        }
        #[cfg(not(target_os = "linux"))]
        Self {
            program,
            args: vec![
                "--ptc-worker".into(),
                #[cfg(any(target_os = "macos", windows))]
                "--builtin".into(),
            ],
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_builtin(&self) -> bool {
        self.program == std::path::Path::new("/proc/self/exe")
            && self.args == ["--ptc-worker", "--builtin"]
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn is_builtin(&self) -> bool {
        self.args == ["--ptc-worker", "--builtin"]
    }
}

impl Default for CoreConfig {
    fn default() -> Self {
        let home = std::env::var_os("MOC_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| crate::paths::home_dir().map(|path| path.join(".moc")))
            .unwrap_or_else(|| std::path::PathBuf::from(".moc"));
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        Self {
            home,
            cwd,
            user_home: None,
            overlays: Vec::new(),
            session_dir: None,
            client: moc_llm::Client::new(),
            ptc_worker: None,
        }
    }
}
