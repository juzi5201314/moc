//! 浏览器探测、连接测试、持久化 Profile 重置与实时控制契约。
//!
//! 覆盖以下 4 个客户端请求方法：
//! - `browser/probe`：枚举 Chromium 可执行文件、本机 CDP 端点、WSL 模式与安装指引；
//! - `browser/test`：校验指定可执行路径或外部 CDP URL 是否可用；
//! - `browser/reset_profile`：清空持久化浏览器 Profile 目录（登录态 / Cookie）；
//! - `browser/control`：接管 / 归还 / 恢复人工暂停 / 关闭 / 查询会话浏览器状态。

use serde::{Deserialize, Serialize};

use crate::method::{ClientRequest, Method};

/// WSL 环境网络模式（非 WSL 平台固定为 `not_wsl`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserWslMode {
    NotWsl,
    Mirrored,
    Nat,
}

/// 浏览器候选来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserOrigin {
    Local,
    WindowsHost,
    /// 运行中的调试浏览器；候选 path 是稳定的 CDP 地址，不能用于启动进程。
    Cdp,
}

/// 浏览器控制权状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserControlMode {
    Agent,
    Human,
    WaitingForUser,
}

/// 浏览器 AI 光标动画状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserCursorState {
    Idle,
    Browsing,
    Clicking,
    Typing,
    Scrolling,
    Thinking,
    Done,
}

/// 单个探测到的 Chromium 候选。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserCandidateInfo {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub origin: BrowserOrigin,
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 浏览器设置页复用探测结果，手动刷新时重新扫描。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserProbeParams {
    #[serde(default)]
    pub refresh: bool,
}

/// `browser/probe` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserProbeResult {
    pub platform: String,
    pub wsl_mode: BrowserWslMode,
    pub candidates: Vec<BrowserCandidateInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<BrowserCandidateInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// `browser/probe` 方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserProbe;

impl Method for BrowserProbe {
    const NAME: &'static str = "browser/probe";
    type Params = BrowserProbeParams;
    type Result = BrowserProbeResult;
    crate::method::json_codec!();
}

impl ClientRequest for BrowserProbe {}

/// `browser/test` 参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserTestParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_url: Option<String>,
}

/// `browser/test` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `browser/test` 方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserTest;

impl Method for BrowserTest {
    const NAME: &'static str = "browser/test";
    type Params = BrowserTestParams;
    type Result = BrowserTestResult;
    crate::method::json_codec!();
}

impl ClientRequest for BrowserTest {}

/// `browser/reset_profile` 参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserResetProfileParams {
    /// 浏览器运行中是否先强制关闭再清空目录。
    #[serde(default)]
    pub force: bool,
}

/// `browser/reset_profile` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserResetProfileResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// `browser/reset_profile` 方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserResetProfile;

impl Method for BrowserResetProfile {
    const NAME: &'static str = "browser/reset_profile";
    type Params = BrowserResetProfileParams;
    type Result = BrowserResetProfileResult;
    crate::method::json_codec!();
}

impl ClientRequest for BrowserResetProfile {}

/// 浏览器页签归属方。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserTabOwner {
    #[default]
    Agent,
    Human,
}

/// 页面连接安全等级（地址栏锁/告警图标依据）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserSecurityLevel {
    Secure,
    #[default]
    Local,
    Insecure,
    Error,
}

/// 当前页面视觉明暗主题（用于自适应 AI 光标外圈与高对比描边）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserPageTheme {
    #[default]
    Light,
    Dark,
}

/// AI 滚动方向提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// 主文档导航失败摘要（用于画布错误遮罩层）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserLoadError {
    pub code: String,
    pub message: String,
    pub url: String,
}

/// 单个浏览器页签摘要（用于 WebUI 多标签条展示与切换）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(default)]
    pub owner: BrowserTabOwner,
    #[serde(default)]
    pub security: BrowserSecurityLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<BrowserLoadError>,
}

/// 单个会话的浏览器状态快照（供 `browser/control` 与 `SessionUpdate::BrowserStateChanged` 共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserStateSnapshot {
    pub session_id: String,
    pub active: bool,
    pub url: String,
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub tab_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<BrowserTabInfo>,
    pub control_mode: BrowserControlMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    pub cursor_state: BrowserCursorState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action_label: Option<String>,
    pub headless: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(default)]
    pub security: BrowserSecurityLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<BrowserLoadError>,
    #[serde(default)]
    pub page_theme: BrowserPageTheme,
    #[serde(default)]
    pub click_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_direction: Option<BrowserScrollDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_started_at_ms: Option<u64>,
}

/// 浏览器动作视觉提示（用于 WebUI Canvas 光标与意图胶囊动画）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserActionHint {
    pub session_id: String,
    pub action: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    pub cursor_state: BrowserCursorState,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub click_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_direction: Option<BrowserScrollDirection>,
    #[serde(default)]
    pub page_theme: BrowserPageTheme,
}

/// `browser/control` 支持的操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BrowserControlAction {
    Launch,
    Takeover,
    Release,
    ResumeUserPause,
    StopAgent,
    Close,
    GetState,
}

/// `browser/control` 参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserControlParams {
    pub session_id: String,
    pub action: BrowserControlAction,
    /// 仅 `launch` 时可选指定初始导航地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `browser/control` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BrowserControlResult {
    pub state: BrowserStateSnapshot,
}

/// `browser/control` 方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserControl;

impl Method for BrowserControl {
    const NAME: &'static str = "browser/control";
    type Params = BrowserControlParams;
    type Result = BrowserControlResult;
    crate::method::json_codec!();
}

impl ClientRequest for BrowserControl {}
