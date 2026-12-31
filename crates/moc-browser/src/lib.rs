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
pub const PAGE_AGENT_JS: &str = concat!(
    "(()=>{",
    include_str!("../assets/inspect.js"),
    include_str!("../assets/page_agent.js"),
    "\n})()"
);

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
    pub proxy: moc_network::Route,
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
            proxy: Default::default(),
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

/// 页签归属方（供 HUD 与 WebUI 区分代理打开页签与人类打开页签）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabOwner {
    #[default]
    Agent,
    Human,
}

/// 页面连接安全状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityLevel {
    Secure,
    #[default]
    Local,
    Insecure,
    Error,
}

/// 当前页面视觉明暗主题（自适应 AI 光标描边对比度）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageTheme {
    #[default]
    Light,
    Dark,
}

/// AI 滚动方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// 主文档加载错误摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadError {
    pub code: String,
    pub message: String,
    pub url: String,
}

/// 单个浏览器页签的摘要信息。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTabInfo {
    pub id: String,
    pub url: String,
    pub title: String,
    pub active: bool,
    #[serde(default)]
    pub is_loading: bool,
    #[serde(default)]
    pub can_go_back: bool,
    #[serde(default)]
    pub can_go_forward: bool,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default)]
    pub owner: TabOwner,
    #[serde(default)]
    pub security: SecurityLevel,
    #[serde(default)]
    pub load_error: Option<LoadError>,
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
    pub cursor_state: CursorState,
    #[serde(default)]
    pub last_action_label: Option<String>,
    #[serde(default)]
    pub agent_busy: bool,
    #[serde(default)]
    pub agent_waiting_control: bool,
    #[serde(default)]
    pub console_error_count: usize,
    #[serde(default)]
    pub network_error_count: usize,
    #[serde(default)]
    pub is_loading: bool,
    #[serde(default)]
    pub can_go_back: bool,
    #[serde(default)]
    pub can_go_forward: bool,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default)]
    pub security: SecurityLevel,
    #[serde(default)]
    pub load_error: Option<LoadError>,
    #[serde(default)]
    pub page_theme: PageTheme,
    #[serde(default)]
    pub click_seq: u64,
    #[serde(default)]
    pub scroll_direction: Option<ScrollDirection>,
    #[serde(default)]
    pub step_started_at_ms: Option<u64>,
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
    #[serde(default)]
    pub click_seq: u64,
    #[serde(default)]
    pub scroll_direction: Option<ScrollDirection>,
    #[serde(default)]
    pub page_theme: PageTheme,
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

/// 脱敏后的完整网络请求条目（供 WebUI Network 面板筛选与展开头信息）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkRequestEntry {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub status: Option<u16>,
    pub ok: bool,
    pub error: Option<String>,
    pub duration_ms: Option<u64>,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub at_ms: u64,
}

/// 等待人工响应的 JS 对话框（`alert` / `confirm` / `prompt` / `beforeunload`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingDialog {
    pub id: String,
    pub dialog_type: String,
    pub message: String,
    pub default_prompt: String,
    pub url: String,
    pub has_browser_handler: bool,
}

/// 等待人工选择文件的 FileChooser 拦截请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingFileChooser {
    pub chooser_id: String,
    pub mode: String,
    pub multiple: bool,
    pub backend_node_id: Option<i64>,
    pub frame_id: Option<String>,
}

/// 下载项状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    InProgress,
    Completed,
    Cancelled,
    Blocked,
}

/// 浏览器下载进度与保存信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub id: String,
    pub filename: String,
    pub url: String,
    pub total_bytes: u64,
    pub received_bytes: u64,
    pub state: DownloadState,
    pub saved_path: Option<String>,
    pub error: Option<String>,
    pub at_ms: u64,
}

/// 面向模型 HUD 的近期浏览器事件记录（弹窗、下载、新标签页等）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentBrowserEvent {
    pub kind: String,
    pub summary: String,
    pub at_ms: u64,
}

/// 宿主侧客观可信事实（不可由页面或子代理伪造，用于 `wait_agent` 注入 `[BROWSER_HOST_FACTS]`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostFacts {
    pub visited_origins: Vec<String>,
    pub blocked_origins: Vec<String>,
    pub last_url: String,
    pub last_title: String,
    pub user_took_over: bool,
    pub completed_downloads: Vec<String>,
}

/// 右键上下文菜单命中的目标元素信息。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextMenuInfo {
    pub x: f64,
    pub y: f64,
    pub link_url: Option<String>,
    pub image_url: Option<String>,
    pub selection_text: Option<String>,
    pub editable: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub page_url: String,
}

/// Inspect 元素拾取悬停高亮框。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectHoverInfo {
    pub found: bool,
    pub tag: String,
    pub role: Option<String>,
    pub name: Option<String>,
    pub locator: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Inspect 元素拾取确认结果（回填聊天输入框）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectPickInfo {
    pub found: bool,
    pub tag: String,
    pub role: Option<String>,
    pub name: Option<String>,
    pub text: Option<String>,
    pub locator: String,
    pub url: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub screenshot_png_base64: Option<String>,
}

/// 页内查找结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FindResult {
    pub query: String,
    pub total: usize,
    pub current: usize,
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

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
