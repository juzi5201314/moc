//! moc 浏览器引擎：跨平台浏览器探测、双模 CDP 1.3 传输（Pipe / WebSocket）、
//! 共享托管生命周期、Isolated World ARIA 感知、安全守卫与实时 Screencast 接管。

pub mod cdp;
pub mod discovery;
pub mod guard;
pub mod manager;
pub mod page_session;
pub mod transport;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Isolated World 注入脚本（DOM / ARIA YAML / 稳定 WeakRef 引用 / 静默等待）。
pub const PAGE_AGENT_JS: &str = include_str!("../assets/page_agent.js");

/// QuickJS 沙盒注入脚本（Playwright 兼容 `page` / `context` / `locator` Facade）。
pub const PAGE_FACADE_JS: &str = include_str!("../assets/page_facade.js");

/// 浏览器引擎错误。
#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("browser tool is disabled in configuration")]
    Disabled,
    #[error("no usable Chromium-based browser detected; {0}")]
    NoBrowser(String),
    #[error("navigation blocked for `{url}`: {reason}")]
    BlockedUrl { url: String, reason: String },
    #[error("file upload blocked for `{path}`: {reason}")]
    BlockedUpload { path: String, reason: String },
    #[error("browser is currently controlled by the user; wait until control is returned")]
    HumanControlled,
    #[error("browser operation cancelled")]
    Cancelled,
    #[error("browser operation timed out: {0}")]
    Timeout(String),
    #[error("browser launch failed: {0}")]
    Launch(String),
    #[error("CDP protocol error ({code}): {message}")]
    Cdp { code: i64, message: String },
    #[error("CDP transport error: {0}")]
    Transport(String),
    #[error("page error ({code}): {message}")]
    Page { code: String, message: String },
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("browser profile busy: {0}")]
    Busy(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl BrowserError {
    /// 面向工具结果的稳定错误码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled => "E_BROWSER_DISABLED",
            Self::NoBrowser(_) => "E_NO_BROWSER",
            Self::BlockedUrl { .. } => "E_URL_BLOCKED",
            Self::BlockedUpload { .. } => "E_UPLOAD_BLOCKED",
            Self::HumanControlled => "E_HUMAN_CONTROLLED",
            Self::Cancelled => "E_CANCELLED",
            Self::Timeout(_) => "E_TIMEOUT",
            Self::Launch(_) => "E_BROWSER_LAUNCH",
            Self::Cdp { .. } => "E_CDP",
            Self::Transport(_) => "E_CDP_TRANSPORT",
            Self::Page { .. } => "E_PAGE",
            Self::InvalidArgument(_) => "E_ARGUMENT",
            Self::Busy(_) => "E_BROWSER_BUSY",
            Self::Io(_) => "E_IO",
        }
    }
}

/// 浏览器 Profile 模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileMode {
    /// 独立持久化 Profile（保留登录态与 Cookie，跨会话复用）。
    #[default]
    Persistent,
    /// 每次会话通过 `Target.createBrowserContext` 创建独立无痕上下文。
    Ephemeral,
}

/// 运行时浏览器配置（由 `moc-core` 的 `[tools.browser]` 投影而来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConfig {
    pub enabled: bool,
    pub executable: String,
    pub cdp_url: String,
    pub headless: bool,
    pub profile_mode: ProfileMode,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub idle_timeout_secs: u64,
    pub deny_domains: Vec<String>,
    /// 本机持久化 Profile 目录（WSL2→Windows 场景下会自动映射至 Windows NTFS 目录）。
    pub profile_dir: PathBuf,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            executable: "auto".into(),
            cdp_url: String::new(),
            headless: true,
            profile_mode: ProfileMode::Persistent,
            viewport_width: 1280,
            viewport_height: 800,
            idle_timeout_secs: 600,
            deny_domains: Vec::new(),
            profile_dir: PathBuf::from(".moc-browser-profile"),
        }
    }
}

/// 浏览器控制权状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    #[default]
    Agent,
    Human,
    WaitingForUser,
}

/// AI 光标视觉状态（供 WebUI 非侵入叠加层渲染）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorState {
    #[default]
    Idle,
    Browsing,
    Clicking,
    Typing,
    Scrolling,
    Thinking,
    Done,
}

/// 单个浏览器页签的摘要信息。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTabInfo {
    pub id: String,
    pub url: String,
    pub title: String,
    pub active: bool,
}

/// 会话浏览器的实时状态快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStateSnapshot {
    pub active: bool,
    pub url: String,
    pub title: String,
    pub control_mode: ControlMode,
    pub pause_reason: Option<String>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub tab_count: usize,
    #[serde(default)]
    pub tabs: Vec<BrowserTabInfo>,
    #[serde(default)]
    pub agent_busy: bool,
    #[serde(default)]
    pub agent_waiting_control: bool,
    #[serde(default)]
    pub console_error_count: usize,
    #[serde(default)]
    pub network_error_count: usize,
}

/// AI 操作提示（驱动 WebUI 动画光标、意图胶囊与步骤轨迹）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionHint {
    pub state: CursorState,
    pub intent: String,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub at_ms: u64,
}

/// 向 `moc-core` / 前端扇出的全局浏览器事件。
#[derive(Debug, Clone)]
pub enum ManagerEvent {
    StateChanged {
        session_id: String,
        state: BrowserStateSnapshot,
    },
    ActionHint {
        session_id: String,
        hint: ActionHint,
    },
}

/// 控制台消息条目（有界环形缓冲）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
    pub at_ms: u64,
}

/// 网络失败或错误响应条目（有界环形缓冲）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkErrorEntry {
    pub url: String,
    pub method: String,
    pub status: Option<u16>,
    pub error: String,
    pub at_ms: u64,
}

/// 截图编码结果（已等比缩放至长边 ≤1024px PNG）。
#[derive(Debug, Clone)]
pub struct CapturedScreenshot {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub use discovery::{
    BrowserCandidate, BrowserChannel, BrowserOrigin, BrowserTestReport, ProbeReport, WslMode,
};
pub use guard::{UploadGuard, UrlGuard};
pub use manager::BrowserManager;
pub use page_session::{
    BrowserSession, HumanKeyEvent, HumanMouseEvent, ScreencastEvent, SnapshotOutput,
    SnapshotRenderMode, SnapshotRequestMode,
};

/// 返回当前 UNIX 毫秒时间戳。
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
