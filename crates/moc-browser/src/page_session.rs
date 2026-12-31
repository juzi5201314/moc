//! 单会话浏览器控制器：Isolated World 注入、Playwright 动作派发、CDP 键鼠输入 + DOM 回退、
//! 有界控制台/网络观测缓冲、≤1024px 截图缩放、Screencast 推流背压与人工接管协调。

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use image::ImageReader;
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::cdp::{CdpClient, CdpEvent};
use crate::discovery::wsl_to_windows_path;
use crate::guard::{
    UploadGuard, UrlGuard, is_cloud_metadata_ip, sanitize_headers_for_log, sanitize_url_for_log,
    security_level_for_url,
};
use crate::manager::TabSource;
use crate::{
    ActionHint, BrowserError, BrowserStateSnapshot, BrowserTabInfo, CapturedScreenshot,
    ConsoleEntry, ControlMode, CursorState, DownloadEntry, LoadError, ManagerEvent,
    NetworkErrorEntry, NetworkRequestEntry, PAGE_AGENT_JS, PageTheme, PendingDialog,
    PendingFileChooser, RecentBrowserEvent, ScrollDirection, TabOwner, now_ms,
};

#[path = "page_extras.rs"]
mod extras;
#[path = "page_frames.rs"]
mod frames;
#[path = "page_input.rs"]
mod input;
#[cfg(all(test, unix))]
#[path = "page_integration_tests.rs"]
mod integration_tests;
#[path = "page_snapshot.rs"]
mod snapshot;
use extras::{
    ActiveDialog, ActiveFileChooser, DIALOG_FAILSAFE_TIMEOUT, HostFactsTracker,
    RECENT_EVENT_CAPACITY, ScriptEventQueues, is_screencast_frame_stale, parse_jpeg_dimensions,
    virtual_upload_files,
};
use input::{map_key_spec, shortcut_edit_command};

/// 控制台与网络错误环形缓冲容量（有界，防止长页面 OOM）。
const LOG_RING_CAPACITY: usize = 100;
/// 截图长边上限（像素）。
const MAX_SCREENSHOT_EDGE: u32 = 1024;
/// 单个页签进行中网络请求追踪上限（供 `waitForLoadState("networkidle")` 使用）。
const MAX_INFLIGHT_REQUESTS: usize = 2048;
/// 陈旧进行中请求自动过期时长（防止异常断流导致 `networkidle` 永久卡住）。
const STALE_INFLIGHT_SECS: u64 = 60;
/// `networkidle` 要求无活跃连接的静默时长（与 Playwright 契约一致）。
const NETWORK_IDLE_QUIET_MS: u64 = 500;

/// 推送给 `/browser/{session_id}/ws` 订阅者的事件。
#[derive(Debug, Clone)]
pub enum ScreencastEvent {
    Frame {
        target_id: String,
        frame_id: u64,
        jpeg: Bytes,
        width: u32,
        height: u32,
        generation: u16,
        flags: u16,
    },
    State(BrowserStateSnapshot),
    ActionHint(ActionHint),
    Logs {
        console: Vec<ConsoleEntry>,
        network: Vec<NetworkErrorEntry>,
        requests: Vec<NetworkRequestEntry>,
    },
    Console(ConsoleEntry),
    NetworkError(NetworkErrorEntry),
    NetworkRequest(NetworkRequestEntry),
    CssCursor(String),
    DialogOpened(PendingDialog),
    DialogClosed {
        id: String,
    },
    FileChooserOpened(PendingFileChooser),
    FileChooserClosed {
        chooser_id: String,
    },
    Download(DownloadEntry),
}

/// 快照请求模式（供 `browser_run` / `browser_snapshot` 增量 diff 控制）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotRequestMode {
    /// 同一页面自动输出行级 diff（变化过大或首次/导航时回退全量）。
    Auto,
    /// 始终输出完整 ARIA 快照。
    Full,
    /// 尽量输出增量 diff（仅首次或无基线时回退全量）。
    Diff,
}

/// 渲染后的快照模式标注。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotRenderMode {
    Full,
    Diff,
    Unchanged,
}

/// 供工具层直接拼装的快照输出（含跨帧融合与增量 diff 结果）。
#[derive(Debug, Clone)]
pub struct SnapshotOutput {
    pub url: String,
    pub title: String,
    pub yaml: String,
    pub truncated: bool,
    pub mode: SnapshotRenderMode,
}

/// 前端人工接管转发的鼠标事件。
#[derive(Debug, Clone, Deserialize)]
pub struct HumanMouseEvent {
    /// `"move"` | `"down"` | `"up"` | `"wheel"`
    pub event: String,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub button: Option<String>,
    #[serde(default)]
    pub buttons: Option<i64>,
    #[serde(default)]
    pub modifiers: Option<i64>,
    #[serde(default)]
    pub click_count: Option<i64>,
    #[serde(default)]
    pub delta_x: Option<f64>,
    #[serde(default)]
    pub delta_y: Option<f64>,
}

/// 前端人工接管转发的键盘事件。
#[derive(Debug, Clone, Deserialize)]
pub struct HumanKeyEvent {
    /// `"down"` | `"up"` | `"char"`
    pub event: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key_code: Option<i64>,
    #[serde(default)]
    pub modifiers: Option<i64>,
    #[serde(default)]
    pub repeat: bool,
}

/// 单个页签的 CDP 绑定状态。
#[derive(Debug, Clone)]
struct TabState {
    target_id: String,
    cdp_session_id: String,
    main_frame_id: Option<String>,
    isolated_world_id: Option<i64>,
    url: String,
    title: String,
    is_loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    favicon: Option<String>,
    owner: TabOwner,
    load_error: Option<LoadError>,
    page_theme: PageTheme,
}

/// 属于本会话的非 page 子 target（OOPIF iframe / worker / service_worker）状态。
#[derive(Debug, Clone)]
struct SubTargetInfo {
    cdp_session_id: String,
    target_id: String,
    target_type: String,
    url: String,
    main_frame_id: Option<String>,
    isolated_world_id: Option<i64>,
    parent_tab_cdp_sid: Option<String>,
}

/// 进行中网络请求的追踪信息（同时服务于 `networkidle` 与失败/错误日志的真实 URL/Method 关联）。
#[derive(Debug, Clone)]
pub(super) struct InflightRequest {
    pub(super) started: tokio::time::Instant,
    pub(super) url: String,
    pub(super) method: String,
    pub(super) resource_type: String,
    pub(super) request_headers: Vec<(String, String)>,
}

/// 每个页签最近一次下发给模型的 ARIA 快照基线（用于生成增量 diff）。
#[derive(Debug, Clone)]
struct LastSnapshot {
    url: String,
    yaml: String,
}

/// 活跃交互或 AI 执行期间的 Screencast 最小帧间隔（上限 20 FPS）。
const SCREENCAST_ACTIVE_MIN_INTERVAL: Duration = Duration::from_millis(50);
/// 空闲预览（无 AI 执行且近期无人工交互）时的 Screencast 最小帧间隔（上限 4 FPS）。
const SCREENCAST_IDLE_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// 人工操作、订阅或切页后维持活跃帧率的窗口时长。
const SCREENCAST_ACTIVITY_HOLD: Duration = Duration::from_secs(3);
/// 前端未及时回 ack 时的超时放行阈值，防止 Chromium 背压永久锁死。
const SCREENCAST_ACK_FALLBACK_TIMEOUT: Duration = Duration::from_secs(2);
/// 待确认帧队列上限（Chromium 飞行帧通常仅 1-2 帧，防御异常积压）。
const MAX_PENDING_SCREENCAST_ACKS: usize = 16;

/// `Page.screencastFrame` 背压确认槽。
struct PendingAck {
    frame_id: u64,
    cdp_session_id: String,
    frame_session_id: i64,
    received_at: tokio::time::Instant,
    client_acked: bool,
}

#[derive(Default)]
struct ScreencastPacerState {
    /// 按到达顺序保存尚未发回 Chromium 的待确认帧（长度受 `MAX_PENDING_SCREENCAST_ACKS` 限制）。
    pending: VecDeque<PendingAck>,
    /// 上一次向 Chromium 发送 `Page.screencastFrameAck` 的时刻。
    last_ack_sent_at: Option<tokio::time::Instant>,
    /// 最近一次人工交互、AI 活跃边界、切页或订阅时刻。
    last_activity_at: Option<tokio::time::Instant>,
    /// 单任务驱动标记；队列清空后立即退出，无活跃推流时不常驻任务。
    driver_running: bool,
}

/// 一个顶层会话独占的浏览器页签与接管上下文。
pub struct BrowserSession {
    session_id: String,
    cdp: CdpClient,
    browser_context_id: Option<String>,
    url_guard: Arc<RwLock<UrlGuard>>,
    is_windows_host: bool,
    headless: bool,
    manager_events: broadcast::Sender<ManagerEvent>,

    /// 页签表。锁序不变量：任何同时访问 `tabs` 与 `active_target` 的代码必须严格按
    /// `tabs -> active_target` 顺序加锁，禁止反向加锁。
    tabs: Mutex<Vec<TabState>>,
    /// 属于本会话的非 page 子 target（OOPIF iframe / worker / service_worker），按 CDP sessionId 索引。
    sub_targets: Mutex<HashMap<String, SubTargetInfo>>,
    /// 按 CDP sessionId 跟踪进行中的网络请求，用于 `waitForLoadState("networkidle")` 与日志关联。
    inflight_requests: Mutex<HashMap<String, HashMap<String, InflightRequest>>>,
    /// 托管实例通过全局路由认领页签；外部连接只附加自己创建的页签。
    tab_source: TabSource,
    active_target: Mutex<String>,
    viewport: Mutex<(u32, u32)>,
    viewport_mobile: AtomicBool,
    /// 逻辑 DPR 乘以 100（100 = 1.0x，200 = 2.0x），支持 HiDPI 清晰推流。
    viewport_dpr_x100: AtomicU32,
    last_mouse_pos: Mutex<(f64, f64)>,

    control_mode: RwLock<ControlMode>,
    pause_reason: RwLock<Option<String>>,
    control_notify: Notify,
    agent_busy: AtomicUsize,
    agent_waiting_control: AtomicBool,
    /// 保证单次 AI 原子输入动作完整结束后才移交人工接管。
    action_lock: tokio::sync::Mutex<()>,

    cursor_state: RwLock<CursorState>,
    last_action_label: RwLock<Option<String>>,
    click_seq: AtomicU64,
    scroll_direction: RwLock<Option<ScrollDirection>>,
    step_started_at_ms: AtomicU64,
    last_css_cursor: RwLock<String>,

    console_logs: Mutex<VecDeque<ConsoleEntry>>,
    network_errors: Mutex<VecDeque<NetworkErrorEntry>>,
    network_requests: Mutex<VecDeque<NetworkRequestEntry>>,
    last_snapshots: Mutex<HashMap<String, LastSnapshot>>,

    pending_dialog: Mutex<Option<ActiveDialog>>,
    pending_file_chooser: Mutex<Option<ActiveFileChooser>>,
    next_dialog_seq: AtomicU64,
    downloads: Mutex<extras::Downloads>,
    recent_events: Mutex<VecDeque<RecentBrowserEvent>>,
    host_facts: Mutex<HostFactsTracker>,
    script_event_queues: Mutex<ScriptEventQueues>,
    script_event_notify: Arc<Notify>,

    screencast_tx: broadcast::Sender<ScreencastEvent>,
    screencast_subs: Arc<AtomicUsize>,
    screencast_max_w: AtomicU32,
    screencast_max_h: AtomicU32,
    screencast_target: Mutex<Option<String>>,
    screencast_lock: tokio::sync::Mutex<()>,
    last_frame: Mutex<Option<(String, Bytes, u32, u32, u16)>>,
    frame_generation: AtomicU64,
    settle_timer_seq: AtomicU64,
    next_frame_id: AtomicU64,
    next_wait_id: AtomicU64,
    screencast_pacer: Mutex<ScreencastPacerState>,
    screencast_pacer_notify: Arc<Notify>,

    event_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// RAII 订阅守卫：最后一个 WebSocket 观察者断开后自动调用 `Page.stopScreencast`。
pub struct ScreencastSubscription {
    session: Arc<BrowserSession>,
    pub rx: broadcast::Receiver<ScreencastEvent>,
    /// 订阅瞬间已缓存的最新一帧（避免静态页二次打开或重连时永久等待新帧）。
    pub initial_frame: Option<(String, Bytes, u32, u32, u16)>,
    pub initial_logs: Option<ScreencastEvent>,
    pub initial_dialog: Option<PendingDialog>,
    pub initial_file_chooser: Option<PendingFileChooser>,
    pub initial_downloads: Vec<DownloadEntry>,
    pub initial_css_cursor: String,
}

struct AgentBusyGuard<'a>(&'a BrowserSession);

impl<'a> AgentBusyGuard<'a> {
    fn enter(session: &'a BrowserSession) -> Self {
        let was_busy = session.agent_busy.fetch_add(1, Ordering::AcqRel);
        session.note_screencast_activity();
        if was_busy == 0 {
            session
                .step_started_at_ms
                .store(now_ms(), Ordering::Release);
            if *session.cursor_state.read() == CursorState::Idle {
                *session.cursor_state.write() = CursorState::Thinking;
            }
            session.broadcast_state();
        }
        Self(session)
    }
}

impl Drop for AgentBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.note_screencast_activity();
        if self.0.agent_busy.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.step_started_at_ms.store(0, Ordering::Release);
            *self.0.cursor_state.write() = CursorState::Idle;
            *self.0.scroll_direction.write() = None;
            self.0.broadcast_state();
        }
    }
}

struct AgentWaitingGuard<'a>(&'a BrowserSession);

impl<'a> AgentWaitingGuard<'a> {
    fn enter(session: &'a BrowserSession) -> Self {
        let was = session.agent_waiting_control.swap(true, Ordering::AcqRel);
        if !was {
            session.broadcast_state();
        }
        Self(session)
    }
}

impl Drop for AgentWaitingGuard<'_> {
    fn drop(&mut self) {
        if self.0.agent_waiting_control.swap(false, Ordering::AcqRel) {
            self.0.broadcast_state();
        }
    }
}

impl Drop for ScreencastSubscription {
    fn drop(&mut self) {
        let prev = self.session.screencast_subs.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            let session = Arc::clone(&self.session);
            tokio::spawn(async move {
                session.stop_screencast_if_idle().await;
            });
        }
    }
}

impl BrowserSession {
    /// 构造未打开初始页签的会话并启动事件循环（供 `BrowserManager` 先完成路由器登记再打开首页签）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_unopened(
        session_id: String,
        cdp: CdpClient,
        browser_context_id: Option<String>,
        url_guard: Arc<RwLock<UrlGuard>>,
        is_windows_host: bool,
        headless: bool,
        viewport_width: u32,
        viewport_height: u32,
        manager_events: broadcast::Sender<ManagerEvent>,
        tab_source: TabSource,
    ) -> Arc<Self> {
        let (screencast_tx, _) = broadcast::channel(32);
        let session = Arc::new(Self {
            session_id,
            cdp,
            browser_context_id,
            url_guard,
            is_windows_host,
            headless,
            manager_events,
            tabs: Mutex::new(Vec::new()),
            sub_targets: Mutex::new(HashMap::new()),
            inflight_requests: Mutex::new(HashMap::new()),
            tab_source,
            active_target: Mutex::new(String::new()),
            viewport: Mutex::new((viewport_width, viewport_height)),
            viewport_mobile: AtomicBool::new(false),
            viewport_dpr_x100: AtomicU32::new(100),
            last_mouse_pos: Mutex::new((viewport_width as f64 / 2.0, viewport_height as f64 / 2.0)),
            control_mode: RwLock::new(ControlMode::Agent),
            pause_reason: RwLock::new(None),
            control_notify: Notify::new(),
            agent_busy: AtomicUsize::new(0),
            agent_waiting_control: AtomicBool::new(false),
            action_lock: tokio::sync::Mutex::new(()),
            cursor_state: RwLock::new(CursorState::Idle),
            last_action_label: RwLock::new(None),
            click_seq: AtomicU64::new(0),
            scroll_direction: RwLock::new(None),
            step_started_at_ms: AtomicU64::new(0),
            last_css_cursor: RwLock::new("default".into()),
            console_logs: Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            network_errors: Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            network_requests: Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            last_snapshots: Mutex::new(HashMap::new()),
            pending_dialog: Mutex::new(None),
            pending_file_chooser: Mutex::new(None),
            next_dialog_seq: AtomicU64::new(1),
            downloads: Mutex::default(),
            recent_events: Mutex::new(VecDeque::with_capacity(RECENT_EVENT_CAPACITY)),
            host_facts: Mutex::new(HostFactsTracker::default()),
            script_event_queues: Mutex::new(ScriptEventQueues::default()),
            script_event_notify: Arc::new(Notify::new()),
            screencast_tx,
            screencast_subs: Arc::new(AtomicUsize::new(0)),
            screencast_max_w: AtomicU32::new(viewport_width.min(1920)),
            screencast_max_h: AtomicU32::new(viewport_height.min(1200)),
            screencast_target: Mutex::new(None),
            screencast_lock: tokio::sync::Mutex::new(()),
            last_frame: Mutex::new(None),
            frame_generation: AtomicU64::new(1),
            settle_timer_seq: AtomicU64::new(0),
            next_frame_id: AtomicU64::new(1),
            next_wait_id: AtomicU64::new(1),
            screencast_pacer: Mutex::new(ScreencastPacerState::default()),
            screencast_pacer_notify: Arc::new(Notify::new()),
            event_task: Mutex::new(None),
        });
        session.start_event_loop();
        session
    }

    /// 创建新会话并打开首个初始页签（供独立测试直接构造）。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create(
        session_id: String,
        cdp: CdpClient,
        browser_context_id: Option<String>,
        url_guard: Arc<RwLock<UrlGuard>>,
        is_windows_host: bool,
        headless: bool,
        viewport_width: u32,
        viewport_height: u32,
        manager_events: broadcast::Sender<ManagerEvent>,
        tab_creator: Option<crate::manager::TabCreateFn>,
    ) -> Result<Arc<Self>, BrowserError> {
        let session = Self::new_unopened(
            session_id,
            cdp,
            browser_context_id,
            url_guard,
            is_windows_host,
            headless,
            viewport_width,
            viewport_height,
            manager_events,
            tab_creator.map_or(TabSource::Direct, TabSource::Managed),
        );
        session.open_new_tab().await?;
        session.broadcast_state();
        Ok(session)
    }

    pub fn is_external(&self) -> bool {
        matches!(self.tab_source, TabSource::External)
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn is_headless(&self) -> bool {
        self.headless
    }

    /// 就地热更新本会话的 `deny_domains`，保留已学习的动态元数据封禁表与 DNS 缓存。
    pub fn update_url_guard(&self, deny_domains: &[String]) {
        self.url_guard.write().update_deny_domains(deny_domains);
    }

    /// 返回本会话 `UrlGuard` 共享句柄（供 `TargetRouter` 对多会话共享子 Target 联合校验）。
    pub(crate) fn url_guard_handle(&self) -> Arc<RwLock<UrlGuard>> {
        Arc::clone(&self.url_guard)
    }

    /// 判断指定 `target_id` 是否归本会话管理（供 `TargetRouter` 归属 popup 与去重）。
    pub(crate) fn owns_target(&self, target_id: &str) -> bool {
        self.tabs.lock().iter().any(|t| t.target_id == target_id)
    }

    /// 判断指定主框架 `frame_id` 是否归本会话管理（辅助匹配 `openerFrameId`）。
    pub(crate) fn owns_frame(&self, frame_id: &str) -> bool {
        self.tabs
            .lock()
            .iter()
            .any(|t| t.main_frame_id.as_deref() == Some(frame_id))
    }

    /// 判断指定 `cdp_session_id` 是否归本会话管理（页签或子 target）。
    pub(crate) fn owns_cdp_session(&self, cdp_session_id: &str) -> bool {
        self.tabs
            .lock()
            .iter()
            .any(|t| t.cdp_session_id == cdp_session_id)
            || self.sub_targets.lock().contains_key(cdp_session_id)
    }

    pub fn is_agent_busy(&self) -> bool {
        self.agent_busy.load(Ordering::Acquire) > 0
    }

    pub fn begin_agent_operation(&self) -> impl Drop + '_ {
        AgentBusyGuard::enter(self)
    }

    /// WebUI 侧是否允许人工直接操作（AI 空闲或处于人工接管/人工介入暂停时均可直接交互）。
    pub fn human_interactive_allowed(&self) -> bool {
        *self.control_mode.read() != ControlMode::Agent || !self.is_agent_busy()
    }

    pub fn screencast_subscriber_count(&self) -> usize {
        self.screencast_subs.load(Ordering::Acquire)
    }

    pub fn browser_context_id(&self) -> Option<&str> {
        self.browser_context_id.as_deref()
    }

    pub fn state_snapshot(&self) -> BrowserStateSnapshot {
        let (vw, vh) = *self.viewport.lock();
        let tabs = self.tabs.lock();
        let active_id = self.active_target.lock().clone();
        let effective_active_id = tabs
            .iter()
            .find(|t| t.target_id == active_id)
            .or_else(|| tabs.first())
            .map(|t| t.target_id.clone())
            .unwrap_or_default();
        let active_tab = tabs.iter().find(|t| t.target_id == effective_active_id);
        let (
            url,
            title,
            is_loading,
            can_go_back,
            can_go_forward,
            favicon,
            security,
            load_error,
            page_theme,
        ) = active_tab
            .map(|t| {
                let sec = security_level_for_url(&t.url, t.load_error.is_some());
                (
                    t.url.clone(),
                    t.title.clone(),
                    t.is_loading,
                    t.can_go_back,
                    t.can_go_forward,
                    t.favicon.clone(),
                    sec,
                    t.load_error.clone(),
                    t.page_theme,
                )
            })
            .unwrap_or_default();
        let tab_infos: Vec<BrowserTabInfo> = tabs
            .iter()
            .map(|t| BrowserTabInfo {
                id: t.target_id.clone(),
                url: t.url.clone(),
                title: t.title.clone(),
                active: t.target_id == effective_active_id,
                is_loading: t.is_loading,
                can_go_back: t.can_go_back,
                can_go_forward: t.can_go_forward,
                favicon: t.favicon.clone(),
                owner: t.owner,
                security: security_level_for_url(&t.url, t.load_error.is_some()),
                load_error: t.load_error.clone(),
            })
            .collect();
        let console_error_count = self
            .console_logs
            .lock()
            .iter()
            .filter(|e| matches!(e.level.as_str(), "error" | "warn" | "warning" | "assert"))
            .count();
        let network_error_count = self.network_errors.lock().len();
        let started_raw = self.step_started_at_ms.load(Ordering::Acquire);
        BrowserStateSnapshot {
            active: !tabs.is_empty() && self.cdp.is_alive(),
            url,
            title,
            control_mode: *self.control_mode.read(),
            pause_reason: self.pause_reason.read().clone(),
            viewport_width: vw,
            viewport_height: vh,
            tab_count: tabs.len(),
            tabs: tab_infos,
            cursor_state: *self.cursor_state.read(),
            last_action_label: self.last_action_label.read().clone(),
            agent_busy: self.is_agent_busy(),
            agent_waiting_control: self.agent_waiting_control.load(Ordering::Acquire),
            console_error_count,
            network_error_count,
            is_loading,
            can_go_back,
            can_go_forward,
            favicon,
            security,
            load_error,
            page_theme,
            click_seq: self.click_seq.load(Ordering::Acquire),
            scroll_direction: *self.scroll_direction.read(),
            step_started_at_ms: (started_raw > 0).then_some(started_raw),
        }
    }

    fn broadcast_state(&self) {
        let state = self.state_snapshot();
        let _ = self
            .screencast_tx
            .send(ScreencastEvent::State(state.clone()));
        let _ = self.manager_events.send(ManagerEvent::StateChanged {
            session_id: self.session_id.clone(),
            state,
        });
    }

    pub fn emit_action_hint(
        &self,
        state: CursorState,
        intent: impl Into<String>,
        rect: Option<(f64, f64, f64, f64)>,
    ) {
        self.emit_action_hint_ex(state, intent, rect, None);
    }

    pub fn emit_action_hint_ex(
        &self,
        state: CursorState,
        intent: impl Into<String>,
        rect: Option<(f64, f64, f64, f64)>,
        scroll_dir: Option<ScrollDirection>,
    ) {
        let intent_str = intent.into();
        let click_seq = if state == CursorState::Clicking {
            self.click_seq.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.click_seq.load(Ordering::Acquire)
        };
        *self.cursor_state.write() = state;
        *self.last_action_label.write() = Some(intent_str.clone());
        *self.scroll_direction.write() = scroll_dir;
        let page_theme = self
            .resolve_tab(None)
            .map(|t| t.page_theme)
            .unwrap_or_default();
        let hint = ActionHint {
            state,
            intent: intent_str,
            x: rect.map(|(x, _, _, _)| x),
            y: rect.map(|(_, y, _, _)| y),
            width: rect.map(|(_, _, w, _)| w),
            height: rect.map(|(_, _, _, h)| h),
            at_ms: now_ms(),
            click_seq,
            scroll_direction: scroll_dir,
            page_theme,
        };
        let _ = self
            .screencast_tx
            .send(ScreencastEvent::ActionHint(hint.clone()));
        let _ = self.manager_events.send(ManagerEvent::ActionHint {
            session_id: self.session_id.clone(),
            hint,
        });
    }

    fn start_event_loop(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        // 控制事件使用可靠订阅，处理器不在事件泵内等待 CDP 往返。
        let mut rx = self.cdp.subscribe_reliable();
        let task = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(session) = weak.upgrade() else {
                    break;
                };
                session.handle_cdp_event(&ev);
            }
            // CDP 传输层断开时主动清理状态、释放暂停等待并通知前端，避免会话假活跃或永久卡住。
            if let Some(session) = weak.upgrade() {
                let had_tabs = {
                    let mut tabs = session.tabs.lock();
                    let had = !tabs.is_empty();
                    tabs.clear();
                    // 严格遵循 tabs -> active_target 锁序
                    *session.active_target.lock() = String::new();
                    had
                };
                session.sub_targets.lock().clear();
                session.inflight_requests.lock().clear();
                *session.control_mode.write() = ControlMode::Agent;
                *session.pause_reason.write() = None;
                session.control_notify.notify_waiters();
                if had_tabs {
                    session.broadcast_state();
                }
            }
        });
        *self.event_task.lock() = Some(task);
    }

    /// 处理单条 CDP 事件；所有需要等待 CDP 往返或 DNS I/O 的动作均派发到独立任务，绝不阻塞事件泵。
    fn handle_cdp_event(self: &Arc<Self>, ev: &CdpEvent) {
        if ev.session_id.is_none() {
            match ev.method.as_str() {
                "Target.targetCreated" if !self.is_external() => {
                    // 仅对明确归属本会话（匹配 openerId / openerFrameId / 独立 browserContextId）的
                    // target 检查初始 URL，不干扰同进程其他项目或外部 Chrome 用户标签页。
                    if let Some(info) = ev.params.get("targetInfo") {
                        let target_type =
                            info.get("type").and_then(Value::as_str).unwrap_or_default();
                        let ctx_id = info.get("browserContextId").and_then(Value::as_str);
                        let opener_id = info.get("openerId").and_then(Value::as_str);
                        let opener_frame = info.get("openerFrameId").and_then(Value::as_str);
                        let url = info.get("url").and_then(Value::as_str).unwrap_or_default();
                        let target_id = info
                            .get("targetId")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let belongs = opener_id.is_some_and(|op| self.owns_target(op))
                            || opener_frame.is_some_and(|f| self.owns_frame(f))
                            || matches!(
                                (&self.browser_context_id, ctx_id),
                                (Some(mine), Some(other)) if mine == other
                            );
                        if target_type == "page"
                            && belongs
                            && !url.is_empty()
                            && !target_id.is_empty()
                            && self.url_guard.read().check(url).is_err()
                        {
                            let cdp = self.cdp.clone();
                            let tid = target_id.to_owned();
                            tokio::spawn(async move {
                                let _ = cdp
                                    .call("Target.closeTarget", json!({"targetId": tid}))
                                    .await;
                            });
                        }
                    }
                }
                "Target.targetDestroyed" => {
                    if let Some(target_id) = ev.params.get("targetId").and_then(Value::as_str) {
                        self.remove_closed_tab_state(target_id);
                    }
                }
                "Target.detachedFromTarget" => {
                    if let Some(sid) = ev.params.get("sessionId").and_then(Value::as_str) {
                        self.sub_targets.lock().remove(sid);
                        self.inflight_requests.lock().remove(sid);
                        // 外部连接不订阅全局目标发现；用户关闭受管页时按会话 ID 回收。
                        if self.is_external() {
                            let closed = self
                                .tabs
                                .lock()
                                .iter()
                                .find(|tab| tab.cdp_session_id == sid)
                                .map(|tab| tab.target_id.clone());
                            if let Some(id) = closed {
                                self.remove_closed_tab_state(&id);
                            }
                        }
                    }
                }
                "Browser.downloadWillBegin" if !self.is_external() => {
                    self.handle_download_will_begin(&ev.params);
                }
                "Browser.downloadProgress" if !self.is_external() => {
                    self.handle_download_progress(&ev.params);
                }
                _ => {}
            }
            return;
        }

        let Some(sid) = ev.session_id.as_deref() else {
            return;
        };
        let is_tab = self.tabs.lock().iter().any(|tab| tab.cdp_session_id == sid);
        let is_sub = !is_tab && self.sub_targets.lock().contains_key(sid);
        if !is_tab && !is_sub {
            return;
        }

        match ev.method.as_str() {
            "Target.attachedToTarget" => {
                // 受管页签或子 iframe 通过 page-level `Target.setAutoAttach` 暂停并附加的新 target。
                let Some(child_sid) = ev
                    .params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return;
                };
                let target_info = ev.params.get("targetInfo").cloned().unwrap_or(Value::Null);
                let waiting = ev
                    .params
                    .get("waitingForDebugger")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let parent_sid = if is_tab {
                    Some(sid.to_owned())
                } else {
                    self.sub_targets
                        .lock()
                        .get(sid)
                        .and_then(|s| s.parent_tab_cdp_sid.clone())
                };
                let session = Arc::clone(self);
                tokio::spawn(async move {
                    session
                        .handle_attached_child(child_sid, target_info, waiting, parent_sid)
                        .await;
                });
            }
            "Target.detachedFromTarget" => {
                if let Some(child_sid) = ev.params.get("sessionId").and_then(Value::as_str) {
                    self.sub_targets.lock().remove(child_sid);
                    self.inflight_requests.lock().remove(child_sid);
                    let removed_tab = {
                        let tabs = self.tabs.lock();
                        tabs.iter()
                            .find(|t| t.cdp_session_id == child_sid)
                            .map(|t| t.target_id.clone())
                    };
                    if let Some(tid) = removed_tab {
                        self.remove_closed_tab_state(&tid);
                    }
                }
            }
            "Fetch.requestPaused" => {
                let Some(request_id) = ev
                    .params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return;
                };
                let url = ev
                    .params
                    .pointer("/request/url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let source_url = ev
                    .params
                    .pointer("/request/headers/Referer")
                    .or_else(|| ev.params.pointer("/request/headers/referer"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        // 对于子请求或同标签跳转，用当前标签 URL 作为来源上下文
                        let is_doc = ev.params.get("resourceType").and_then(Value::as_str)
                            == Some("Document");
                        let redirected = ev.params.get("redirectedRequestId").is_some();
                        if !is_doc || redirected {
                            self.tabs
                                .lock()
                                .iter()
                                .find(|t| t.cdp_session_id == sid)
                                .map(|t| t.url.clone())
                                .filter(|u| !u.is_empty() && u != "about:blank")
                        } else {
                            None
                        }
                    });
                let guard = self.url_guard.read().clone();
                let cdp = self.cdp.clone();
                let sid_owned = sid.to_owned();
                let session = Arc::clone(self);
                // Request 阶段会对重定向的每一跳重新暂停，覆盖导航、popup、iframe、worker 与子资源。
                // 在独立任务中异步执行 DNS/URL/跨边界 SSRF 校验并回复，避免阻塞事件循环。
                tokio::spawn(async move {
                    let blocked = guard
                        .check_request_from_source(&url, source_url.as_deref())
                        .await
                        .is_err();
                    if blocked {
                        session.host_facts.lock().record_blocked_url(&url);
                    }
                    let (method, params) = if blocked {
                        (
                            "Fetch.failRequest",
                            json!({"requestId": request_id, "errorReason": "BlockedByClient"}),
                        )
                    } else {
                        ("Fetch.continueRequest", json!({"requestId": request_id}))
                    };
                    if let Err(err) = cdp.call_session(&sid_owned, method, params).await {
                        tracing::debug!(%err, "浏览器请求拦截响应失败");
                    }
                });
            }
            "Network.requestWillBeSent" => {
                if let Some(request_id) = ev.params.get("requestId").and_then(Value::as_str) {
                    let req_url = ev
                        .params
                        .pointer("/request/url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let req_method = ev
                        .params
                        .pointer("/request/method")
                        .and_then(Value::as_str)
                        .unwrap_or("GET")
                        .to_owned();
                    let resource_type = ev
                        .params
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("Other")
                        .to_owned();
                    let req_headers = ev
                        .params
                        .pointer("/request/headers")
                        .map(sanitize_headers_for_log)
                        .unwrap_or_default();
                    let mut all = self.inflight_requests.lock();
                    let map = all.entry(sid.to_owned()).or_default();
                    Self::record_inflight_headers(
                        map,
                        request_id.to_owned(),
                        req_url,
                        req_method,
                        resource_type,
                        req_headers,
                    );
                }
            }
            "Network.loadingFinished" => {
                if let Some(request_id) = ev.params.get("requestId").and_then(Value::as_str)
                    && let Some(map) = self.inflight_requests.lock().get_mut(sid)
                {
                    map.remove(request_id);
                }
            }
            "Page.frameStartedLoading" if is_tab => {
                let frame_id = ev.params.get("frameId").and_then(Value::as_str);
                let mut changed = false;
                {
                    let mut tabs = self.tabs.lock();
                    if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid)
                        && (frame_id.is_none()
                            || tab.main_frame_id.is_none()
                            || tab.main_frame_id.as_deref() == frame_id)
                        && (!tab.is_loading || tab.load_error.is_some())
                    {
                        tab.is_loading = true;
                        tab.load_error = None;
                        changed = true;
                    }
                }
                if changed {
                    self.broadcast_state();
                }
            }
            "Page.frameStoppedLoading" if is_tab => {
                let frame_id = ev.params.get("frameId").and_then(Value::as_str);
                let mut target_to_refresh: Option<String> = None;
                {
                    let mut tabs = self.tabs.lock();
                    if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid)
                        && (frame_id.is_none()
                            || tab.main_frame_id.is_none()
                            || tab.main_frame_id.as_deref() == frame_id)
                    {
                        tab.is_loading = false;
                        target_to_refresh = Some(tab.target_id.clone());
                    }
                }
                if let Some(tid) = target_to_refresh {
                    self.broadcast_state();
                    let session = Arc::clone(self);
                    tokio::spawn(async move {
                        session.refresh_tab_meta(&tid).await;
                        session.refresh_tab_nav_history(&tid).await;
                    });
                }
            }
            "Page.frameNavigated" if is_tab || is_sub => {
                if let Some(frame) = ev.params.get("frame")
                    && frame.get("parentId").is_none()
                {
                    let url = frame
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let frame_id = frame.get("id").and_then(Value::as_str).map(str::to_owned);
                    if is_sub {
                        if let Some(sub) = self.sub_targets.lock().get_mut(sid) {
                            sub.url = url;
                            sub.main_frame_id = frame_id.or(sub.main_frame_id.take());
                            sub.isolated_world_id = None;
                        }
                        return;
                    }
                    let blocked = !url.is_empty() && self.url_guard.read().check(&url).is_err();
                    if blocked {
                        self.host_facts.lock().record_blocked_url(&url);
                        let cdp = self.cdp.clone();
                        let sid_owned = sid.to_owned();
                        tokio::spawn(async move {
                            let _ = cdp
                                .call_session(
                                    &sid_owned,
                                    "Page.navigate",
                                    json!({"url": "about:blank"}),
                                )
                                .await;
                        });
                        return;
                    }
                    self.host_facts.lock().record_visited_url(&url);
                    let mut nav_target: Option<String> = None;
                    {
                        let mut tabs = self.tabs.lock();
                        if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid) {
                            self.last_snapshots.lock().remove(&tab.target_id);
                            tab.url = url;
                            tab.load_error = None;
                            tab.main_frame_id = frame_id.or(tab.main_frame_id.take());
                            tab.isolated_world_id = None;
                            nav_target = Some(tab.target_id.clone());
                        }
                    }
                    self.broadcast_state();
                    if let Some(tid) = nav_target {
                        let session = Arc::clone(self);
                        tokio::spawn(async move {
                            session.refresh_tab_nav_history(&tid).await;
                        });
                    }
                }
            }
            "Page.navigatedWithinDocument" if is_tab => {
                if let Some(url) = ev.params.get("url").and_then(Value::as_str) {
                    self.host_facts.lock().record_visited_url(url);
                    let mut nav_target: Option<String> = None;
                    {
                        let mut tabs = self.tabs.lock();
                        if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid) {
                            tab.url = url.to_owned();
                            nav_target = Some(tab.target_id.clone());
                        }
                    }
                    self.broadcast_state();
                    if let Some(tid) = nav_target {
                        let session = Arc::clone(self);
                        tokio::spawn(async move {
                            session.refresh_tab_nav_history(&tid).await;
                        });
                    }
                }
            }
            "Page.screencastFrame" if is_tab => {
                // 无订阅者时直接丢弃且不回 ack，借助 Chromium 飞行帧背压立即止帧。
                if self.screencast_subs.load(Ordering::Acquire) == 0 {
                    return;
                }
                let Some(data_b64) = ev.params.get("data").and_then(Value::as_str) else {
                    return;
                };
                let frame_sid = ev
                    .params
                    .get("sessionId")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                // 仅接收当前活跃页签的 Screencast 帧，杜绝切 tab 后的残留尾帧串屏闪烁
                let active_frame_target = {
                    let tabs = self.tabs.lock();
                    let active_id = self.active_target.lock().clone();
                    tabs.iter()
                        .find(|t| t.target_id == active_id)
                        .or_else(|| tabs.first())
                        .filter(|t| t.cdp_session_id == sid)
                        .map(|t| t.target_id.clone())
                };
                let Some(target_id) = active_frame_target else {
                    // 非活跃页签若残留推流，直接发 stopScreencast 止血，不再回 ack 邀请后续帧。
                    let cdp = self.cdp.clone();
                    let sid_owned = sid.to_owned();
                    tokio::spawn(async move {
                        let _ = cdp
                            .call_session(&sid_owned, "Page.stopScreencast", json!({}))
                            .await;
                    });
                    return;
                };
                let (expected_vw, expected_vh) = *self.viewport.lock();
                let width = ev
                    .params
                    .pointer("/metadata/deviceWidth")
                    .and_then(Value::as_u64)
                    .unwrap_or(expected_vw as u64) as u32;
                let height = ev
                    .params
                    .pointer("/metadata/deviceHeight")
                    .and_then(Value::as_u64)
                    .unwrap_or(expected_vh as u64) as u32;
                let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_b64) else {
                    let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
                    self.enqueue_screencast_ack(frame_id, sid.to_owned(), frame_sid, true);
                    return;
                };
                // 解析 JPEG SOF 真实分辨率并校验过期尺寸帧：丢弃 resize 过渡期的旧尺寸帧并立刻回 ack。
                let jpeg_dims = parse_jpeg_dimensions(&raw);
                if is_screencast_frame_stale(expected_vw, expected_vh, width, height, jpeg_dims) {
                    let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
                    self.enqueue_screencast_ack(frame_id, sid.to_owned(), frame_sid, true);
                    return;
                }
                let generation = (self.frame_generation.load(Ordering::Acquire) & 0xFFFF) as u16;
                let jpeg = Bytes::from(raw);
                *self.last_frame.lock() =
                    Some((target_id.clone(), jpeg.clone(), width, height, generation));
                let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
                let sent = self
                    .screencast_tx
                    .send(ScreencastEvent::Frame {
                        target_id,
                        frame_id,
                        jpeg,
                        width,
                        height,
                        generation,
                        flags: 0,
                    })
                    .is_ok();
                if sent {
                    self.enqueue_screencast_ack(frame_id, sid.to_owned(), frame_sid, false);
                    self.schedule_settle_frame();
                }
            }
            "Runtime.bindingCalled" if is_tab => {
                if ev.params.get("name").and_then(Value::as_str) == Some("__mocHostEvent")
                    && let Some(payload_str) = ev.params.get("payload").and_then(Value::as_str)
                    && let Ok(msg) = serde_json::from_str::<Value>(payload_str)
                {
                    let kind = msg.get("kind").and_then(Value::as_str).unwrap_or_default();
                    match kind {
                        "cursor" => {
                            if let Some(cursor) = msg.get("cursor").and_then(Value::as_str) {
                                let changed = {
                                    let mut slot = self.last_css_cursor.write();
                                    if *slot != cursor {
                                        *slot = cursor.to_owned();
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if changed {
                                    let _ = self
                                        .screencast_tx
                                        .send(ScreencastEvent::CssCursor(cursor.to_owned()));
                                }
                            }
                        }
                        "meta" => {
                            let title = msg.get("title").and_then(Value::as_str);
                            let favicon = msg.get("favicon").and_then(Value::as_str);
                            let theme = msg.get("theme").and_then(Value::as_str);
                            let mut changed = false;
                            {
                                let mut tabs = self.tabs.lock();
                                if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid)
                                {
                                    if let Some(t) = title
                                        && tab.title != t
                                    {
                                        tab.title = t.to_owned();
                                        changed = true;
                                    }
                                    if let Some(fav) = favicon {
                                        let next = (!fav.is_empty()).then(|| fav.to_owned());
                                        if tab.favicon != next {
                                            tab.favicon = next;
                                            changed = true;
                                        }
                                    }
                                    if let Some(th) = theme {
                                        let parsed = if th == "dark" {
                                            PageTheme::Dark
                                        } else {
                                            PageTheme::Light
                                        };
                                        if tab.page_theme != parsed {
                                            tab.page_theme = parsed;
                                            changed = true;
                                        }
                                    }
                                }
                            }
                            if changed {
                                self.broadcast_state();
                            }
                        }
                        _ => {}
                    }
                }
            }
            "Runtime.consoleAPICalled" => {
                let level = ev
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("log")
                    .to_owned();
                let text = ev
                    .params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .map(|arg| {
                                arg.get("value")
                                    .map(|v| match v {
                                        Value::String(s) => s.clone(),
                                        other => other.to_string(),
                                    })
                                    .or_else(|| {
                                        arg.get("description")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                if !text.is_empty() {
                    let is_err = matches!(level.as_str(), "error" | "warn" | "warning" | "assert");
                    let entry = ConsoleEntry {
                        level,
                        text: truncate_chars(&text, 400),
                        at_ms: now_ms(),
                    };
                    {
                        let mut logs = self.console_logs.lock();
                        if logs.len() >= LOG_RING_CAPACITY {
                            logs.pop_front();
                        }
                        logs.push_back(entry.clone());
                    }
                    let _ = self.screencast_tx.send(ScreencastEvent::Console(entry));
                    if is_err {
                        self.broadcast_state();
                    }
                }
            }
            "Runtime.exceptionThrown" => {
                let desc = ev
                    .params
                    .pointer("/exceptionDetails/exception/description")
                    .or_else(|| ev.params.pointer("/exceptionDetails/text"))
                    .and_then(Value::as_str)
                    .unwrap_or("Uncaught exception");
                let entry = ConsoleEntry {
                    level: "error".into(),
                    text: truncate_chars(desc, 400),
                    at_ms: now_ms(),
                };
                {
                    let mut logs = self.console_logs.lock();
                    if logs.len() >= LOG_RING_CAPACITY {
                        logs.pop_front();
                    }
                    logs.push_back(entry.clone());
                }
                let _ = self.screencast_tx.send(ScreencastEvent::Console(entry));
                self.broadcast_state();
            }
            "Network.loadingFailed" => {
                let req_id_str = ev
                    .params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let tracked = if !req_id_str.is_empty() {
                    self.inflight_requests
                        .lock()
                        .get_mut(sid)
                        .and_then(|map| map.remove(&req_id_str))
                } else {
                    None
                };
                let error = ev
                    .params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
                    .to_owned();
                let kind_from_ev = ev.params.get("type").and_then(Value::as_str);
                let (raw_url, method, kind, duration_ms, req_headers) = match tracked {
                    Some(info) => (
                        info.url,
                        info.method,
                        kind_from_ev.unwrap_or(&info.resource_type).to_owned(),
                        Some(info.started.elapsed().as_millis() as u64),
                        info.request_headers,
                    ),
                    None => {
                        let k = kind_from_ev.unwrap_or("Other").to_owned();
                        (format!("({k})"), "GET".into(), k, None, Vec::new())
                    }
                };
                let safe_url = truncate_chars(&sanitize_url_for_log(&raw_url), 240);
                // 记录主文档导航错误（排除用户主动中止与新导航覆盖产生的 ERR_ABORTED），用于画布错误遮罩。
                if is_tab && kind == "Document" && !error.contains("ERR_ABORTED") {
                    let mut tabs = self.tabs.lock();
                    if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid) {
                        tab.is_loading = false;
                        tab.load_error = Some(LoadError {
                            code: error.clone(),
                            message: format!("Failed to load {safe_url}: {error}"),
                            url: safe_url.clone(),
                        });
                    }
                }
                self.push_network_request_entry(
                    req_id_str,
                    &raw_url,
                    method.clone(),
                    kind,
                    None,
                    false,
                    Some(truncate_chars(&error, 200)),
                    duration_ms,
                    req_headers,
                    Vec::new(),
                );
                let entry = NetworkErrorEntry {
                    url: safe_url,
                    method,
                    status: None,
                    error: truncate_chars(&error, 200),
                    at_ms: now_ms(),
                };
                {
                    let mut errs = self.network_errors.lock();
                    if errs.len() >= LOG_RING_CAPACITY {
                        errs.pop_front();
                    }
                    errs.push_back(entry.clone());
                }
                let _ = self
                    .screencast_tx
                    .send(ScreencastEvent::NetworkError(entry));
                self.broadcast_state();
            }
            "Network.responseReceived" => {
                // 连接目标层校验（覆盖主文档、fetch/XHR 及子 target）：若因 DNS Rebinding 实际连到云元数据 IP，
                // 立即动态封禁该域名并中止加载，对页签直接重置到 about:blank 防止脚本读取并外带响应体。
                let remote_ip = ev
                    .params
                    .pointer("/response/remoteIPAddress")
                    .and_then(Value::as_str)
                    .map(|raw| raw.trim_matches(['[', ']']));
                if let Some(ip_str) = remote_ip
                    && let Ok(ip) = ip_str.parse::<IpAddr>()
                    && is_cloud_metadata_ip(ip)
                {
                    let url = ev
                        .params
                        .pointer("/response/url")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if let Ok(parsed) = reqwest::Url::parse(url)
                        && let Some(host) = parsed.host_str()
                    {
                        self.url_guard.read().block_metadata_host(host);
                    }
                    self.host_facts.lock().record_blocked_url(url);
                    let cdp = self.cdp.clone();
                    let sid_owned = sid.to_owned();
                    tokio::spawn(async move {
                        let _ = cdp
                            .call_session_timeout(
                                &sid_owned,
                                "Runtime.terminateExecution",
                                json!({}),
                                Duration::from_secs(1),
                            )
                            .await;
                        let _ = cdp
                            .call_session_timeout(
                                &sid_owned,
                                "Page.stopLoading",
                                json!({}),
                                Duration::from_secs(1),
                            )
                            .await;
                        if is_tab {
                            let _ = cdp
                                .call_session_timeout(
                                    &sid_owned,
                                    "Page.navigate",
                                    json!({"url": "about:blank"}),
                                    Duration::from_secs(2),
                                )
                                .await;
                        }
                    });
                    let mut errs = self.network_errors.lock();
                    if errs.len() >= LOG_RING_CAPACITY {
                        errs.pop_front();
                    }
                    errs.push_back(NetworkErrorEntry {
                        url: truncate_chars(&sanitize_url_for_log(url), 240),
                        method: "HTTP".into(),
                        status: None,
                        error: format!("blocked connection to cloud metadata IP {ip}"),
                        at_ms: now_ms(),
                    });
                    return;
                }
                let req_id_str = ev
                    .params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let url = ev
                    .params
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let status = ev
                    .params
                    .pointer("/response/status")
                    .and_then(Value::as_u64)
                    .unwrap_or(200);
                let status_text = ev
                    .params
                    .pointer("/response/statusText")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let resp_headers = ev
                    .params
                    .pointer("/response/headers")
                    .map(sanitize_headers_for_log)
                    .unwrap_or_default();
                let resource_type = ev
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("Other")
                    .to_owned();
                let tracked_meta = if !req_id_str.is_empty() {
                    self.inflight_requests
                        .lock()
                        .get(sid)
                        .and_then(|map| map.get(&req_id_str))
                        .map(|info| {
                            (
                                info.method.clone(),
                                info.started.elapsed().as_millis() as u64,
                                info.request_headers.clone(),
                            )
                        })
                } else {
                    None
                };
                let (method, duration_ms, req_headers) = match tracked_meta {
                    Some((m, d, h)) => (m, Some(d), h),
                    None => ("GET".into(), None, Vec::new()),
                };
                self.push_network_request_entry(
                    req_id_str,
                    url,
                    method.clone(),
                    resource_type,
                    Some(status as u16),
                    status < 400,
                    (status >= 400).then(|| truncate_chars(status_text, 120)),
                    duration_ms,
                    req_headers,
                    resp_headers,
                );
                if status >= 400 {
                    let entry = NetworkErrorEntry {
                        url: truncate_chars(&sanitize_url_for_log(url), 240),
                        method,
                        status: Some(status as u16),
                        error: truncate_chars(
                            if status_text.is_empty() {
                                "HTTP error"
                            } else {
                                status_text
                            },
                            120,
                        ),
                        at_ms: now_ms(),
                    };
                    {
                        let mut errs = self.network_errors.lock();
                        if errs.len() >= LOG_RING_CAPACITY {
                            errs.pop_front();
                        }
                        errs.push_back(entry.clone());
                    }
                    let _ = self
                        .screencast_tx
                        .send(ScreencastEvent::NetworkError(entry));
                    self.broadcast_state();
                }
            }
            "Page.javascriptDialogOpening" if is_tab => {
                let msg = ev
                    .params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let dtype = ev
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("alert")
                    .to_owned();
                let default_prompt = ev
                    .params
                    .get("defaultPrompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let url = ev
                    .params
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let has_browser_handler = ev
                    .params
                    .get("hasBrowserHandler")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let dialog_id = format!(
                    "dlg_{}",
                    self.next_dialog_seq.fetch_add(1, Ordering::Relaxed)
                );

                // 1) 当有 WebUI 观察者且处于人工可交互态（人工接管、等待人工或 AI 空闲）时，
                //    交由 WebUI 内置模态对话框响应，避免 Headless 模式下弹窗永久冻结渲染进程。
                let route_to_human_ui = self.screencast_subs.load(Ordering::Acquire) > 0
                    && self.human_interactive_allowed();
                if route_to_human_ui {
                    let info = PendingDialog {
                        id: dialog_id.clone(),
                        dialog_type: dtype.clone(),
                        message: truncate_chars(&msg, 600),
                        default_prompt: truncate_chars(&default_prompt, 240),
                        url: sanitize_url_for_log(&url),
                        has_browser_handler,
                    };
                    *self.pending_dialog.lock() = Some(ActiveDialog {
                        info: info.clone(),
                        cdp_session_id: sid.to_owned(),
                    });
                    let _ = self.screencast_tx.send(ScreencastEvent::DialogOpened(info));
                    // 5 分钟超时自动取消，防止前端断连后渲染进程永久挂死。
                    let weak = Arc::downgrade(self);
                    let id_for_timeout = dialog_id;
                    tokio::spawn(async move {
                        tokio::time::sleep(DIALOG_FAILSAFE_TIMEOUT).await;
                        if let Some(session) = weak.upgrade() {
                            let _ = session
                                .respond_dialog(Some(&id_for_timeout), false, None)
                                .await;
                        }
                    });
                } else {
                    // 2) AI 忙碌或无前端订阅时，安全自动处理并记入脚本事件队列 + HUD + 控制台。
                    let accept = matches!(dtype.as_str(), "alert" | "beforeunload");
                    let summary = format!(
                        "{dtype} ({}): {}",
                        if accept { "accepted" } else { "dismissed" },
                        truncate_chars(&msg, 200)
                    );
                    self.record_recent_event("dialog", summary.clone());
                    self.push_script_event(
                        "dialog",
                        json!({
                            "id": dialog_id,
                            "type": dtype,
                            "message": msg,
                            "defaultValue": default_prompt,
                            "handled": true,
                            "accepted": accept,
                        }),
                    );
                    let entry = ConsoleEntry {
                        level: "warning".into(),
                        text: format!(
                            "[auto-handled {dtype} dialog] {}",
                            truncate_chars(&msg, 240)
                        ),
                        at_ms: now_ms(),
                    };
                    {
                        let mut logs = self.console_logs.lock();
                        if logs.len() >= LOG_RING_CAPACITY {
                            logs.pop_front();
                        }
                        logs.push_back(entry.clone());
                    }
                    let _ = self.screencast_tx.send(ScreencastEvent::Console(entry));
                    let cdp = self.cdp.clone();
                    let sid_owned = sid.to_owned();
                    tokio::spawn(async move {
                        let _ = cdp
                            .call_session(
                                &sid_owned,
                                "Page.handleJavaScriptDialog",
                                json!({"accept": accept}),
                            )
                            .await;
                    });
                }
            }
            "Page.fileChooserOpened" if is_tab => {
                let mode = ev
                    .params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("selectSingle")
                    .to_owned();
                let backend_node_id = ev.params.get("backendNodeId").and_then(Value::as_i64);
                let frame_id = ev
                    .params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let target_id = self
                    .tabs
                    .lock()
                    .iter()
                    .find(|t| t.cdp_session_id == sid)
                    .map(|t| t.target_id.clone())
                    .unwrap_or_default();
                let chooser_id = format!(
                    "fc_{}",
                    self.next_dialog_seq.fetch_add(1, Ordering::Relaxed)
                );
                let info = PendingFileChooser {
                    chooser_id: chooser_id.clone(),
                    multiple: mode == "selectMultiple",
                    mode,
                    backend_node_id,
                    frame_id,
                };
                *self.pending_file_chooser.lock() = Some(ActiveFileChooser {
                    info: info.clone(),
                    cdp_session_id: sid.to_owned(),
                });
                if self.screencast_subs.load(Ordering::Acquire) > 0
                    && self.human_interactive_allowed()
                {
                    let _ = self
                        .screencast_tx
                        .send(ScreencastEvent::FileChooserOpened(info));
                } else {
                    self.record_recent_event(
                        "filechooser",
                        format!("file chooser opened ({})", info.mode),
                    );
                    self.push_script_event(
                        "filechooser",
                        json!({
                            "chooserId": chooser_id,
                            "multiple": info.multiple,
                            "targetId": target_id,
                        }),
                    );
                }
            }
            _ => {}
        }
    }

    fn remove_closed_tab_state(self: &Arc<Self>, target_id: &str) {
        // 严格遵循 tabs -> active_target 锁序，杜绝与 state_snapshot / resolve_tab 的 AB-BA 死锁。
        let (removed, active_changed, has_remaining) = {
            let mut tabs = self.tabs.lock();
            let removed = tabs
                .iter()
                .position(|t| t.target_id == target_id)
                .map(|idx| tabs.remove(idx));
            let mut changed = false;
            if let Some(ref tab) = removed {
                let mut active = self.active_target.lock();
                if *active == tab.target_id {
                    *active = tabs
                        .first()
                        .map(|t| t.target_id.clone())
                        .unwrap_or_default();
                    changed = true;
                }
            }
            (removed, changed, !tabs.is_empty())
        };
        if let Some(tab) = removed {
            self.inflight_requests.lock().remove(&tab.cdp_session_id);
            self.last_snapshots.lock().remove(&tab.target_id);
            if active_changed {
                *self.last_frame.lock() = None;
                if has_remaining && self.screencast_subs.load(Ordering::Acquire) > 0 {
                    let session = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = session.start_screencast_on_active().await;
                    });
                }
            }
            self.broadcast_state();
        }
    }

    async fn attach_tab_children(&self, sid: &str) {
        let mut params = json!({"autoAttach":true, "waitForDebuggerOnStart":true, "flatten":true});
        if self.is_external() {
            // 外部实例的其他页面和共享 worker 不属于当前会话。
            params["filter"] = json!([{"type":"iframe"}, {"type":"worker"}]);
        }
        let _ = self
            .cdp
            .call_session(sid, "Target.setAutoAttach", params)
            .await;
    }

    async fn activate_managed_tab(&self, tab: &TabState) {
        if !self.is_external() {
            let _ = self
                .cdp
                .call_session(&tab.cdp_session_id, "Page.bringToFront", json!({}))
                .await;
        }
    }
    async fn handle_attached_child(
        self: &Arc<Self>,
        child_sid: String,
        target_info: Value,
        waiting_for_debugger: bool,
        parent_tab_cdp_sid: Option<String>,
    ) {
        let target_type = target_info
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if self.is_external() && !matches!(target_type, "iframe" | "worker") {
            crate::manager::resume_and_detach(&self.cdp, &child_sid, waiting_for_debugger).await;
            return;
        }
        let target_id = target_info
            .get("targetId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let url = target_info
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("about:blank")
            .to_owned();
        let title = target_info
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        if target_type == "page" && !target_id.is_empty() {
            self.adopt_popup_tab(target_id, child_sid, url, title, waiting_for_debugger)
                .await;
        } else {
            self.adopt_sub_target(
                child_sid,
                target_id,
                target_type,
                url,
                parent_tab_cdp_sid,
                waiting_for_debugger,
            )
            .await;
        }
    }

    /// 接管页面自行创建的 popup（`window.open` / `target="_blank"`）：
    /// 在目标执行前先校验 URL、安装 `Fetch.enable` 与全部安全守卫，最后才放行。
    pub(crate) async fn adopt_popup_tab(
        &self,
        target_id: String,
        cdp_session_id: String,
        initial_url: String,
        initial_title: String,
        waiting_for_debugger: bool,
    ) {
        // 已托管的 tab 若收到重复 auto-attach（例如本会话刚主动 createTarget），直接放行并分离重复 session。
        if self.owns_target(&target_id) {
            if waiting_for_debugger {
                let _ = self
                    .cdp
                    .call_session(
                        &cdp_session_id,
                        "Runtime.runIfWaitingForDebugger",
                        json!({}),
                    )
                    .await;
            }
            let _ = self
                .cdp
                .call(
                    "Target.detachFromTarget",
                    json!({"sessionId": cdp_session_id}),
                )
                .await;
            return;
        }

        if !initial_url.is_empty() {
            let guard = self.url_guard.read().clone();
            if guard.check_async(&initial_url).await.is_err() {
                let _ = self
                    .cdp
                    .call("Target.closeTarget", json!({"targetId": target_id}))
                    .await;
                return;
            }
        }

        // 人工接管或 AI 空闲时点击链接/弹窗（如 OAuth 登录）自动切过去展示，避免后台静默打开导致画面无响应。
        let make_active = self.human_interactive_allowed();
        let owner = if make_active {
            TabOwner::Human
        } else {
            TabOwner::Agent
        };
        let popup_url = if initial_url.is_empty() {
            "about:blank".to_owned()
        } else {
            initial_url
        };
        if let Err(err) = self
            .initialize_tab_session(
                target_id.clone(),
                cdp_session_id,
                popup_url.clone(),
                initial_title,
                waiting_for_debugger,
                make_active,
                owner,
            )
            .await
        {
            tracing::warn!(%err, target_id, "popup 页签安装请求守卫失败，已强制关闭");
            let _ = self
                .cdp
                .call("Target.closeTarget", json!({"targetId": target_id}))
                .await;
        } else {
            self.record_recent_event(
                "popup",
                format!(
                    "opened popup tab {target_id} ({})",
                    truncate_chars(&popup_url, 120)
                ),
            );
            self.push_script_event("popup", json!({ "targetId": target_id, "url": popup_url }));
        }
    }

    /// 接管受管页签派生的非 page 子 target（OOPIF iframe / worker / service_worker / shared_worker）：
    /// 登记 `sub_targets` 并启用 `Fetch.enable` 与 `Network.enable`；对 OOPIF iframe 同时启用
    /// `Page`/`Runtime`/`DOM` 与 Isolated World 注入，支持跨域感知与 `frameLocator`；守卫安装失败时绝不放行。
    pub(crate) async fn adopt_sub_target(
        &self,
        cdp_session_id: String,
        target_id: String,
        target_type: &str,
        url: String,
        parent_tab_cdp_sid: Option<String>,
        waiting_for_debugger: bool,
    ) {
        self.sub_targets.lock().insert(
            cdp_session_id.clone(),
            SubTargetInfo {
                cdp_session_id: cdp_session_id.clone(),
                target_id,
                target_type: target_type.to_owned(),
                url,
                main_frame_id: None,
                isolated_world_id: None,
                parent_tab_cdp_sid,
            },
        );
        let fetch_res = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Fetch.enable",
                json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            )
            .await;
        if let Err(err) = fetch_res {
            tracing::warn!(%err, target_type, "子 target 启用 Fetch.enable 失败，拒绝放行");
            self.sub_targets.lock().remove(&cdp_session_id);
            return;
        }
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Network.enable",
                json!({
                    "maxTotalBufferSize": 1024 * 1024,
                    "maxResourceBufferSize": 128 * 1024,
                }),
            )
            .await;
        if target_type == "iframe" {
            let _ = self
                .cdp
                .call_session(&cdp_session_id, "Page.enable", json!({}))
                .await;
            let _ = self
                .cdp
                .call_session(&cdp_session_id, "Runtime.enable", json!({}))
                .await;
            let _ = self
                .cdp
                .call_session(&cdp_session_id, "DOM.enable", json!({}))
                .await;
            let _ = self
                .cdp
                .call_session(
                    &cdp_session_id,
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({
                        "source": PAGE_AGENT_JS,
                        "worldName": "moc_page_agent",
                    }),
                )
                .await;
            self.attach_tab_children(&cdp_session_id).await;
            if let Ok(tree) = self
                .cdp
                .call_session(&cdp_session_id, "Page.getFrameTree", json!({}))
                .await
            {
                let fid = tree
                    .pointer("/frameTree/frame/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let furl = tree
                    .pointer("/frameTree/frame/url")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(sub) = self.sub_targets.lock().get_mut(&cdp_session_id) {
                    if fid.is_some() {
                        sub.main_frame_id = fid;
                    }
                    if let Some(u) = furl
                        && !u.is_empty()
                    {
                        sub.url = u;
                    }
                }
            }
        }
        if waiting_for_debugger {
            let _ = self
                .cdp
                .call_session(
                    &cdp_session_id,
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                )
                .await;
        }
    }

    /// 打开新标签页并初始化 CDP 域、视口、请求守卫与 Isolated World 注入。
    pub async fn open_new_tab(&self) -> Result<String, BrowserError> {
        self.open_new_tab_with_owner(TabOwner::Agent).await
    }

    async fn open_new_tab_with_owner(&self, owner: TabOwner) -> Result<String, BrowserError> {
        // Chromium 134+ 在非 newWindow 的 `Target.createTarget` 中拒绝 width/height/left/top/windowState
        //（-32602 "Target position can only be set for new windows"）。
        // 视口尺寸由启动参数 `--window-size` 与 `initialize_tab_session` 中的
        // `Emulation.setDeviceMetricsOverride` 在放行目标前精确应用。
        let mut create_params = json!({
            "url": "about:blank",
        });
        if self.is_external() {
            create_params["background"] = json!(true);
        }
        if let Some(ctx_id) = &self.browser_context_id {
            create_params["browserContextId"] = Value::String(ctx_id.clone());
        }

        let (target_id, cdp_session_id, waiting_for_debugger) =
            if let TabSource::Managed(creator) = &self.tab_source {
                creator(create_params).await?
            } else {
                let created = self.cdp.call("Target.createTarget", create_params).await?;
                let target_id = created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Cdp {
                        code: -32000,
                        message: "Target.createTarget missing targetId".into(),
                    })?
                    .to_owned();
                let attached = self
                    .cdp
                    .call(
                        "Target.attachToTarget",
                        json!({"targetId": target_id, "flatten": true}),
                    )
                    .await?;
                let sid = attached
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Cdp {
                        code: -32000,
                        message: "Target.attachToTarget missing sessionId".into(),
                    })?
                    .to_owned();
                (target_id, sid, false)
            };

        self.initialize_tab_session(
            target_id.clone(),
            cdp_session_id,
            "about:blank".into(),
            String::new(),
            waiting_for_debugger,
            true,
            owner,
        )
        .await?;
        Ok(target_id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn initialize_tab_session(
        &self,
        target_id: String,
        cdp_session_id: String,
        initial_url: String,
        initial_title: String,
        waiting_for_debugger: bool,
        make_active: bool,
        owner: TabOwner,
    ) -> Result<(), BrowserError> {
        let (vw, vh) = *self.viewport.lock();
        let dpr = (self.viewport_dpr_x100.load(Ordering::Acquire) as f64 / 100.0).clamp(1.0, 2.0);

        // 先登记页签再启用 Fetch.enable，保证首条 `Fetch.requestPaused` 到达时立即归属本会话；
        // 若检测到并发重复 attach，务必放行并分离重复 sessionId，避免残留暂停会话冻住 popup。
        let already_exists = {
            let mut tabs = self.tabs.lock();
            if tabs.iter().any(|t| t.target_id == target_id) {
                true
            } else {
                tabs.push(TabState {
                    target_id: target_id.clone(),
                    cdp_session_id: cdp_session_id.clone(),
                    main_frame_id: None,
                    isolated_world_id: None,
                    url: initial_url,
                    title: initial_title,
                    is_loading: false,
                    can_go_back: false,
                    can_go_forward: false,
                    favicon: None,
                    owner,
                    load_error: None,
                    page_theme: PageTheme::Light,
                });
                false
            }
        };
        if already_exists {
            if waiting_for_debugger {
                let _ = self
                    .cdp
                    .call_session_timeout(
                        &cdp_session_id,
                        "Runtime.runIfWaitingForDebugger",
                        json!({}),
                        Duration::from_secs(2),
                    )
                    .await;
            }
            let _ = self
                .cdp
                .call(
                    "Target.detachFromTarget",
                    json!({"sessionId": cdp_session_id}),
                )
                .await;
            return Ok(());
        }

        // 在允许任何导航或放行暂停 target 前启用请求拦截；失败时回收页签，绝不带失效守卫继续。
        if let Err(err) = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Fetch.enable",
                json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            )
            .await
        {
            self.close_tab(&target_id).await?;
            return Err(err);
        }

        // 启用核心 CDP 域、子 target 暂停自动附加（覆盖 OOPIF iframe 与 worker）与 Isolated World 自动注入。
        let _ = self
            .cdp
            .call_session(&cdp_session_id, "Page.enable", json!({}))
            .await;
        let _ = self
            .cdp
            .call_session(&cdp_session_id, "Runtime.enable", json!({}))
            .await;
        let _ = self
            .cdp
            .call_session(&cdp_session_id, "DOM.enable", json!({}))
            .await;
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Network.enable",
                json!({
                    "maxTotalBufferSize": 4 * 1024 * 1024,
                    "maxResourceBufferSize": 256 * 1024,
                }),
            )
            .await;
        self.attach_tab_children(&cdp_session_id).await;
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            )
            .await;
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": vw,
                    "height": vh,
                    "deviceScaleFactor": dpr,
                    "mobile": self.viewport_mobile.load(Ordering::Acquire),
                }),
            )
            .await;
        // 拦截 `<input type="file">` 原生系统弹窗，转交 WebUI 文件桥或脚本控制。
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Page.setInterceptFileChooserDialog",
                json!({"enabled": true}),
            )
            .await;
        // 绑定轻量宿主事件通道，供 Isolated World 内的 page_agent 实时推送 CSS 光标、标题与主题变化。
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Runtime.addBinding",
                json!({
                    "name": "__mocHostEvent",
                    "executionContextName": "moc_page_agent",
                }),
            )
            .await;
        let _ = self
            .cdp
            .call_session(
                &cdp_session_id,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": PAGE_AGENT_JS,
                    "worldName": "moc_page_agent",
                }),
            )
            .await;

        let main_frame_id = self
            .cdp
            .call_session(&cdp_session_id, "Page.getFrameTree", json!({}))
            .await
            .ok()
            .and_then(|v| {
                v.pointer("/frameTree/frame/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });

        {
            let mut tabs = self.tabs.lock();
            if let Some(tab) = tabs.iter_mut().find(|t| t.target_id == target_id) {
                tab.main_frame_id = main_frame_id;
            }
        }

        if waiting_for_debugger {
            let _ = self
                .cdp
                .call_session(
                    &cdp_session_id,
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                )
                .await;
        }

        let became_active = {
            let tabs = self.tabs.lock();
            if tabs.iter().any(|t| t.target_id == target_id) {
                let mut active = self.active_target.lock();
                if make_active || active.is_empty() {
                    *active = target_id.clone();
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if became_active && self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
        }
        self.broadcast_state();
        Ok(())
    }

    fn resolve_tab(&self, target_id: Option<&str>) -> Result<TabState, BrowserError> {
        let tabs = self.tabs.lock();
        if tabs.is_empty() {
            return Err(BrowserError::Page {
                code: "E_NO_PAGE".into(),
                message: "No open browser page in this session".into(),
            });
        }
        let wanted = target_id
            .map(str::to_owned)
            .unwrap_or_else(|| self.active_target.lock().clone());
        tabs.iter()
            .find(|t| t.target_id == wanted)
            .or_else(|| {
                tabs.first()
                    .filter(|_| !self.is_external() || target_id.is_none())
            })
            .cloned()
            .ok_or_else(|| BrowserError::Page {
                code: "E_NO_PAGE".into(),
                message: "Target page not found".into(),
            })
    }

    /// 通用 Isolated World 创建与 `page_agent.js`（v2）注入，供主 tab 与 OOPIF 子帧共用。
    async fn ensure_isolated_world_for_cdp(
        &self,
        cdp_session_id: &str,
        cached_frame_id: Option<String>,
        cached_ctx_id: Option<i64>,
    ) -> Result<(String, i64), BrowserError> {
        if let Some(ctx_id) = cached_ctx_id {
            let check = self
                .cdp
                .call_session(
                    cdp_session_id,
                    "Runtime.evaluate",
                    json!({
                        "expression": "Boolean(globalThis.__mocPageAgent && globalThis.__mocPageAgent.__version === 3)",
                        "contextId": ctx_id,
                        "returnByValue": true,
                    }),
                )
                .await;
            if let Ok(val) = check
                && val.pointer("/result/value").and_then(Value::as_bool) == Some(true)
            {
                return Ok((cached_frame_id.unwrap_or_default(), ctx_id));
            }
        }

        let frame_id = match cached_frame_id {
            Some(id) if !id.is_empty() => id,
            _ => self
                .cdp
                .call_session(cdp_session_id, "Page.getFrameTree", json!({}))
                .await?
                .pointer("/frameTree/frame/id")
                .and_then(Value::as_str)
                .ok_or_else(|| BrowserError::Cdp {
                    code: -32000,
                    message: "Page.getFrameTree missing main frame id".into(),
                })?
                .to_owned(),
        };

        let created = self
            .cdp
            .call_session(
                cdp_session_id,
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame_id,
                    "worldName": "moc_page_agent",
                    "grantUniveralAccess": true,
                }),
            )
            .await?;
        let ctx_id = created
            .get("executionContextId")
            .and_then(Value::as_i64)
            .ok_or_else(|| BrowserError::Cdp {
                code: -32000,
                message: "Page.createIsolatedWorld missing executionContextId".into(),
            })?;

        let injected = self
            .cdp
            .call_session(
                cdp_session_id,
                "Runtime.evaluate",
                json!({
                    "expression": PAGE_AGENT_JS,
                    "contextId": ctx_id,
                    "returnByValue": false,
                }),
            )
            .await?;
        if let Some(exception) = injected.get("exceptionDetails") {
            return Err(BrowserError::Page {
                code: "E_PAGE_AGENT_INIT".into(),
                message: exception
                    .pointer("/exception/description")
                    .or_else(|| exception.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("Page agent initialization failed")
                    .into(),
            });
        }

        Ok((frame_id, ctx_id))
    }

    /// 确保目标页的 Isolated World 已创建并注入 `page_agent.js`，返回其 `(cdp_session_id, executionContextId)`。
    async fn ensure_isolated_world(&self, target_id: &str) -> Result<(String, i64), BrowserError> {
        let tab = self.resolve_tab(Some(target_id))?;
        let (frame_id, ctx_id) = self
            .ensure_isolated_world_for_cdp(
                &tab.cdp_session_id,
                tab.main_frame_id.clone(),
                tab.isolated_world_id,
            )
            .await?;
        {
            let mut tabs = self.tabs.lock();
            if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == target_id) {
                if !frame_id.is_empty() {
                    entry.main_frame_id = Some(frame_id);
                }
                entry.isolated_world_id = Some(ctx_id);
            }
        }
        Ok((tab.cdp_session_id, ctx_id))
    }

    /// 确保指定 OOPIF 子帧的 Isolated World 已注入 `page_agent.js`。
    async fn ensure_oopif_isolated_world(&self, sub_cdp_sid: &str) -> Result<i64, BrowserError> {
        let (cached_frame, cached_ctx) = {
            let subs = self.sub_targets.lock();
            let sub = subs.get(sub_cdp_sid).ok_or_else(|| BrowserError::Page {
                code: "E_NOT_FOUND".into(),
                message: "Cross-origin iframe target is no longer attached".into(),
            })?;
            (sub.main_frame_id.clone(), sub.isolated_world_id)
        };
        let (frame_id, ctx_id) = self
            .ensure_isolated_world_for_cdp(sub_cdp_sid, cached_frame, cached_ctx)
            .await?;
        if let Some(sub) = self.sub_targets.lock().get_mut(sub_cdp_sid) {
            if !frame_id.is_empty() {
                sub.main_frame_id = Some(frame_id);
            }
            sub.isolated_world_id = Some(ctx_id);
        }
        Ok(ctx_id)
    }

    /// 在指定 CDP session + Isolated World 内调用 `globalThis.__mocPageAgent.<method>(...args)`。
    async fn call_agent_on_context(
        &self,
        cdp_sid: &str,
        ctx_id: i64,
        method: &str,
        args_json: Value,
        await_promise: bool,
        timeout: Option<Duration>,
    ) -> Result<Value, BrowserError> {
        let serialized_args = serde_json::to_string(&args_json)
            .map_err(|err| BrowserError::InvalidArgument(err.to_string()))?;
        let expr = format!("globalThis.__mocPageAgent[{method:?}](...{serialized_args})");
        let params = json!({
            "expression": expr,
            "contextId": ctx_id,
            "returnByValue": true,
            "awaitPromise": await_promise,
        });
        let resp = match timeout {
            Some(dur) => {
                self.cdp
                    .call_session_timeout(cdp_sid, "Runtime.evaluate", params, dur)
                    .await?
            }
            None => {
                self.cdp
                    .call_session(cdp_sid, "Runtime.evaluate", params)
                    .await?
            }
        };

        if let Some(exc) = resp.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("page agent evaluation threw an exception");
            return Err(BrowserError::Page {
                code: "E_PAGE_EVAL".into(),
                message: msg.to_owned(),
            });
        }
        Ok(resp
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// 在 Isolated World 内调用 `globalThis.__mocPageAgent.<method>(...args)` 并返回反序列化 JSON。
    async fn call_page_agent(
        &self,
        target_id: &str,
        method: &str,
        args_json: Value,
        await_promise: bool,
    ) -> Result<Value, BrowserError> {
        self.call_page_agent_timeout(target_id, method, args_json, await_promise, None)
            .await
    }

    /// 在 Isolated World 内调用 `page_agent.js` 方法，可选指定显式 CDP 超时（避免长等待被默认 30s 截断）。
    async fn call_page_agent_timeout(
        &self,
        target_id: &str,
        method: &str,
        mut args_json: Value,
        await_promise: bool,
        timeout: Option<Duration>,
    ) -> Result<Value, BrowserError> {
        let frame = self
            .route_agent_args(target_id, method, &mut args_json)
            .await?;
        let mut result = self
            .call_agent_on_context(
                &frame.sid,
                frame.context_id,
                method,
                args_json,
                await_promise,
                timeout,
            )
            .await?;
        frames::translate_result(&mut result, &frame);
        Ok(result)
    }

    /// 同步刷新页签当前 URL 与标题。
    async fn refresh_tab_meta(&self, target_id: &str) -> (String, String) {
        self.refresh_tab_meta_timeout(target_id, None).await
    }

    async fn refresh_tab_meta_timeout(
        &self,
        target_id: &str,
        timeout: Option<Duration>,
    ) -> (String, String) {
        let Ok(tab) = self.resolve_tab(Some(target_id)) else {
            return (String::new(), String::new());
        };
        let params = json!({
            "expression": "(() => { const icon = document.querySelector('link[rel~=\"icon\" i], link[rel=\"shortcut icon\" i]'); let dark = false; try { const bg = getComputedStyle(document.body || document.documentElement).backgroundColor; const m = bg && bg.match(/rgba?\\((\\d+),\\s*(\\d+),\\s*(\\d+)(?:,\\s*([\\d.]+))?\\)/); if (m) { const a = m[4] !== undefined ? parseFloat(m[4]) : 1; if (a > 0.2) { const lum = (0.299 * +m[1] + 0.587 * +m[2] + 0.114 * +m[3]) / 255; dark = lum < 0.45; } else { dark = matchMedia('(prefers-color-scheme: dark)').matches; } } } catch {} return { url: location.href, title: document.title || '', favicon: (icon && icon.href) || '', theme: dark ? 'dark' : 'light' }; })()",
            "returnByValue": true,
        });
        let eval = match timeout {
            Some(dur) => {
                self.cdp
                    .call_session_timeout(&tab.cdp_session_id, "Runtime.evaluate", params, dur)
                    .await
            }
            None => {
                self.cdp
                    .call_session(&tab.cdp_session_id, "Runtime.evaluate", params)
                    .await
            }
        };
        if let Ok(val) = eval
            && let Some(obj) = val.pointer("/result/value")
        {
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(&tab.url)
                .to_owned();
            let title = obj
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&tab.title)
                .to_owned();
            let favicon = obj
                .get("favicon")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let page_theme = if obj.get("theme").and_then(Value::as_str) == Some("dark") {
                PageTheme::Dark
            } else {
                PageTheme::Light
            };
            let mut changed = false;
            {
                let mut tabs = self.tabs.lock();
                if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == target_id)
                    && (entry.url != url
                        || entry.title != title
                        || entry.favicon != favicon
                        || entry.page_theme != page_theme)
                {
                    entry.url.clone_from(&url);
                    entry.title.clone_from(&title);
                    entry.favicon = favicon;
                    entry.page_theme = page_theme;
                    changed = true;
                }
            }
            if changed {
                self.broadcast_state();
            }
            return (url, title);
        }
        (tab.url, tab.title)
    }

    // —— 控制权管理（AI / 人工接管 / 等待人工操作） ——

    /// 等待控制权归还 AI（若当前正被人工接管则挂起直到交还或取消，并实时广播等待信号给前端）。
    pub async fn wait_for_agent_control(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserError> {
        if *self.control_mode.read() == ControlMode::Agent {
            return Ok(());
        }
        let _waiting = AgentWaitingGuard::enter(self);
        loop {
            let notified = self.control_notify.notified();
            if *self.control_mode.read() == ControlMode::Agent {
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = notified => {}
            }
        }
    }

    /// 人工接管控制权：等待正在进行的原子动作结束，然后锁定控制权给用户。
    pub async fn takeover(&self) -> BrowserStateSnapshot {
        let _guard = self.action_lock.lock().await;
        *self.control_mode.write() = ControlMode::Human;
        self.note_screencast_activity();
        self.broadcast_state();
        self.state_snapshot()
    }

    /// 人工交还控制权给 AI（同时唤醒 `browser_pause_for_user`）。
    pub fn release(&self) -> BrowserStateSnapshot {
        *self.control_mode.write() = ControlMode::Agent;
        *self.pause_reason.write() = None;
        self.control_notify.notify_waiters();
        self.broadcast_state();
        self.state_snapshot()
    }

    /// 进入人工暂停；调用方负责等待归还控制权，并在取消或超时时释放暂停。
    pub async fn begin_user_pause(&self, reason: String) {
        let _guard = self.action_lock.lock().await;
        *self.control_mode.write() = ControlMode::WaitingForUser;
        *self.pause_reason.write() = Some(reason);
        self.broadcast_state();
    }

    // —— Screencast 实时推流与背压 ——

    /// 订阅当前会话的实时 JPEG Screencast 帧与状态事件。
    pub async fn subscribe_screencast(
        self: &Arc<Self>,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> ScreencastSubscription {
        if let Some(w) = max_width {
            self.screencast_max_w
                .store(w.clamp(320, 1920), Ordering::Relaxed);
        }
        if let Some(h) = max_height {
            self.screencast_max_h
                .store(h.clamp(240, 1200), Ordering::Relaxed);
        }
        let rx = self.screencast_tx.subscribe();
        let prev = self.screencast_subs.fetch_add(1, Ordering::AcqRel);
        self.note_screencast_activity();
        let mut initial_frame = self.last_frame.lock().clone();
        if prev == 0 || initial_frame.is_none() {
            let _ = self.start_screencast_on_active().await;
            initial_frame = self.last_frame.lock().clone();
        }
        if initial_frame.is_none() {
            let session = Arc::clone(self);
            tokio::spawn(async move {
                session.push_fallback_preview_frame().await;
            });
        }
        ScreencastSubscription {
            session: Arc::clone(self),
            rx,
            initial_frame,
            initial_logs: Some(ScreencastEvent::Logs {
                console: self.recent_console_logs(LOG_RING_CAPACITY),
                network: self.recent_network_errors(LOG_RING_CAPACITY),
                requests: self.recent_network_requests(LOG_RING_CAPACITY),
            }),
            initial_dialog: self.pending_dialog(),
            initial_file_chooser: self.pending_file_chooser(),
            initial_downloads: self.recent_downloads(),
            initial_css_cursor: self.current_css_cursor(),
        }
    }

    pub async fn set_screencast_viewport(&self, max_width: u32, max_height: u32) {
        self.set_screencast_viewport_with_dpr(max_width, max_height, None)
            .await;
    }

    pub async fn set_screencast_viewport_with_dpr(
        &self,
        max_width: u32,
        max_height: u32,
        dpr: Option<f64>,
    ) {
        let clamped_w = max_width.clamp(320, 2560);
        let clamped_h = max_height.clamp(240, 1600);
        let prev_w = self.screencast_max_w.swap(clamped_w, Ordering::Relaxed);
        let prev_h = self.screencast_max_h.swap(clamped_h, Ordering::Relaxed);
        let mut dpr_changed = false;
        if let Some(raw_dpr) = dpr {
            let scaled = (raw_dpr.clamp(1.0, 2.0) * 100.0).round() as u32;
            let prev_dpr = self.viewport_dpr_x100.swap(scaled, Ordering::AcqRel);
            if prev_dpr != scaled {
                dpr_changed = true;
                let (vw, vh) = *self.viewport.lock();
                let mobile = self.viewport_mobile.load(Ordering::Acquire);
                let _ = self.apply_viewport_with_dpr(vw, vh, mobile, scaled).await;
            }
        }
        if prev_w == clamped_w && prev_h == clamped_h && !dpr_changed {
            return;
        }
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
        }
    }

    async fn start_screencast_on_active(&self) -> Result<(), BrowserError> {
        let _stream_guard = self.screencast_lock.lock().await;
        if self.screencast_subs.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        self.note_screencast_activity();
        let tab = self.resolve_tab(None)?;
        self.frame_generation.fetch_add(1, Ordering::AcqRel);
        let prev_target = {
            let mut slot = self.screencast_target.lock();
            let prev = slot.clone();
            *slot = Some(tab.cdp_session_id.clone());
            prev
        };
        if prev_target.as_deref() != Some(&tab.cdp_session_id) {
            *self.last_frame.lock() = None;
            self.broadcast_state();
        }
        if let Some(old_sid) = prev_target
            && old_sid != tab.cdp_session_id
        {
            let _ = self
                .cdp
                .call_session(&old_sid, "Page.stopScreencast", json!({}))
                .await;
            {
                let mut state = self.screencast_pacer.lock();
                state.pending.retain(|ack| ack.cdp_session_id != old_sid);
                state.last_ack_sent_at = None;
            }
            self.screencast_pacer_notify.notify_one();
        }
        let dpr = (self.viewport_dpr_x100.load(Ordering::Acquire) as f64 / 100.0).clamp(1.0, 2.0);
        let max_w = ((self.screencast_max_w.load(Ordering::Relaxed) as f64 * dpr).round() as u32)
            .clamp(320, 2560);
        let max_h = ((self.screencast_max_h.load(Ordering::Relaxed) as f64 * dpr).round() as u32)
            .clamp(240, 1600);
        let _ = self
            .cdp
            .call_session(
                &tab.cdp_session_id,
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 74,
                    "maxWidth": max_w,
                    "maxHeight": max_h,
                    "everyNthFrame": 1,
                }),
            )
            .await;
        Ok(())
    }

    /// 静态页面在首次订阅或重连时合成器可能不主动吐帧；手动截一张 JPEG 作为首帧，避免永久转圈。
    async fn push_fallback_preview_frame(&self) {
        let frame_seq = self.next_frame_id.load(Ordering::Acquire);
        let gen_before = self.frame_generation.load(Ordering::Acquire);
        let Ok(tab) = self.resolve_tab(None) else {
            return;
        };
        let resp = self
            .cdp
            .call_session_timeout(
                &tab.cdp_session_id,
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": 82 }),
                Duration::from_secs(3),
            )
            .await;
        let Ok(val) = resp else {
            return;
        };
        let Some(data_b64) = val.get("data").and_then(Value::as_str) else {
            return;
        };
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_b64) else {
            return;
        };
        if !self
            .resolve_tab(None)
            .is_ok_and(|current| current.target_id == tab.target_id)
        {
            return;
        }
        if self.next_frame_id.load(Ordering::Acquire) != frame_seq
            || self.frame_generation.load(Ordering::Acquire) != gen_before
        {
            return;
        }
        let (vw, vh) = *self.viewport.lock();
        let generation = (gen_before & 0xFFFF) as u16;
        let jpeg = Bytes::from(raw);
        *self.last_frame.lock() = Some((tab.target_id.clone(), jpeg.clone(), vw, vh, generation));
        let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.screencast_tx.send(ScreencastEvent::Frame {
            target_id: tab.target_id,
            frame_id,
            jpeg,
            width: vw,
            height: vh,
            generation,
            flags: 1,
        });
    }

    async fn stop_screencast_if_idle(&self) {
        let _stream_guard = self.screencast_lock.lock().await;
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            return;
        }
        let tabs: Vec<String> = self
            .tabs
            .lock()
            .iter()
            .map(|t| t.cdp_session_id.clone())
            .collect();
        for sid in tabs {
            let _ = self
                .cdp
                .call_session(&sid, "Page.stopScreencast", json!({}))
                .await;
        }
        *self.screencast_target.lock() = None;
        {
            let mut state = self.screencast_pacer.lock();
            state.pending.clear();
            state.last_ack_sent_at = None;
        }
        self.screencast_pacer_notify.notify_one();
    }

    fn screencast_min_interval(
        &self,
        state: &ScreencastPacerState,
        now: tokio::time::Instant,
    ) -> Duration {
        let recent_activity = state
            .last_activity_at
            .is_some_and(|at| now.saturating_duration_since(at) < SCREENCAST_ACTIVITY_HOLD);
        if self.is_agent_busy() || recent_activity {
            SCREENCAST_ACTIVE_MIN_INTERVAL
        } else {
            SCREENCAST_IDLE_MIN_INTERVAL
        }
    }

    fn note_screencast_activity(&self) {
        let mut state = self.screencast_pacer.lock();
        state.last_activity_at = Some(tokio::time::Instant::now());
        if !state.pending.is_empty() {
            self.screencast_pacer_notify.notify_one();
        }
    }

    fn enqueue_screencast_ack(
        self: &Arc<Self>,
        frame_id: u64,
        cdp_session_id: String,
        frame_session_id: i64,
        client_acked: bool,
    ) {
        let should_spawn = {
            let mut state = self.screencast_pacer.lock();
            while state.pending.len() >= MAX_PENDING_SCREENCAST_ACKS {
                state.pending.pop_front();
            }
            state.pending.push_back(PendingAck {
                frame_id,
                cdp_session_id,
                frame_session_id,
                received_at: tokio::time::Instant::now(),
                client_acked,
            });
            if state.driver_running {
                false
            } else {
                state.driver_running = true;
                true
            }
        };
        if should_spawn {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                Self::run_screencast_pacer(weak).await;
            });
        } else {
            self.screencast_pacer_notify.notify_one();
        }
    }

    /// 单任务 Screencast 确认节流器：按活跃/空闲最小帧间隔向 Chromium 回发
    /// `Page.screencastFrameAck`，并在等待期间不持有强引用 `Arc<BrowserSession>`。
    async fn run_screencast_pacer(weak: std::sync::Weak<Self>) {
        loop {
            let Some(session) = weak.upgrade() else {
                break;
            };
            let next = {
                let mut state = session.screencast_pacer.lock();
                if session.screencast_subs.load(Ordering::Acquire) == 0 {
                    state.pending.clear();
                    state.driver_running = false;
                    break;
                }
                let Some(front) = state.pending.front() else {
                    state.driver_running = false;
                    break;
                };
                let now = tokio::time::Instant::now();
                let min_interval = session.screencast_min_interval(&state, now);
                let paced_at = state
                    .last_ack_sent_at
                    .map(|last| last + min_interval)
                    .unwrap_or(front.received_at);
                let ready_at = if front.client_acked {
                    paced_at
                } else {
                    (front.received_at + SCREENCAST_ACK_FALLBACK_TIMEOUT).max(paced_at)
                };
                if now >= ready_at {
                    let ack = state.pending.pop_front().expect("队首待确认帧存在");
                    state.last_ack_sent_at = Some(now);
                    Ok(ack)
                } else {
                    Err(ready_at)
                }
            };
            match next {
                Ok(ack) => {
                    let _ = session
                        .cdp
                        .call_session(
                            &ack.cdp_session_id,
                            "Page.screencastFrameAck",
                            json!({"sessionId": ack.frame_session_id}),
                        )
                        .await;
                }
                Err(deadline) => {
                    let notify = Arc::clone(&session.screencast_pacer_notify);
                    drop(session);
                    tokio::select! {
                        biased;
                        _ = notify.notified() => {}
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            }
        }
    }

    /// 客户端绘制完一帧后回传确认，按节流间隔触发 `Page.screencastFrameAck` 背压放行下一帧。
    pub async fn ack_screencast_frame(&self, frame_id: u64) {
        if frame_id == 0 {
            return;
        }
        let mut changed = false;
        {
            let mut state = self.screencast_pacer.lock();
            for pending in &mut state.pending {
                if pending.frame_id <= frame_id && !pending.client_acked {
                    pending.client_acked = true;
                    changed = true;
                }
            }
        }
        if changed {
            self.screencast_pacer_notify.notify_one();
        }
    }

    // —— 前端人工接管输入转发 ——

    #[inline(never)]
    pub fn human_mouse(
        &self,
        ev: HumanMouseEvent,
    ) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_mouse(ev, false))
    }

    /// WebUI 侧鼠标转发：AI 空闲时可直接交互，仅在 AI 正在操作且未接管时拒绝。
    #[inline(never)]
    pub fn human_mouse_ws(
        &self,
        ev: HumanMouseEvent,
    ) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_mouse(ev, true))
    }

    async fn dispatch_human_mouse(
        &self,
        ev: HumanMouseEvent,
        allow_when_idle: bool,
    ) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        self.note_screencast_activity();
        let allowed = if allow_when_idle {
            self.human_interactive_allowed()
        } else {
            *self.control_mode.read() != ControlMode::Agent
        };
        if !allowed {
            return Err(BrowserError::InvalidArgument(
                "take over control before sending manual mouse input".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        // 鼠标侧键直接映射到浏览器前进/后退导航（对齐桌面浏览器体验）。
        if ev.event == "down"
            && let Some(btn) = ev.button.as_deref()
            && matches!(btn, "back" | "forward")
        {
            self.navigate_history(&tab, btn).await?;
            return Ok(());
        }
        if ev.event == "up"
            && ev
                .button
                .as_deref()
                .is_some_and(|btn| matches!(btn, "back" | "forward"))
        {
            return Ok(());
        }
        let cdp_type = match ev.event.as_str() {
            "move" => "mouseMoved",
            "down" => "mousePressed",
            "up" => "mouseReleased",
            "wheel" => "mouseWheel",
            other => {
                return Err(BrowserError::InvalidArgument(format!(
                    "unknown mouse event `{other}`"
                )));
            }
        };
        let mut params = json!({
            "type": cdp_type,
            "x": ev.x,
            "y": ev.y,
            "modifiers": ev.modifiers.unwrap_or(0),
        });
        if cdp_type == "mouseWheel" {
            params["deltaX"] = json!(ev.delta_x.unwrap_or(0.0));
            params["deltaY"] = json!(ev.delta_y.unwrap_or(0.0));
        } else {
            *self.last_mouse_pos.lock() = (ev.x, ev.y);
            let default_btn = if cdp_type == "mouseMoved" {
                match ev.buttons.unwrap_or(0) {
                    b if (b & 1) != 0 => "left",
                    b if (b & 2) != 0 => "right",
                    b if (b & 4) != 0 => "middle",
                    _ => "none",
                }
            } else {
                "left"
            };
            params["button"] = json!(ev.button.unwrap_or_else(|| default_btn.to_owned()));
            params["buttons"] =
                json!(
                    ev.buttons
                        .unwrap_or(if cdp_type == "mousePressed" { 1 } else { 0 })
                );
            params["clickCount"] =
                json!(
                    ev.click_count
                        .unwrap_or(if cdp_type == "mouseMoved" { 0 } else { 1 })
                );
        }
        self.cdp
            .call_session(&tab.cdp_session_id, "Input.dispatchMouseEvent", params)
            .await?;
        Ok(())
    }

    #[inline(never)]
    pub fn human_key(
        &self,
        ev: HumanKeyEvent,
    ) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_key(ev, false))
    }

    /// WebUI 侧键盘转发：AI 空闲时可直接输入，补全缺失的 virtualKeyCode 与 Enter 文本。
    #[inline(never)]
    pub fn human_key_ws(
        &self,
        ev: HumanKeyEvent,
    ) -> futures_util::future::BoxFuture<'_, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_key(ev, true))
    }

    async fn dispatch_human_key(
        &self,
        ev: HumanKeyEvent,
        allow_when_idle: bool,
    ) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        self.note_screencast_activity();
        let allowed = if allow_when_idle {
            self.human_interactive_allowed()
        } else {
            *self.control_mode.read() != ControlMode::Agent
        };
        if !allowed {
            return Err(BrowserError::InvalidArgument(
                "take over control before sending manual keyboard input".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        let (_, mapped_code, mapped_vk, mapped_text) = map_key_spec(&ev.key);
        let modifiers = ev.modifiers.unwrap_or(0);
        let text = ev.text.or_else(|| {
            if ev.event == "down" && (modifiers & !8) == 0 {
                mapped_text
            } else {
                None
            }
        });
        // 区分 `rawKeyDown`（无文本控制键/修饰快捷键）与 `keyDown`（带文本输入），
        // 对齐 Chromium CDP 事件模型，避免长按与快捷键在富文本编辑器中丢事件或双输。
        let cdp_type = match ev.event.as_str() {
            "down" => {
                if text.is_some() {
                    "keyDown"
                } else {
                    "rawKeyDown"
                }
            }
            "up" => "keyUp",
            "char" => "char",
            other => {
                return Err(BrowserError::InvalidArgument(format!(
                    "unknown key event `{other}`"
                )));
            }
        };
        let mut params = json!({
            "type": cdp_type,
            "key": ev.key,
            "modifiers": modifiers,
            "autoRepeat": ev.repeat,
        });
        let code = ev.code.unwrap_or(mapped_code);
        if !code.is_empty() {
            params["code"] = json!(code);
        }
        if let Some(ref text) = text {
            params["text"] = json!(text);
            params["unmodifiedText"] = json!(text);
        }
        let vk = ev.key_code.filter(|&v| v > 0).unwrap_or(mapped_vk);
        if vk > 0 {
            params["windowsVirtualKeyCode"] = json!(vk);
            params["nativeVirtualKeyCode"] = json!(vk);
        }
        // 为常见 Ctrl/Meta 剪贴板/全选快捷键补全 CDP commands，确保 Headless Chromium 正确响应
        if matches!(cdp_type, "keyDown" | "rawKeyDown")
            && (modifiers == 2 || modifiers == 4)
            && let Some(cmd) = shortcut_edit_command(&ev.key)
        {
            params["commands"] = json!([cmd]);
        }
        self.cdp
            .call_session(&tab.cdp_session_id, "Input.dispatchKeyEvent", params)
            .await?;
        Ok(())
    }

    #[inline(never)]
    pub fn human_insert_text<'a>(
        &'a self,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_insert_text(text, false))
    }

    #[inline(never)]
    pub fn human_insert_text_ws<'a>(
        &'a self,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(), BrowserError>> {
        Box::pin(self.dispatch_human_insert_text(text, true))
    }

    async fn dispatch_human_insert_text(
        &self,
        text: &str,
        allow_when_idle: bool,
    ) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        self.note_screencast_activity();
        let allowed = if allow_when_idle {
            self.human_interactive_allowed()
        } else {
            *self.control_mode.read() != ControlMode::Agent
        };
        if !allowed {
            return Err(BrowserError::InvalidArgument(
                "take over control before inserting text".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        self.cdp
            .call_session(
                &tab.cdp_session_id,
                "Input.insertText",
                json!({"text": text}),
            )
            .await?;
        Ok(())
    }

    #[inline(never)]
    pub fn human_navigate<'a>(
        &'a self,
        url: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.dispatch_human_navigate(url, false))
    }

    #[inline(never)]
    pub fn human_navigate_ws<'a>(
        &'a self,
        url: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.dispatch_human_navigate(url, true))
    }

    async fn dispatch_human_navigate(
        &self,
        url: &str,
        allow_when_idle: bool,
    ) -> Result<BrowserStateSnapshot, BrowserError> {
        let _guard = self.action_lock.lock().await;
        self.note_screencast_activity();
        let allowed = if allow_when_idle {
            self.human_interactive_allowed()
        } else {
            *self.control_mode.read() != ControlMode::Agent
        };
        if !allowed {
            return Err(BrowserError::InvalidArgument(
                "take over control before manual navigation".into(),
            ));
        }
        let guard = self.url_guard.read().clone();
        let checked = guard.check_async(url).await?;
        let tab = self.resolve_tab(None)?;
        self.cdp
            .call_session(
                &tab.cdp_session_id,
                "Page.navigate",
                json!({"url": checked}),
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.refresh_tab_meta(&tab.target_id).await;
        Ok(self.state_snapshot())
    }

    /// 人工接管下的历史导航入口（仅允许在人工接管或人工暂停状态下执行，避免打断 AI 操作）。
    #[inline(never)]
    pub fn human_history<'a>(
        &'a self,
        action: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(), BrowserError>> {
        Box::pin(self.human_history_inner(action))
    }

    async fn human_history_inner(&self, action: &str) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        if *self.control_mode.read() == ControlMode::Agent {
            return Err(BrowserError::InvalidArgument(
                "take over control before manual history navigation".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        self.note_screencast_activity();
        self.navigate_history(&tab, action).await
    }

    /// WebUI 侧历史导航（AI 空闲或人工控制均可使用）。
    #[inline(never)]
    pub fn human_history_ws<'a>(
        &'a self,
        action: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(), BrowserError>> {
        Box::pin(self.human_history_ws_inner(action))
    }

    async fn human_history_ws_inner(&self, action: &str) -> Result<(), BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::InvalidArgument(
                "take over control before manual history navigation".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        self.note_screencast_activity();
        self.navigate_history(&tab, action).await
    }

    /// WebUI 侧切换活跃页签。
    #[inline(never)]
    pub fn human_switch_tab<'a>(
        &'a self,
        target_id: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.human_switch_tab_inner(target_id))
    }

    async fn human_switch_tab_inner(
        &self,
        target_id: &str,
    ) -> Result<BrowserStateSnapshot, BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::InvalidArgument(
                "take over control before switching tabs".into(),
            ));
        }
        let tab = self.resolve_tab(Some(target_id))?;
        {
            let tabs = self.tabs.lock();
            if tabs.iter().any(|t| t.target_id == tab.target_id) {
                *self.active_target.lock() = tab.target_id.clone();
            }
        }
        *self.last_frame.lock() = None;
        self.broadcast_state();
        self.activate_managed_tab(&tab).await;
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
            self.push_fallback_preview_frame().await;
        }
        self.refresh_tab_meta(&tab.target_id).await;
        self.broadcast_state();
        Ok(self.state_snapshot())
    }

    /// WebUI 侧新建页签（可选直接导航到指定 URL）。
    #[inline(never)]
    pub fn human_new_tab<'a>(
        &'a self,
        url: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.human_new_tab_inner(url))
    }

    async fn human_new_tab_inner(
        &self,
        url: Option<&str>,
    ) -> Result<BrowserStateSnapshot, BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::InvalidArgument(
                "take over control before opening a new tab".into(),
            ));
        }
        let target_id = self.open_new_tab_with_owner(TabOwner::Human).await?;
        if let Some(raw_url) = url.map(str::trim).filter(|u| !u.is_empty()) {
            let guard = self.url_guard.read().clone();
            let checked = guard.check_async(raw_url).await?;
            let tab = self.resolve_tab(Some(&target_id))?;
            self.cdp
                .call_session(
                    &tab.cdp_session_id,
                    "Page.navigate",
                    json!({"url": checked}),
                )
                .await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.refresh_tab_meta(&target_id).await;
        }
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            self.push_fallback_preview_frame().await;
        }
        self.broadcast_state();
        Ok(self.state_snapshot())
    }

    /// WebUI 侧关闭单个页签（若关闭的是最后一个页签，自动补充干净空白页避免意外销毁会话）。
    #[inline(never)]
    pub fn human_close_tab<'a>(
        &'a self,
        target_id: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.human_close_tab_inner(target_id))
    }

    async fn human_close_tab_inner(
        &self,
        target_id: &str,
    ) -> Result<BrowserStateSnapshot, BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::InvalidArgument(
                "take over control before closing a tab".into(),
            ));
        }
        self.close_tab(target_id).await?;
        if self.tabs.lock().is_empty() {
            let _ = self.open_new_tab().await;
        }
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
            self.push_fallback_preview_frame().await;
        }
        self.broadcast_state();
        Ok(self.state_snapshot())
    }

    /// WebUI 侧调整浏览器逻辑视口（支持 Desktop / Mobile / Fit Panel 预设与可选 HiDPI DPR）。
    #[inline(never)]
    pub fn human_set_viewport(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<BrowserStateSnapshot, BrowserError>> {
        self.human_set_viewport_with_dpr(width, height, mobile, None)
    }

    #[inline(never)]
    pub fn human_set_viewport_with_dpr(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
        dpr: Option<f64>,
    ) -> futures_util::future::BoxFuture<'_, Result<BrowserStateSnapshot, BrowserError>> {
        Box::pin(self.human_set_viewport_with_dpr_inner(width, height, mobile, dpr))
    }

    async fn human_set_viewport_with_dpr_inner(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
        dpr: Option<f64>,
    ) -> Result<BrowserStateSnapshot, BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::InvalidArgument(
                "take over control before resizing viewport".into(),
            ));
        }
        let scaled = dpr
            .map(|d| (d.clamp(1.0, 2.0) * 100.0).round() as u32)
            .unwrap_or_else(|| self.viewport_dpr_x100.load(Ordering::Acquire));
        self.apply_viewport_with_dpr(
            width.clamp(320, 3840),
            height.clamp(240, 2160),
            mobile,
            scaled,
        )
        .await?;
        Ok(self.state_snapshot())
    }

    async fn apply_viewport(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
    ) -> Result<(), BrowserError> {
        let scaled = self.viewport_dpr_x100.load(Ordering::Acquire);
        self.apply_viewport_with_dpr(width, height, mobile, scaled)
            .await
    }

    async fn apply_viewport_with_dpr(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
        dpr_x100: u32,
    ) -> Result<(), BrowserError> {
        let dpr = (dpr_x100 as f64 / 100.0).clamp(1.0, 2.0);
        let sessions: Vec<String> = self
            .tabs
            .lock()
            .iter()
            .map(|tab| tab.cdp_session_id.clone())
            .collect();
        for sid in sessions {
            self.cdp
                .call_session(
                    &sid,
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": width,
                        "height": height,
                        "deviceScaleFactor": dpr,
                        "mobile": mobile,
                    }),
                )
                .await?;
        }
        *self.viewport.lock() = (width, height);
        self.viewport_mobile.store(mobile, Ordering::Release);
        self.viewport_dpr_x100
            .store((dpr * 100.0).round() as u32, Ordering::Release);
        *self.last_mouse_pos.lock() = (width as f64 / 2.0, height as f64 / 2.0);
        *self.last_frame.lock() = None;
        self.frame_generation.fetch_add(1, Ordering::AcqRel);
        self.broadcast_state();
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            self.start_screencast_on_active().await?;
            self.push_fallback_preview_frame().await;
        }
        Ok(())
    }

    /// 清空控制台与网络观测缓冲（供 WebUI 日志抽屉清空按钮）。
    pub fn clear_logs(&self) {
        self.console_logs.lock().clear();
        self.network_errors.lock().clear();
        self.network_requests.lock().clear();
        let _ = self.screencast_tx.send(ScreencastEvent::Logs {
            console: Vec::new(),
            network: Vec::new(),
            requests: Vec::new(),
        });
        self.broadcast_state();
    }

    /// 针对显式目标页签执行历史导航（reload / stop / back / forward），供人工接管与脚本共同复用。
    async fn navigate_history(&self, tab: &TabState, action: &str) -> Result<(), BrowserError> {
        match action {
            "stop" => {
                self.cdp
                    .call_session(&tab.cdp_session_id, "Page.stopLoading", json!({}))
                    .await?;
                {
                    let mut tabs = self.tabs.lock();
                    if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == tab.target_id) {
                        entry.is_loading = false;
                    }
                }
                self.broadcast_state();
                return Ok(());
            }
            "reload" => {
                self.cdp
                    .call_session(&tab.cdp_session_id, "Page.reload", json!({}))
                    .await?;
            }
            "back" | "forward" => {
                let hist = self
                    .cdp
                    .call_session(&tab.cdp_session_id, "Page.getNavigationHistory", json!({}))
                    .await?;
                let current = hist
                    .get("currentIndex")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let entries = hist
                    .get("entries")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let next_idx = if action == "back" {
                    current - 1
                } else {
                    current + 1
                };
                if next_idx >= 0
                    && let Some(entry) = entries.get(next_idx as usize)
                    && let Some(entry_id) = entry.get("id").and_then(Value::as_i64)
                {
                    if let Some(target_url) = entry.get("url").and_then(Value::as_str)
                        && !target_url.is_empty()
                    {
                        let guard = self.url_guard.read().clone();
                        guard.check_async(target_url).await?;
                    }
                    self.cdp
                        .call_session(
                            &tab.cdp_session_id,
                            "Page.navigateToHistoryEntry",
                            json!({"entryId": entry_id}),
                        )
                        .await?;
                }
            }
            other => {
                return Err(BrowserError::InvalidArgument(format!(
                    "unknown history action `{other}`"
                )));
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.refresh_tab_meta(&tab.target_id).await;
        Ok(())
    }

    // —— 只读感知与截图 ——

    /// 抓取当前活动页紧凑 ARIA YAML 快照。
    #[inline(never)]
    pub fn snapshot(
        &self,
        opts: Value,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, BrowserError>> {
        Box::pin(async move {
            let tab = self.resolve_tab(None)?;
            self.snapshot_tab(&tab.target_id, opts).await
        })
    }

    /// 截取当前视口或指定元素/整页截图，等比缩放到长边 ≤1024px PNG。
    #[inline(never)]
    pub fn screenshot<'a>(
        &'a self,
        target_id: Option<&'a str>,
        clip: Option<(f64, f64, f64, f64)>,
        full_page: bool,
    ) -> futures_util::future::BoxFuture<'a, Result<CapturedScreenshot, BrowserError>> {
        Box::pin(self.screenshot_inner(target_id, clip, full_page))
    }

    async fn screenshot_inner(
        &self,
        target_id: Option<&str>,
        clip: Option<(f64, f64, f64, f64)>,
        full_page: bool,
    ) -> Result<CapturedScreenshot, BrowserError> {
        let tab = self.resolve_tab(target_id)?;
        let mut params = json!({ "format": "png" });
        if let Some((x, y, width, height)) = clip {
            params["clip"] = json!({
                "x": x.max(0.0),
                "y": y.max(0.0),
                "width": width.max(1.0),
                "height": height.max(1.0),
                "scale": 1,
            });
        } else if full_page {
            params["captureBeyondViewport"] = json!(true);
        }
        let resp = self
            .cdp
            .call_session(&tab.cdp_session_id, "Page.captureScreenshot", params)
            .await?;
        let data_b64 =
            resp.get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| BrowserError::Cdp {
                    code: -32000,
                    message: "Page.captureScreenshot returned empty data".into(),
                })?;
        let raw_png = base64::engine::general_purpose::STANDARD
            .decode(data_b64)
            .map_err(|err| BrowserError::Transport(format!("invalid base64 screenshot: {err}")))?;
        encode_scaled_png(&raw_png)
    }

    /// 截取指定定位器匹配元素的截图（自动滚动入视口并缩放到长边 ≤1024px）。
    #[inline(never)]
    pub fn screenshot_element(
        &self,
        chain: Value,
    ) -> futures_util::future::BoxFuture<'_, Result<CapturedScreenshot, BrowserError>> {
        Box::pin(self.screenshot_element_inner(chain))
    }

    async fn screenshot_element_inner(
        &self,
        chain: Value,
    ) -> Result<CapturedScreenshot, BrowserError> {
        let tab = self.resolve_tab(None)?;
        let target = self.resolve_locator_target(&tab.target_id, chain).await?;
        let rect = target.get("rect").ok_or_else(|| BrowserError::Page {
            code: "E_NOT_FOUND".into(),
            message: "Target element has no bounding rect".into(),
        })?;
        let clip = (
            rect.get("x").and_then(Value::as_f64).unwrap_or(0.0),
            rect.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            rect.get("width").and_then(Value::as_f64).unwrap_or(100.0),
            rect.get("height").and_then(Value::as_f64).unwrap_or(100.0),
        );
        self.screenshot(Some(&tab.target_id), Some(clip), false)
            .await
    }

    pub fn recent_console_logs(&self, limit: usize) -> Vec<ConsoleEntry> {
        let logs = self.console_logs.lock();
        let skip = logs.len().saturating_sub(limit);
        logs.iter().skip(skip).cloned().collect()
    }

    pub fn recent_network_errors(&self, limit: usize) -> Vec<NetworkErrorEntry> {
        let errs = self.network_errors.lock();
        let skip = errs.len().saturating_sub(limit);
        errs.iter().skip(skip).cloned().collect()
    }

    // —— Playwright QuickJS Facade 宿主操作分发器 ——

    #[inline(never)]
    pub fn dispatch_script_op<'a>(
        &'a self,
        op: &'a str,
        params: Value,
        upload_guard: &'a UploadGuard,
        cancel: &'a CancellationToken,
        deadline: tokio::time::Instant,
        screenshots: &'a mut Vec<CapturedScreenshot>,
    ) -> futures_util::future::BoxFuture<'a, Result<Value, BrowserError>> {
        Box::pin(self.dispatch_script_op_inner(
            op,
            params,
            upload_guard,
            cancel,
            deadline,
            screenshots,
        ))
    }

    async fn dispatch_script_op_inner(
        &self,
        op: &str,
        params: Value,
        upload_guard: &UploadGuard,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        screenshots: &mut Vec<CapturedScreenshot>,
    ) -> Result<Value, BrowserError> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(BrowserError::Timeout(format!(
                "browser operation `{op}` timed out"
            )));
        }
        let target_id_opt = params.get("targetId").and_then(Value::as_str);

        // 只读查询不抢控制权锁，也不触发光标移动
        if let Some(res) = Box::pin(self.dispatch_readonly_op(op, &params, target_id_opt)).await {
            return res;
        }

        // 所有写/导航/交互操作前先确认控制权归 AI，并持有原子动作锁
        self.wait_for_agent_control(cancel).await?;
        let _action_guard = self.action_lock.lock().await;
        if *self.control_mode.read() != ControlMode::Agent {
            return Err(BrowserError::HumanControlled);
        }
        let _busy = AgentBusyGuard::enter(self);

        match op {
            "newPage" | "bringToFront" | "closePage" | "goto" | "reload" | "goBack"
            | "goForward" | "waitForLoadState" | "waitForDomSettle" | "waitForSelector"
            | "waitForURL" | "waitForTimeout" | "setViewportSize" | "waitForEvent"
            | "handleScriptDialog" => {
                Box::pin(self.dispatch_nav_wait_op(op, &params, target_id_opt, cancel, deadline))
                    .await
            }
            "click"
            | "dblclick"
            | "hover"
            | "fill"
            | "type"
            | "press"
            | "pressSequentially"
            | "selectOption"
            | "check"
            | "scrollIntoView"
            | "setInputFiles"
            | "handleScriptFileChooser"
            | "focus"
            | "blur"
            | "selectText"
            | "dragTo"
            | "dragAndDrop"
            | "dispatchEvent" => {
                Box::pin(self.dispatch_dom_input_op(
                    op,
                    &params,
                    target_id_opt,
                    upload_guard,
                    cancel,
                    deadline,
                ))
                .await
            }
            "mouse" | "keyboard" | "screenshot" | "evaluate" => {
                Box::pin(self.dispatch_device_eval_op(
                    op,
                    &params,
                    target_id_opt,
                    cancel,
                    deadline,
                    screenshots,
                ))
                .await
            }
            other => Err(BrowserError::InvalidArgument(format!(
                "unsupported browser operation `{other}`"
            ))),
        }
    }

    #[inline(never)]
    async fn dispatch_readonly_op(
        &self,
        op: &str,
        params: &Value,
        target_id_opt: Option<&str>,
    ) -> Option<Result<Value, BrowserError>> {
        match op {
            "url" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let (url, _) = self.refresh_tab_meta(&tab.target_id).await;
                    Ok(Value::String(url))
                }
                .await,
            ),
            "title" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let (_, title) = self.refresh_tab_meta(&tab.target_id).await;
                    Ok(Value::String(title))
                }
                .await,
            ),
            "viewportSize" => {
                let (w, h) = *self.viewport.lock();
                Some(Ok(json!({"width": w, "height": h})))
            }
            "consoleLogs" => {
                let limit = params
                    .pointer("/options/limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                Some(Ok(
                    serde_json::to_value(self.recent_console_logs(limit)).unwrap_or(json!([]))
                ))
            }
            "networkErrors" => {
                let limit = params
                    .pointer("/options/limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                Some(Ok(
                    serde_json::to_value(self.recent_network_errors(limit)).unwrap_or(json!([]))
                ))
            }
            "listPages" => {
                let ids: Vec<String> = self
                    .tabs
                    .lock()
                    .iter()
                    .map(|t| t.target_id.clone())
                    .collect();
                Some(Ok(json!(ids)))
            }
            "snapshot" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let opts = params.get("options").cloned().unwrap_or(json!({}));
                    self.snapshot_tab(&tab.target_id, opts).await
                }
                .await,
            ),
            "count" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let chain = params.get("chain").cloned().unwrap_or(json!([]));
                    let res = self
                        .call_page_agent(&tab.target_id, "queryLocator", json!([chain]), false)
                        .await?;
                    Ok(res.get("count").cloned().unwrap_or(json!(0)))
                }
                .await,
            ),
            "pollEvents" => Some(Ok(self.script_event_queues.lock().drain_all())),
            "isVisible" | "isHidden" | "isEnabled" | "isDisabled" | "isChecked" | "isEditable"
            | "boundingBox" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let chain = params.get("chain").cloned().unwrap_or(json!([]));
                    let res = self
                        .call_page_agent(&tab.target_id, "queryLocator", json!([chain]), false)
                        .await?;
                    let first = res.pointer("/matches/0");
                    let visible = first
                        .and_then(|m| m.get("visible"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let disabled = first
                        .and_then(|m| m.get("disabled"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    Ok(match op {
                        "isVisible" => json!(visible),
                        "isHidden" => json!(!visible),
                        "isEnabled" => json!(!disabled),
                        "isDisabled" => json!(disabled),
                        "isChecked" => json!(
                            first
                                .and_then(|m| m.get("checked"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                        "isEditable" => json!(
                            first
                                .and_then(|m| m.get("editable"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                        "boundingBox" => first
                            .and_then(|m| m.get("rect"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        _ => Value::Null,
                    })
                }
                .await,
            ),
            "textContent" | "innerText" | "inputValue" | "innerHTML" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let chain = params.get("chain").cloned().unwrap_or(json!([]));
                    let res = self
                        .call_page_agent(&tab.target_id, "readText", json!([chain, op]), false)
                        .await?;
                    check_page_result(res, "value")
                }
                .await,
            ),
            "allTextContents" | "allInnerTexts" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let chain = params.get("chain").cloned().unwrap_or(json!([]));
                    let mode = if op == "allInnerTexts" {
                        "innerText"
                    } else {
                        "textContent"
                    };
                    let res = self
                        .call_page_agent(&tab.target_id, "readAllText", json!([chain, mode]), false)
                        .await?;
                    check_page_result(res, "values")
                }
                .await,
            ),
            "getAttribute" => Some(
                async {
                    let tab = self.resolve_tab(target_id_opt)?;
                    let chain = params.get("chain").cloned().unwrap_or(json!([]));
                    let attr = params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let res = self
                        .call_page_agent(&tab.target_id, "readAttr", json!([chain, attr]), false)
                        .await?;
                    check_page_result(res, "value")
                }
                .await,
            ),
            _ => None,
        }
    }

    #[inline(never)]
    async fn dispatch_nav_wait_op(
        &self,
        op: &str,
        params: &Value,
        target_id_opt: Option<&str>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Value, BrowserError> {
        match op {
            "newPage" => {
                let target_id = self.open_new_tab_with_owner(TabOwner::Human).await?;
                Ok(json!({"targetId": target_id}))
            }
            "bringToFront" => {
                let tab = self.resolve_tab(target_id_opt)?;
                *self.active_target.lock() = tab.target_id.clone();
                *self.last_frame.lock() = None;
                self.activate_managed_tab(&tab).await;
                if self.screencast_subs.load(Ordering::Acquire) > 0 {
                    let _ = self.start_screencast_on_active().await;
                }
                self.broadcast_state();
                Ok(Value::Null)
            }
            "closePage" => {
                let tab = self.resolve_tab(target_id_opt)?;
                self.close_tab(&tab.target_id).await?;
                Ok(Value::Null)
            }
            "goto" => {
                let raw_url = params.get("url").and_then(Value::as_str).ok_or_else(|| {
                    BrowserError::InvalidArgument("goto requires a url string".into())
                })?;
                let guard = self.url_guard.read().clone();
                let checked = guard.check_async(raw_url).await?;
                let tab = self.resolve_tab(target_id_opt)?;
                self.emit_action_hint(
                    CursorState::Browsing,
                    format!("Navigating to {}", truncate_chars(&checked, 64)),
                    None,
                );
                self.navigate_and_wait(
                    &tab,
                    "Page.navigate",
                    json!({"url": checked}),
                    params.get("options"),
                    cancel,
                    deadline,
                )
                .await?;
                let (url, title) = self.refresh_tab_meta(&tab.target_id).await;
                // 导航后检查重定向落点是否触碰安全守卫（含 DNS 元数据校验）
                if !url.is_empty() {
                    let guard = self.url_guard.read().clone();
                    guard.check_async(&url).await?;
                }

                Ok(json!({"url": url, "title": title}))
            }
            "reload" => {
                let tab = self.resolve_tab(target_id_opt)?;
                self.emit_action_hint(CursorState::Browsing, "Reloading page", None);
                self.navigate_and_wait(
                    &tab,
                    "Page.reload",
                    json!({}),
                    params.get("options"),
                    cancel,
                    deadline,
                )
                .await?;
                let (url, title) = self.refresh_tab_meta(&tab.target_id).await;
                Ok(json!({"url": url, "title": title}))
            }
            "goBack" | "goForward" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let action = if op == "goBack" { "back" } else { "forward" };
                self.emit_action_hint(
                    CursorState::Browsing,
                    if op == "goBack" {
                        "Going back"
                    } else {
                        "Going forward"
                    },
                    None,
                );
                self.navigate_history(&tab, action).await?;
                let (url, title) = self.refresh_tab_meta(&tab.target_id).await;
                Ok(json!({"url": url, "title": title}))
            }
            "waitForLoadState" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let state = params
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("load");
                if !matches!(state, "load" | "domcontentloaded" | "networkidle") {
                    return Err(BrowserError::InvalidArgument(format!(
                        "unsupported load state `{state}`; expected \"load\", \"domcontentloaded\", or \"networkidle\""
                    )));
                }
                let timeout_ms = params
                    .pointer("/options/timeout")
                    .and_then(Value::as_u64)
                    .unwrap_or(15_000)
                    .min(remaining_ms(deadline)?);
                let op_deadline =
                    (tokio::time::Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
                let mut idle_since: Option<tokio::time::Instant> = None;
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= op_deadline {
                        return Err(BrowserError::Timeout(format!(
                            "waitForLoadState(\"{state}\") timed out"
                        )));
                    }
                    let rem = op_deadline.saturating_duration_since(now);
                    let probe_timeout = rem.min(Duration::from_secs(3));
                    let eval_fut = self.cdp.call_session_timeout(
                        &tab.cdp_session_id,
                        "Runtime.evaluate",
                        json!({"expression": "document.readyState", "returnByValue": true}),
                        probe_timeout,
                    );
                    let ready = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep_until(op_deadline) => {
                            return Err(BrowserError::Timeout(format!(
                                "waitForLoadState(\"{state}\") timed out"
                            )));
                        }
                        res = eval_fut => res.ok().and_then(|v| {
                            v.pointer("/result/value")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        }),
                    };
                    let satisfied = match state {
                        "domcontentloaded" => {
                            matches!(ready.as_deref(), Some("interactive" | "complete"))
                        }
                        "load" => ready.as_deref() == Some("complete"),
                        "networkidle" => {
                            let is_complete = ready.as_deref() == Some("complete");
                            let active_reqs = self.active_inflight_count(&tab.cdp_session_id);
                            if is_complete && active_reqs == 0 {
                                let since =
                                    *idle_since.get_or_insert_with(tokio::time::Instant::now);
                                since.elapsed() >= Duration::from_millis(NETWORK_IDLE_QUIET_MS)
                            } else {
                                idle_since = None;
                                false
                            }
                        }
                        _ => false,
                    };
                    if satisfied {
                        return Ok(json!({"state": state, "readyState": ready}));
                    }
                    let sleep_rem =
                        op_deadline.saturating_duration_since(tokio::time::Instant::now());
                    if sleep_rem.is_zero() {
                        return Err(BrowserError::Timeout(format!(
                            "waitForLoadState(\"{state}\") timed out"
                        )));
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(80).min(sleep_rem)) => {}
                    }
                }
            }
            "waitForDomSettle" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let opts = params.get("options").cloned().unwrap_or(json!({}));
                self.call_page_agent_wait(
                    &tab.target_id,
                    "waitForDomSettle",
                    opts,
                    None,
                    cancel,
                    deadline,
                )
                .await
            }
            "waitForSelector" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let opts = params.get("options").cloned().unwrap_or(json!({}));
                let res = self
                    .call_page_agent_wait(
                        &tab.target_id,
                        "waitForSelector",
                        opts,
                        Some(chain),
                        cancel,
                        deadline,
                    )
                    .await?;
                if res.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(res.get("match").cloned().unwrap_or(Value::Null))
                } else {
                    Err(BrowserError::Page {
                        code: res
                            .get("code")
                            .and_then(Value::as_str)
                            .unwrap_or("E_TIMEOUT")
                            .to_owned(),
                        message: res
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("waitForSelector failed")
                            .to_owned(),
                    })
                }
            }
            "waitForURL" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let pattern = params.get("pattern").cloned().unwrap_or(Value::Null);
                let timeout_ms = params
                    .pointer("/options/timeout")
                    .and_then(Value::as_u64)
                    .unwrap_or(10_000)
                    .min(remaining_ms(deadline)?);
                let op_deadline =
                    (tokio::time::Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
                let mut last_url = String::new();
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= op_deadline {
                        return Err(BrowserError::Timeout(format!(
                            "waitForURL timed out (current: {last_url})"
                        )));
                    }
                    let rem = op_deadline.saturating_duration_since(now);
                    let probe_timeout = rem.min(Duration::from_secs(3));
                    let meta_fut =
                        self.refresh_tab_meta_timeout(&tab.target_id, Some(probe_timeout));
                    let (url, _) = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep_until(op_deadline) => {
                            return Err(BrowserError::Timeout(format!(
                                "waitForURL timed out (current: {last_url})"
                            )));
                        }
                        meta = meta_fut => meta,
                    };
                    let matched = self
                        .call_page_agent_timeout(
                            &tab.target_id,
                            "testUrlPattern",
                            json!([url, pattern]),
                            false,
                            Some(
                                op_deadline.saturating_duration_since(tokio::time::Instant::now()),
                            ),
                        )
                        .await?;
                    if matched.as_bool() == Some(true) {
                        return Ok(Value::String(url));
                    }
                    last_url = url;
                    let sleep_rem =
                        op_deadline.saturating_duration_since(tokio::time::Instant::now());
                    if sleep_rem.is_zero() {
                        return Err(BrowserError::Timeout(format!(
                            "waitForURL timed out (current: {last_url})"
                        )));
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(100).min(sleep_rem)) => {}
                    }
                }
            }
            "waitForTimeout" => {
                let ms = params
                    .get("ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(30_000);
                let wait_until = tokio::time::Instant::now() + Duration::from_millis(ms);
                if wait_until > deadline {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep_until(deadline) => Err(BrowserError::Timeout(
                            "waitForTimeout exceeded script deadline".into(),
                        )),
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep_until(wait_until) => Ok(Value::Null),
                    }
                }
            }
            "setViewportSize" => {
                let width = params
                    .get("width")
                    .and_then(Value::as_u64)
                    .unwrap_or(1280)
                    .clamp(320, 3840) as u32;
                let height = params
                    .get("height")
                    .and_then(Value::as_u64)
                    .unwrap_or(800)
                    .clamp(240, 2160) as u32;
                self.apply_viewport(width, height, false).await?;
                Ok(json!({"width": width, "height": height}))
            }
            "waitForEvent" => {
                let kind = params
                    .get("event")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let timeout_ms = params
                    .pointer("/options/timeout")
                    .and_then(Value::as_u64)
                    .unwrap_or(15_000)
                    .min(remaining_ms(deadline)?);
                self.wait_for_script_event(kind, timeout_ms, cancel, deadline)
                    .await
            }
            "handleScriptDialog" => {
                let id = params.get("id").and_then(Value::as_str);
                let accept = params
                    .get("accept")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let prompt_text = params.get("promptText").and_then(Value::as_str);
                let handled = self.respond_dialog(id, accept, prompt_text).await?;
                Ok(json!({"handled": handled}))
            }
            other => Err(BrowserError::InvalidArgument(format!(
                "unsupported browser operation `{other}`"
            ))),
        }
    }

    #[inline(never)]
    async fn dispatch_dom_input_op(
        &self,
        op: &str,
        params: &Value,
        target_id_opt: Option<&str>,
        upload_guard: &UploadGuard,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Value, BrowserError> {
        match op {
            "click" | "dblclick" | "hover" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, op != "hover", true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                let label = target_label(&target);
                let (cursor_state, intent) = match op {
                    "hover" => (CursorState::Browsing, format!("Hovering {label}")),
                    "dblclick" => (CursorState::Clicking, format!("Double-clicking {label}")),
                    _ => (CursorState::Clicking, format!("Clicking {label}")),
                };
                self.emit_action_hint(cursor_state, intent, Some(rect));
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                if op == "click" {
                    self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                } else if op == "dblclick" {
                    self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                    self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 2).await?;
                }
                let _ = self
                    .call_page_agent_wait(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!({"quietMs": 60, "timeoutMs": 300}),
                        None,
                        cancel,
                        deadline,
                    )
                    .await;
                self.refresh_tab_meta(&tab.target_id).await;
                Ok(Value::Null)
            }
            "fill" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let value = params
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                let ref_id = target
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let label = target_label(&target);
                self.emit_action_hint(CursorState::Typing, format!("Filling {label}"), Some(rect));

                // 双轨交互：优先 CDP 点击聚焦 + 全选清空 + Input.insertText
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                self.cdp_select_all_and_delete(&tab.cdp_session_id).await?;
                if !value.is_empty() {
                    self.cdp
                        .call_session(
                            &tab.cdp_session_id,
                            "Input.insertText",
                            json!({"text": value}),
                        )
                        .await?;
                }
                // 回读校验：若受控组件未接收 CDP 输入则回退原生 DOM setter
                let check = self
                    .call_page_agent(&tab.target_id, "readValue", json!([ref_id]), false)
                    .await
                    .ok();
                let current = check
                    .as_ref()
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str);
                if current != Some(value) && current != Some("[REDACTED]") {
                    let _ = self
                        .call_page_agent(
                            &tab.target_id,
                            "setValueFallback",
                            json!([ref_id, value]),
                            false,
                        )
                        .await;
                }
                let _ = self
                    .call_page_agent_wait(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!({"quietMs": 60, "timeoutMs": 300}),
                        None,
                        cancel,
                        deadline,
                    )
                    .await;
                Ok(Value::Null)
            }
            "type" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                let label = target_label(&target);
                self.emit_action_hint(
                    CursorState::Typing,
                    format!("Typing into {label}"),
                    Some(rect),
                );
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                self.cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Input.insertText",
                        json!({"text": text}),
                    )
                    .await?;
                Ok(Value::Null)
            }
            "press" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let key = params
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                self.emit_action_hint(CursorState::Typing, format!("Pressing {key}"), Some(rect));
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                self.cdp_press_key(&tab.cdp_session_id, key).await?;
                let _ = self
                    .call_page_agent_wait(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!({"quietMs": 60, "timeoutMs": 300}),
                        None,
                        cancel,
                        deadline,
                    )
                    .await;
                Ok(Value::Null)
            }
            "selectOption" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let values = params.get("values").cloned().unwrap_or(json!([]));
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, false, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (_, _, rect) = target_center_and_rect(&target);
                let ref_id = target
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let label = target_label(&target);
                self.emit_action_hint(
                    CursorState::Clicking,
                    format!("Selecting option in {label}"),
                    Some(rect),
                );
                let res = self
                    .call_page_agent(
                        &tab.target_id,
                        "selectOption",
                        json!([ref_id, values]),
                        false,
                    )
                    .await?;
                check_page_result(res, "selected")
            }
            "check" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let want_checked = params
                    .get("checked")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let currently_checked = target
                    .get("checked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if currently_checked != want_checked {
                    let (cx, cy, rect) = target_center_and_rect(&target);
                    let label = target_label(&target);
                    self.emit_action_hint(
                        CursorState::Clicking,
                        format!(
                            "{} {label}",
                            if want_checked {
                                "Checking"
                            } else {
                                "Unchecking"
                            }
                        ),
                        Some(rect),
                    );
                    self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                    self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                }
                Ok(Value::Null)
            }
            "scrollIntoView" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
                let (_, _, rect) = target_center_and_rect(&target);
                self.emit_action_hint(
                    CursorState::Scrolling,
                    "Scrolling element into view",
                    Some(rect),
                );
                Ok(Value::Null)
            }
            "setInputFiles" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let raw_items = params
                    .get("files")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut raw_paths: Vec<String> = Vec::new();
                let mut virtual_items = Vec::new();
                for item in raw_items {
                    if let Some(s) = item.as_str() {
                        raw_paths.push(s.to_owned());
                    } else if item.is_object() {
                        virtual_items.push(item);
                    }
                }
                let all_paths = upload_guard.validate(&raw_paths)?;
                let files = virtual_upload_files(&virtual_items)?;
                let uploaded = all_paths.len() + files.len();
                let browser_paths: Vec<String> = all_paths
                    .iter()
                    .map(|p| {
                        if self.is_windows_host {
                            wsl_to_windows_path(p)
                                .unwrap_or_else(|| p.to_string_lossy().into_owned())
                        } else {
                            p.to_string_lossy().into_owned()
                        }
                    })
                    .collect();

                // 现代网站常见隐藏 `<input type="file">`，仅校验非 disabled，不要求视觉可见或命中检测。
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, false, true, false, false),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (_, _, rect) = target_center_and_rect(&target);
                let ref_id = target
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.emit_action_hint(CursorState::Clicking, "Uploading file(s)", Some(rect));

                let mut args = json!([ref_id]);
                let frame = self
                    .route_agent_args(&tab.target_id, "readValue", &mut args)
                    .await?;
                let expression = if !files.is_empty() && !browser_paths.is_empty() {
                    "Object.assign(document.createElement('input'), {type:'file', multiple:true})"
                        .to_owned()
                } else {
                    format!("globalThis.__mocPageAgent.elementForRef({})", args[0])
                };
                let remote = self
                    .cdp
                    .call_session(
                        &frame.sid,
                        "Runtime.evaluate",
                        json!({
                            "expression": expression,
                            "contextId": frame.context_id, "returnByValue": false,
                        }),
                    )
                    .await?;
                let object_id = remote
                    .pointer("/result/objectId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Page {
                        code: "E_NOT_FOUND".into(),
                        message: "File input is detached".into(),
                    })?;
                let upload = self
                    .set_input_files(&frame.sid, object_id, &args[0], &browser_paths, files)
                    .await;
                let _ = self
                    .cdp
                    .call_session(
                        &frame.sid,
                        "Runtime.releaseObject",
                        json!({"objectId": object_id}),
                    )
                    .await;
                upload?;
                Ok(json!({"uploaded": uploaded}))
            }
            "handleScriptFileChooser" => {
                let id = params.get("chooserId").and_then(Value::as_str);
                let raw_files: Vec<String> = params
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let count = self
                    .respond_file_chooser(id, &raw_files, upload_guard)
                    .await?;
                Ok(json!({"uploaded": count}))
            }
            "pressSequentially" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let delay_ms = params
                    .pointer("/options/delay")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .min(200);
                let target = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                let label = target_label(&target);
                self.emit_action_hint(
                    CursorState::Typing,
                    format!("Typing into {label}"),
                    Some(rect),
                );
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                for ch in text.chars() {
                    if cancel.is_cancelled() {
                        return Err(BrowserError::Cancelled);
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(BrowserError::Timeout("pressSequentially timed out".into()));
                    }
                    let s = ch.to_string();
                    self.cdp
                        .call_session(&tab.cdp_session_id, "Input.insertText", json!({"text": s}))
                        .await?;
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
                Ok(Value::Null)
            }
            "focus" | "blur" | "selectText" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let method = match op {
                    "focus" => "focusElement",
                    "blur" => "blurElement",
                    _ => "selectElementText",
                };
                let res = self
                    .call_page_agent(&tab.target_id, method, json!([chain]), false)
                    .await?;
                check_page_result(res, "ok")
            }
            "dispatchEvent" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let event_type = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let event_init = params.get("eventInit").cloned().unwrap_or(json!({}));
                let res = self
                    .call_page_agent(
                        &tab.target_id,
                        "dispatchDomEvent",
                        json!([chain, event_type, event_init]),
                        false,
                    )
                    .await?;
                check_page_result(res, "ok")
            }
            "dragTo" | "dragAndDrop" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let src_chain = params
                    .get("sourceChain")
                    .or_else(|| params.get("chain"))
                    .cloned()
                    .unwrap_or(json!([]));
                let dst_chain = params.get("targetChain").cloned().unwrap_or(json!([]));
                let src = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        src_chain,
                        ActionabilityOptions::from_params(params, true, true, true, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let dst = self
                    .resolve_actionable_target(
                        &tab.target_id,
                        dst_chain,
                        ActionabilityOptions::from_params(params, true, true, false, true),
                        cancel,
                        deadline,
                    )
                    .await?;
                let (sx, sy, srect) = target_center_and_rect(&src);
                let (dx, dy, drect) = target_center_and_rect(&dst);
                let src_label = target_label(&src);
                let dst_label = target_label(&dst);
                self.emit_action_hint(
                    CursorState::Clicking,
                    format!("Dragging {src_label} to {dst_label}"),
                    Some(srect),
                );
                self.cdp_mouse_move(&tab.cdp_session_id, sx, sy).await?;
                self.cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Input.dispatchMouseEvent",
                        json!({"type": "mousePressed", "x": sx, "y": sy, "button": "left", "buttons": 1, "clickCount": 1}),
                    )
                    .await?;
                // 分步平滑拖曳，触发浏览器的 dragstart / mousemove / drop 事件序列
                let steps = 8usize;
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let mx = sx + (dx - sx) * t;
                    let my = sy + (dy - sy) * t;
                    self.cdp
                        .call_session(
                            &tab.cdp_session_id,
                            "Input.dispatchMouseEvent",
                            json!({"type": "mouseMoved", "x": mx, "y": my, "button": "left", "buttons": 1}),
                        )
                        .await?;
                    tokio::time::sleep(Duration::from_millis(16)).await;
                }
                self.emit_action_hint(
                    CursorState::Clicking,
                    format!("Dropping onto {dst_label}"),
                    Some(drect),
                );
                self.cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Input.dispatchMouseEvent",
                        json!({"type": "mouseReleased", "x": dx, "y": dy, "button": "left", "buttons": 0, "clickCount": 1}),
                    )
                    .await?;
                Ok(Value::Null)
            }
            other => Err(BrowserError::InvalidArgument(format!(
                "unsupported browser operation `{other}`"
            ))),
        }
    }

    #[inline(never)]
    async fn dispatch_device_eval_op(
        &self,
        op: &str,
        params: &Value,
        target_id_opt: Option<&str>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        screenshots: &mut Vec<CapturedScreenshot>,
    ) -> Result<Value, BrowserError> {
        match op {
            "mouse" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let action = params
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (last_x, last_y) = *self.last_mouse_pos.lock();
                let x = params.get("x").and_then(Value::as_f64).unwrap_or(last_x);
                let y = params.get("y").and_then(Value::as_f64).unwrap_or(last_y);
                match action {
                    "move" => {
                        self.emit_action_hint(
                            CursorState::Browsing,
                            "Moving pointer",
                            Some((x, y, 0.0, 0.0)),
                        );
                        self.cdp_mouse_move(&tab.cdp_session_id, x, y).await?;
                    }
                    "click" => {
                        self.emit_action_hint(
                            CursorState::Clicking,
                            format!("Clicking ({x:.0}, {y:.0})"),
                            Some((x, y, 0.0, 0.0)),
                        );
                        self.cdp_mouse_move(&tab.cdp_session_id, x, y).await?;
                        self.cdp_mouse_click(&tab.cdp_session_id, x, y, 1).await?;
                    }
                    "dblclick" => {
                        self.emit_action_hint(
                            CursorState::Clicking,
                            format!("Double-clicking ({x:.0}, {y:.0})"),
                            Some((x, y, 0.0, 0.0)),
                        );
                        self.cdp_mouse_move(&tab.cdp_session_id, x, y).await?;
                        self.cdp_mouse_click(&tab.cdp_session_id, x, y, 1).await?;
                        self.cdp_mouse_click(&tab.cdp_session_id, x, y, 2).await?;
                    }
                    "down" => {
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchMouseEvent",
                                json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1}),
                            )
                            .await?;
                    }
                    "up" => {
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchMouseEvent",
                                json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1}),
                            )
                            .await?;
                    }
                    "wheel" => {
                        let dx = params.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0);
                        let dy = params.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0);
                        let dir = if dy.abs() >= dx.abs() {
                            if dy >= 0.0 {
                                ScrollDirection::Down
                            } else {
                                ScrollDirection::Up
                            }
                        } else if dx >= 0.0 {
                            ScrollDirection::Right
                        } else {
                            ScrollDirection::Left
                        };
                        let label = match dir {
                            ScrollDirection::Up => "Scrolling up",
                            ScrollDirection::Down => "Scrolling down",
                            ScrollDirection::Left => "Scrolling left",
                            ScrollDirection::Right => "Scrolling right",
                        };
                        self.emit_action_hint_ex(CursorState::Scrolling, label, None, Some(dir));
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchMouseEvent",
                                json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy}),
                            )
                            .await?;
                    }
                    other => {
                        return Err(BrowserError::InvalidArgument(format!(
                            "unknown mouse action `{other}`"
                        )));
                    }
                }
                Ok(Value::Null)
            }
            "keyboard" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let action = params
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match action {
                    "press" => {
                        let key = params
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.emit_action_hint(CursorState::Typing, format!("Pressing {key}"), None);
                        self.cdp_press_key(&tab.cdp_session_id, key).await?;
                    }
                    "type" | "insertText" => {
                        let text = params
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.emit_action_hint(CursorState::Typing, "Typing text", None);
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.insertText",
                                json!({"text": text}),
                            )
                            .await?;
                    }
                    "down" => {
                        let key = params
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchKeyEvent",
                                json!({"type": "keyDown", "key": key}),
                            )
                            .await?;
                    }
                    "up" => {
                        let key = params
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchKeyEvent",
                                json!({"type": "keyUp", "key": key}),
                            )
                            .await?;
                    }
                    other => {
                        return Err(BrowserError::InvalidArgument(format!(
                            "unknown keyboard action `{other}`"
                        )));
                    }
                }
                Ok(Value::Null)
            }
            "screenshot" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let clip = if let Some(chain) = params.get("chain") {
                    let target = self
                        .resolve_locator_target(&tab.target_id, chain.clone())
                        .await?;
                    let r = target.get("rect");
                    r.map(|rect| {
                        (
                            rect.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                            rect.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                            rect.get("width").and_then(Value::as_f64).unwrap_or(100.0),
                            rect.get("height").and_then(Value::as_f64).unwrap_or(100.0),
                        )
                    })
                } else {
                    None
                };
                let full_page = params
                    .pointer("/options/fullPage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let shot = self
                    .screenshot(Some(&tab.target_id), clip, full_page)
                    .await?;
                let meta = json!({
                    "width": shot.width,
                    "height": shot.height,
                    "bytes": shot.png_bytes.len(),
                    "index": screenshots.len(),
                });
                screenshots.push(shot);
                Ok(meta)
            }
            "evaluate" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let expression = params
                    .get("expression")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined");
                let is_fn = params
                    .get("isFunction")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let has_arg = params
                    .get("hasArg")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let eval_expr = if is_fn {
                    if has_arg {
                        let arg_str =
                            serde_json::to_string(params.get("arg").unwrap_or(&Value::Null))
                                .unwrap_or_else(|_| "null".into());
                        format!("({expression})({arg_str})")
                    } else {
                        format!("({expression})()")
                    }
                } else {
                    expression.to_owned()
                };
                let rem_ms = remaining_ms(deadline)?;
                // 同步 JS 通过 CDP `timeout` 限制期限；异步 Promise 与取消通过显式取消边界在浏览器端收尾。
                let eval_fut = self.cdp.call_session_timeout(
                    &tab.cdp_session_id,
                    "Runtime.evaluate",
                    json!({
                        "expression": eval_expr,
                        "returnByValue": true,
                        "awaitPromise": true,
                        "timeout": rem_ms,
                    }),
                    Duration::from_millis(rem_ms.saturating_add(1500)),
                );
                let resp = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.abort_in_flight_evaluate(&tab).await;
                        return Err(BrowserError::Cancelled);
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        self.abort_in_flight_evaluate(&tab).await;
                        return Err(BrowserError::Timeout(
                            "page.evaluate timed out; browser execution was terminated and the tab was reset to about:blank".into(),
                        ));
                    }
                    res = eval_fut => match res {
                        Ok(val) => val,
                        Err(BrowserError::Timeout(_)) => {
                            self.abort_in_flight_evaluate(&tab).await;
                            return Err(BrowserError::Timeout(
                                "page.evaluate timed out; browser execution was terminated and the tab was reset to about:blank".into(),
                            ));
                        }
                        Err(err) => return Err(err),
                    }
                };
                if let Some(exc) = resp.get("exceptionDetails") {
                    let msg = exc
                        .pointer("/exception/description")
                        .or_else(|| exc.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("page.evaluate threw an exception");
                    if msg.contains("Execution was terminated") {
                        self.abort_in_flight_evaluate(&tab).await;
                        return Err(BrowserError::Timeout(
                            "page.evaluate execution timed out and was terminated in browser"
                                .into(),
                        ));
                    }
                    return Err(BrowserError::Page {
                        code: "E_EVAL".into(),
                        message: msg.to_owned(),
                    });
                }
                Ok(resp
                    .pointer("/result/value")
                    .cloned()
                    .unwrap_or(Value::Null))
            }
            other => Err(BrowserError::InvalidArgument(format!(
                "unsupported browser operation `{other}`"
            ))),
        }
    }

    fn active_inflight_count(&self, cdp_session_id: &str) -> usize {
        let mut all = self.inflight_requests.lock();
        let Some(map) = all.get_mut(cdp_session_id) else {
            return 0;
        };
        let now = tokio::time::Instant::now();
        let cutoff = Duration::from_secs(STALE_INFLIGHT_SECS);
        map.retain(|_, info| now.saturating_duration_since(info.started) < cutoff);
        map.len()
    }

    /// 终止当前 JS 执行并停止加载，保留页面现场；已安排的异步副作用不保证可撤销。
    async fn abort_in_flight_evaluate(&self, tab: &TabState) {
        let short = Duration::from_millis(1500);
        let _ = self
            .cdp
            .call_session_timeout(
                &tab.cdp_session_id,
                "Runtime.terminateExecution",
                json!({}),
                short,
            )
            .await;
        let _ = self
            .cdp
            .call_session_timeout(&tab.cdp_session_id, "Page.stopLoading", json!({}), short)
            .await;
    }

    /// 调用可取消的异步 `page_agent.js` 等待操作，并在取消/超时时清理浏览器内定时器与观察器。
    async fn call_page_agent_wait(
        &self,
        target_id: &str,
        method: &str,
        mut opts: Value,
        chain: Option<Value>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Value, BrowserError> {
        let rem_ms = remaining_ms(deadline)?;
        let wait_id = format!("w{}", self.next_wait_id.fetch_add(1, Ordering::Relaxed));
        if !opts.is_object() {
            opts = json!({});
        }
        let mut effective_wait_ms = rem_ms;
        if let Some(obj) = opts.as_object_mut() {
            obj.insert("waitId".into(), Value::String(wait_id.clone()));
            let timeout_key = if method == "waitForDomSettle" {
                "timeoutMs"
            } else {
                "timeout"
            };
            let requested = obj.get(timeout_key).and_then(Value::as_u64).unwrap_or(
                if method == "waitForDomSettle" {
                    3000
                } else {
                    10_000
                },
            );
            effective_wait_ms = requested.min(rem_ms);
            obj.insert(timeout_key.into(), json!(effective_wait_ms));
        }
        let original_args = match chain {
            Some(c) => json!([c, opts]),
            None => json!([opts]),
        };
        let wait_deadline =
            (tokio::time::Instant::now() + Duration::from_millis(effective_wait_ms)).min(deadline);
        loop {
            let mut args = original_args.clone();
            let routed = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(wait_deadline) => return Err(BrowserError::Timeout(format!("{method} timed out resolving frame"))),
                result = self.route_agent_args(target_id, method, &mut args) => result,
            };
            let error = match routed {
                Ok(frame) => {
                    let remaining =
                        wait_deadline.saturating_duration_since(tokio::time::Instant::now());
                    let timeout_key = if method == "waitForDomSettle" {
                        "timeoutMs"
                    } else {
                        "timeout"
                    };
                    if let Some(options) = args
                        .as_array_mut()
                        .and_then(|args| args.last_mut())
                        .and_then(Value::as_object_mut)
                    {
                        options.insert(
                            timeout_key.into(),
                            json!(remaining.as_millis().max(1) as u64),
                        );
                    }
                    let call_fut = self.call_agent_on_context(
                        &frame.sid,
                        frame.context_id,
                        method,
                        args,
                        true,
                        Some(remaining + Duration::from_millis(200)),
                    );
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep_until(wait_deadline + Duration::from_millis(200)) => Err(BrowserError::Timeout(format!("{method} timed out"))),
                        result = call_fut => result,
                    };
                    match result {
                        Ok(mut value) => {
                            frames::translate_result(&mut value, &frame);
                            return Ok(value);
                        }
                        Err(error) => {
                            self.cancel_agent_context_wait(&frame, &wait_id).await;
                            error
                        }
                    }
                }
                Err(error) => error,
            };
            if !frames::is_frame_transition(&error) {
                return Err(error);
            }
            // 文档切换会销毁 Isolated World；仅重新定位/等待，绝不重发实际点击或输入。
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(wait_deadline) => return Err(BrowserError::Timeout(format!("{method} timed out resolving frame"))),
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    async fn cancel_agent_context_wait(&self, frame: &frames::FrameContext, wait_id: &str) {
        let _ = self
            .call_agent_on_context(
                &frame.sid,
                frame.context_id,
                "cancelWait",
                json!([wait_id]),
                false,
                Some(Duration::from_millis(1500)),
            )
            .await;
    }

    async fn resolve_actionable_target(
        &self,
        target_id: &str,
        chain: Value,
        opts: ActionabilityOptions,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<Value, BrowserError> {
        let agent_opts = json!({
            "scroll": opts.scroll,
            "checkVisible": opts.check_visible,
            "checkEnabled": opts.check_enabled,
            "checkHitTarget": opts.check_hit_target,
            "force": opts.force,
            "timeout": opts.timeout_ms,
        });
        let res = self
            .call_page_agent_wait(
                target_id,
                "resolveActionable",
                agent_opts,
                Some(chain),
                cancel,
                deadline,
            )
            .await?;
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(res.get("target").cloned().unwrap_or(Value::Null))
        } else {
            Err(BrowserError::Page {
                code: res
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("E_NOT_FOUND")
                    .to_owned(),
                message: res
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("locator resolution failed")
                    .to_owned(),
            })
        }
    }

    async fn resolve_locator_target(
        &self,
        target_id: &str,
        chain: Value,
    ) -> Result<Value, BrowserError> {
        let res = self
            .call_page_agent(
                target_id,
                "resolveTarget",
                json!([chain, {
                    "scroll": true,
                    "checkVisible": false,
                    "checkEnabled": false,
                    "checkHitTarget": false,
                }]),
                false,
            )
            .await?;
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(res.get("target").cloned().unwrap_or(Value::Null))
        } else {
            Err(BrowserError::Page {
                code: res
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("E_NOT_FOUND")
                    .to_owned(),
                message: res
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("locator resolution failed")
                    .to_owned(),
            })
        }
    }

    async fn navigate_and_wait(
        &self,
        tab: &TabState,
        method: &str,
        params: Value,
        options: Option<&Value>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<(), BrowserError> {
        let state = options
            .and_then(|opts| opts.get("waitUntil"))
            .and_then(Value::as_str)
            .unwrap_or("load");
        if !matches!(
            state,
            "commit" | "domcontentloaded" | "load" | "networkidle"
        ) {
            return Err(BrowserError::InvalidArgument(format!(
                "unsupported waitUntil: {state}"
            )));
        }
        let timeout = options
            .and_then(|opts| opts.get("timeout"))
            .and_then(Value::as_u64)
            .unwrap_or(20_000);
        let navigation_deadline =
            (tokio::time::Instant::now() + Duration::from_millis(timeout)).min(deadline);
        let operation = async {
            let response = self
                .cdp
                .call_session(&tab.cdp_session_id, method, params)
                .await?;
            if let Some(error) = response
                .get("errorText")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Err(BrowserError::Page {
                    code: "E_NAV_FAILED".into(),
                    message: error.into(),
                });
            }
            self.wait_load_event(
                &tab.cdp_session_id,
                remaining_ms(navigation_deadline)?,
                cancel,
                state,
            )
            .await
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(BrowserError::Cancelled),
            _ = tokio::time::sleep_until(navigation_deadline) => Err(BrowserError::Timeout(format!("navigation timed out waiting for {state}"))),
            result = operation => result,
        };
        if result.is_err() {
            let _ = self
                .cdp
                .call_session_timeout(
                    &tab.cdp_session_id,
                    "Page.stopLoading",
                    json!({}),
                    Duration::from_secs(2),
                )
                .await;
        }
        result
    }

    async fn wait_load_event(
        &self,
        cdp_session_id: &str,
        timeout_ms: u64,
        cancel: &CancellationToken,
        state: &str,
    ) -> Result<(), BrowserError> {
        if !matches!(
            state,
            "commit" | "domcontentloaded" | "load" | "networkidle"
        ) {
            return Err(BrowserError::InvalidArgument(format!(
                "unsupported waitUntil: {state}"
            )));
        }
        if state == "commit" {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let mut idle_since = None;
        loop {
            let ready = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => return Err(BrowserError::Timeout(format!("navigation timed out waiting for {state}"))),
                result = self.cdp.call_session(cdp_session_id, "Runtime.evaluate",
                    json!({"expression": "document.readyState", "returnByValue": true})) => result?,
            };
            let ready = ready.pointer("/result/value").and_then(Value::as_str);
            let loaded = ready == Some("complete")
                || state == "domcontentloaded" && ready == Some("interactive");
            if loaded {
                if state != "networkidle" {
                    return Ok(());
                }
                if self.active_inflight_count(cdp_session_id) == 0 {
                    let since = idle_since.get_or_insert_with(tokio::time::Instant::now);
                    if since.elapsed() >= Duration::from_millis(NETWORK_IDLE_QUIET_MS) {
                        return Ok(());
                    }
                } else {
                    idle_since = None;
                }
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => return Err(BrowserError::Timeout(format!("navigation timed out waiting for {state}"))),
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    async fn cdp_mouse_move(&self, sid: &str, x: f64, y: f64) -> Result<(), BrowserError> {
        *self.last_mouse_pos.lock() = (x, y);
        self.cdp
            .call_session(
                sid,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0}),
            )
            .await?;
        Ok(())
    }

    async fn cdp_mouse_click(
        &self,
        sid: &str,
        x: f64,
        y: f64,
        click_count: i64,
    ) -> Result<(), BrowserError> {
        self.cdp
            .call_session(
                sid,
                "Input.dispatchMouseEvent",
                json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": click_count}),
            )
            .await?;
        self.cdp
            .call_session(
                sid,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": click_count}),
            )
            .await?;
        Ok(())
    }

    async fn cdp_select_all_and_delete(&self, sid: &str) -> Result<(), BrowserError> {
        #[cfg(target_os = "macos")]
        let modifier = 4i64; // Meta (Cmd)
        #[cfg(not(target_os = "macos"))]
        let modifier = 2i64; // Control

        let _ = self
            .cdp
            .call_session(
                sid,
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyDown",
                    "key": "a",
                    "code": "KeyA",
                    "windowsVirtualKeyCode": 65,
                    "modifiers": modifier,
                    "commands": ["selectAll"],
                }),
            )
            .await;
        let _ = self
            .cdp
            .call_session(
                sid,
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": "a",
                    "code": "KeyA",
                    "windowsVirtualKeyCode": 65,
                    "modifiers": modifier,
                }),
            )
            .await;
        self.cdp_press_key(sid, "Backspace").await
    }

    async fn close_tab(&self, target_id: &str) -> Result<(), BrowserError> {
        let removed = {
            let mut tabs = self.tabs.lock();
            let removed = tabs
                .iter()
                .position(|t| t.target_id == target_id)
                .map(|idx| tabs.remove(idx));
            if removed.is_some() {
                // 严格遵循 tabs -> active_target 锁序，且仅在关闭的是当前活动页签时切换焦点。
                let mut active = self.active_target.lock();
                if *active == target_id {
                    *active = tabs
                        .first()
                        .map(|t| t.target_id.clone())
                        .unwrap_or_default();
                }
            }
            removed
        };
        if let Some(tab) = removed {
            self.inflight_requests.lock().remove(&tab.cdp_session_id);
            self.last_snapshots.lock().remove(&tab.target_id);
            let _ = self
                .cdp
                .call("Target.closeTarget", json!({"targetId": tab.target_id}))
                .await;
            self.broadcast_state();
            if !self.tabs.lock().is_empty() && self.screencast_subs.load(Ordering::Acquire) > 0 {
                let _ = self.start_screencast_on_active().await;
                self.push_fallback_preview_frame().await;
            }
        }
        Ok(())
    }

    /// 关闭当前会话的全部标签页与独立 `BrowserContext`（ephemeral 模式）。
    pub async fn close_all(&self) {
        if let Some(task) = self.event_task.lock().take() {
            task.abort();
        }
        let tabs: Vec<TabState> = std::mem::take(&mut *self.tabs.lock());
        self.sub_targets.lock().clear();
        self.inflight_requests.lock().clear();
        self.last_snapshots.lock().clear();
        *self.last_frame.lock() = None;
        *self.screencast_target.lock() = None;
        {
            let mut state = self.screencast_pacer.lock();
            state.pending.clear();
            state.last_ack_sent_at = None;
        }
        self.screencast_pacer_notify.notify_one();
        for tab in tabs {
            let _ = self
                .cdp
                .call("Target.closeTarget", json!({"targetId": tab.target_id}))
                .await;
        }
        if let Some(ctx_id) = &self.browser_context_id {
            let _ = self
                .cdp
                .call(
                    "Target.disposeBrowserContext",
                    json!({"browserContextId": ctx_id}),
                )
                .await;
        }
        *self.active_target.lock() = String::new();
        *self.control_mode.write() = ControlMode::Agent;
        *self.pause_reason.write() = None;
        self.control_notify.notify_waiters();
        self.broadcast_state();
    }
}

struct ActionabilityOptions {
    check_visible: bool,
    check_enabled: bool,
    check_hit_target: bool,
    scroll: bool,
    force: bool,
    timeout_ms: u64,
}

impl ActionabilityOptions {
    fn from_params(
        params: &Value,
        check_visible: bool,
        check_enabled: bool,
        check_hit_target: bool,
        scroll: bool,
    ) -> Self {
        Self {
            check_visible,
            check_enabled,
            check_hit_target,
            scroll,
            force: params
                .pointer("/options/force")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            timeout_ms: params
                .pointer("/options/timeout")
                .and_then(Value::as_u64)
                .unwrap_or(5_000),
        }
    }
}

fn remaining_ms(deadline: tokio::time::Instant) -> Result<u64, BrowserError> {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return Err(BrowserError::Timeout("browser operation timed out".into()));
    }
    Ok(deadline
        .duration_since(now)
        .as_millis()
        .clamp(1, u64::MAX as u128) as u64)
}

/// 将原始 PNG 截图等比缩放至长边 ≤1024px 并重新编码为 PNG。
pub fn encode_scaled_png(raw_png: &[u8]) -> Result<CapturedScreenshot, BrowserError> {
    let img = ImageReader::new(Cursor::new(raw_png))
        .with_guessed_format()
        .map_err(|err| BrowserError::Transport(format!("failed to read screenshot: {err}")))?
        .decode()
        .map_err(|err| BrowserError::Transport(format!("failed to decode screenshot: {err}")))?;
    let (w, h) = (img.width(), img.height());
    let longest = w.max(h);
    if longest <= MAX_SCREENSHOT_EDGE {
        return Ok(CapturedScreenshot {
            png_bytes: raw_png.to_vec(),
            width: w,
            height: h,
        });
    }
    let scale = MAX_SCREENSHOT_EDGE as f64 / longest as f64;
    let new_w = ((w as f64 * scale).round() as u32).max(1);
    let new_h = ((h as f64 * scale).round() as u32).max(1);
    let resized = img.resize_exact(new_w, new_h, image::imageops::FilterType::Triangle);
    let mut out = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|err| BrowserError::Transport(format!("failed to encode scaled PNG: {err}")))?;
    Ok(CapturedScreenshot {
        png_bytes: out,
        width: new_w,
        height: new_h,
    })
}

fn check_page_result(res: Value, field: &str) -> Result<Value, BrowserError> {
    if res.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(res.get(field).cloned().unwrap_or(Value::Null))
    } else {
        Err(BrowserError::Page {
            code: res
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("E_PAGE")
                .to_owned(),
            message: res
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("page operation failed")
                .to_owned(),
        })
    }
}

fn target_center_and_rect(target: &Value) -> (f64, f64, (f64, f64, f64, f64)) {
    let cx = target
        .pointer("/center/x")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let cy = target
        .pointer("/center/y")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let rw = target
        .pointer("/rect/width")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let rh = target
        .pointer("/rect/height")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    (cx, cy, (cx, cy, rw.max(0.0), rh.max(0.0)))
}

fn target_label(target: &Value) -> String {
    let role = target
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("element");
    let name = target
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if name.is_empty() {
        role.to_owned()
    } else {
        format!("{role} \"{}\"", truncate_chars(name, 40))
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[tokio::test]
    async fn automatic_downloads_keep_their_origin_and_stop_when_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let (io, _peer) = tokio::io::duplex(1024);
        let (rx, tx) = tokio::io::split(io);
        let cdp = CdpClient::new(crate::transport::CdpTransport::from_nul_pipe(rx, tx));
        let session = BrowserSession::new_unopened(
            "download".into(),
            cdp,
            None,
            Arc::new(RwLock::new(UrlGuard::default())),
            false,
            true,
            1280,
            800,
            broadcast::channel(16).0,
            TabSource::Direct,
        );
        // 之前的代理下载只留下 12 字节的额度；人工下载即使更大也不计入。
        for (name, size) in [
            ("agent-ca72dc18-a40b-4b2a-b9c8-f98d3325d168_a", 536870912),
            ("agent-ca72dc18-a40b-4b2a-b9c8-f98d3325d169_b", 536870900),
            ("ca72dc18_manual", 4096),
        ] {
            std::fs::File::create(dir.path().join(name))
                .unwrap()
                .set_len(size)
                .unwrap();
        }
        *session.downloads.lock() = extras::Downloads::open(dir.path().to_owned()).unwrap();
        let first = "ca72dc18-a40b-4b2a-b9c8-f98d3325d170";
        let second = "ca72dc18-a40b-4b2a-b9c8-f98d3325d171";
        let third = "ca72dc18-a40b-4b2a-b9c8-f98d3325d172";
        let start = |guid| {
            session
                .handle_download_will_begin(&json!({"guid":guid,"suggestedFilename":"report.txt"}))
        };
        {
            let _agent = session.begin_agent_operation();
            start(first);
            start(second);
        }
        start(third);
        std::fs::write(dir.path().join(first), b"report").unwrap();
        session.handle_download_progress(
            &json!({"guid": first, "state":"completed", "receivedBytes": 6}),
        );
        assert!(
            dir.path()
                .join(format!("agent-{first}_report.txt"))
                .is_file()
        );
        for guid in [second, third] {
            session.handle_download_progress(&json!({"guid":guid,"receivedBytes": 536870913}));
        }
        let downloads = session.recent_downloads();
        assert_eq!(downloads[1].state, crate::DownloadState::Blocked);
        assert_eq!(downloads[2].state, crate::DownloadState::InProgress);
        let fourth = "ca72dc18-a40b-4b2a-b9c8-f98d3325d173";
        let fifth = "ca72dc18-a40b-4b2a-b9c8-f98d3325d174";
        let _agent = session.begin_agent_operation();
        start(fourth);
        session.handle_download_progress(&json!({"guid": fourth, "totalBytes": 5}));
        start(fifth);
        session.handle_download_progress(&json!({"guid": fifth, "receivedBytes": 2}));
        let downloads = session.recent_downloads();
        assert_eq!(downloads[3].state, crate::DownloadState::InProgress);
        assert_eq!(downloads[4].state, crate::DownloadState::Blocked);
        assert!(dir.path().join("ca72dc18_manual").is_file());
    }

    #[tokio::test]
    async fn request_guard_checks_redirects_and_subresources_before_continuing() {
        use crate::transport::CdpTransport;

        tokio::time::timeout(Duration::from_secs(5), async {
            let (client_io, server_io) = tokio::io::duplex(16 * 1024);
            let (cr, cw) = tokio::io::split(client_io);
            let (sr, sw) = tokio::io::split(server_io);
            let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
            let mut server = CdpTransport::from_nul_pipe(sr, sw);
            let events = server.tx.clone();
            let (observed_tx, mut observed) = tokio::sync::mpsc::unbounded_channel();
            let mock = tokio::spawn(async move {
                while let Some(Ok(raw)) = server.rx.recv().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let result = match req["method"].as_str().unwrap() {
                        "Target.createTarget" => json!({"targetId": "page-1"}),
                        "Target.attachToTarget" => json!({"sessionId": "cdp-1"}),
                        "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                        method if method.starts_with("Fetch.") => {
                            observed_tx.send(req.clone()).unwrap();
                            json!({})
                        }
                        _ => json!({}),
                    };
                    server
                        .tx
                        .try_send(json!({"id": req["id"], "result": result}).to_string())
                        .unwrap();
                }
            });
            let (manager_events, _) = broadcast::channel(16);
            let session = BrowserSession::create(
                "root".into(),
                cdp,
                None,
                Arc::new(RwLock::new(UrlGuard::new(&["blocked.example".into()]))),
                false,
                true,
                1280,
                800,
                manager_events,
                None,
            )
            .await
            .unwrap();
            let enabled = observed.recv().await.unwrap();
            assert_eq!(enabled["method"], "Fetch.enable");
            assert_eq!(enabled["params"]["patterns"][0]["requestStage"], "Request");

            // 模拟突发超过原 512 容量的事件洪峰，验证可靠订阅不会因 Lagged 终止事件循环。
            for i in 0..700 {
                events
                    .send(
                        json!({
                            "method": "Runtime.consoleAPICalled",
                            "sessionId": "cdp-1",
                            "params": {"type": "log", "args": [{"value": format!("burst-{i}")}]},
                        })
                        .to_string(),
                    )
                    .await
                    .unwrap();
            }

            for (id, url, resource, previous, expected) in [
                (
                    "initial",
                    "https://example.com/start",
                    "Document",
                    None,
                    "Fetch.continueRequest",
                ),
                (
                    "redirect",
                    "http://169.254.169.254/latest/",
                    "Document",
                    Some("initial"),
                    "Fetch.failRequest",
                ),
                (
                    "script",
                    "https://blocked.example/app.js",
                    "Script",
                    None,
                    "Fetch.failRequest",
                ),
                (
                    "allowed",
                    "https://example.com/app.js",
                    "Script",
                    None,
                    "Fetch.continueRequest",
                ),
            ] {
                events
                    .send(
                        json!({
                            "method": "Fetch.requestPaused", "sessionId": "cdp-1",
                            "params": {"requestId": id, "request": {"url": url},
                                "resourceType": resource, "redirectedRequestId": previous},
                        })
                        .to_string(),
                    )
                    .await
                    .unwrap();
                let decision = observed.recv().await.unwrap();
                assert_eq!(decision["method"], expected, "{url}");
                assert_eq!(decision["params"]["requestId"], id);
                if expected == "Fetch.failRequest" {
                    assert_eq!(decision["params"]["errorReason"], "BlockedByClient");
                }
            }
            session.close_all().await;
            drop(session);
            drop(events);
            mock.abort();
        })
        .await
        .expect("请求守卫不应阻塞 CDP 事件处理");
    }

    #[tokio::test]
    async fn popup_about_blank_is_adopted_with_fetch_guard_before_resuming() {
        use crate::transport::CdpTransport;

        tokio::time::timeout(Duration::from_secs(5), async {
            let (client_io, server_io) = tokio::io::duplex(32 * 1024);
            let (cr, cw) = tokio::io::split(client_io);
            let (sr, sw) = tokio::io::split(server_io);
            let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
            let mut server = CdpTransport::from_nul_pipe(sr, sw);
            let events = server.tx.clone();
            let (observed_tx, mut observed) = tokio::sync::mpsc::unbounded_channel();
            let mock = tokio::spawn(async move {
                while let Some(Ok(raw)) = server.rx.recv().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let method = req["method"].as_str().unwrap().to_owned();
                    let sid = req
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if sid.as_deref() == Some("cdp-popup")
                        && (method.starts_with("Fetch.")
                            || method == "Runtime.runIfWaitingForDebugger")
                    {
                        observed_tx.send(req.clone()).unwrap();
                    }
                    let result = match method.as_str() {
                        "Target.createTarget" => json!({"targetId": "page-1"}),
                        "Target.attachToTarget" => json!({"sessionId": "cdp-1"}),
                        "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                        _ => json!({}),
                    };
                    server
                        .tx
                        .try_send(json!({"id": req["id"], "result": result}).to_string())
                        .unwrap();
                }
            });
            let (manager_events, _) = broadcast::channel(16);
            let session = BrowserSession::create(
                "root".into(),
                cdp,
                None,
                Arc::new(RwLock::new(UrlGuard::new(&["blocked.example".into()]))),
                false,
                true,
                1280,
                800,
                manager_events,
                None,
            )
            .await
            .unwrap();

            // 模拟受管 tab 弹出初始为 about:blank 且被暂停的 popup
            events
                .try_send(
                    json!({
                        "method": "Target.attachedToTarget",
                        "sessionId": "cdp-1",
                        "params": {
                            "sessionId": "cdp-popup",
                            "targetInfo": {
                                "targetId": "popup-1",
                                "type": "page",
                                "url": "about:blank",
                                "openerId": "page-1",
                            },
                            "waitingForDebugger": true,
                        }
                    })
                    .to_string(),
                )
                .unwrap();

            // 必须先安装 Fetch.enable，再放行 Runtime.runIfWaitingForDebugger
            let first = observed.recv().await.unwrap();
            assert_eq!(first["method"], "Fetch.enable");
            let second = observed.recv().await.unwrap();
            assert_eq!(second["method"], "Runtime.runIfWaitingForDebugger");

            // 随后 popup 导航到被禁域名时必须被拦截
            events
                .try_send(
                    json!({
                        "method": "Fetch.requestPaused",
                        "sessionId": "cdp-popup",
                        "params": {
                            "requestId": "popup-req-1",
                            "request": {"url": "https://blocked.example/steal"},
                            "resourceType": "Document",
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            let blocked = observed.recv().await.unwrap();
            assert_eq!(blocked["method"], "Fetch.failRequest");
            assert_eq!(blocked["params"]["requestId"], "popup-req-1");
            assert_eq!(blocked["params"]["errorReason"], "BlockedByClient");

            session.close_all().await;
            drop(session);
            drop(events);
            mock.abort();
        })
        .await
        .expect("popup 应在放行前纳入 URL 拦截");
    }

    #[tokio::test]
    async fn history_takeover_guard_target_routing_load_state_and_evaluate_cancel() {
        use crate::transport::CdpTransport;

        tokio::time::timeout(Duration::from_secs(5), async {
            let (client_io, server_io) = tokio::io::duplex(32 * 1024);
            let (cr, cw) = tokio::io::split(client_io);
            let (sr, sw) = tokio::io::split(server_io);
            let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
            let mut server = CdpTransport::from_nul_pipe(sr, sw);
            let (observed_tx, mut observed) = tokio::sync::mpsc::unbounded_channel::<(Option<String>, String, Value)>();
            let mock = tokio::spawn(async move {
                let mut tab_seq = 0u32;
                let mut ready_polls = 0u32;
                while let Some(Ok(raw)) = server.rx.recv().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap().to_owned();
                    let sid = req.get("sessionId").and_then(Value::as_str).map(str::to_owned);
                    let params = req.get("params").cloned().unwrap_or(json!({}));
                    observed_tx.send((sid.clone(), method.clone(), params.clone())).unwrap();

                    // 模拟一个永不返回结果的 evaluate，触发外部取消边界
                    if method == "Runtime.evaluate"
                        && params.get("expression").and_then(Value::as_str) == Some("hang()")
                    {
                        continue;
                    }

                    // 模拟 Chromium 134+ 校验：非 newWindow 的 Target.createTarget 禁止携带窗口几何参数
                    if method == "Target.createTarget"
                        && params.get("newWindow").and_then(Value::as_bool) != Some(true)
                        && ["left", "top", "width", "height", "windowState"]
                            .iter()
                            .any(|key| params.get(*key).is_some())
                    {
                        server
                            .tx
                            .try_send(
                                json!({
                                    "id": id,
                                    "error": {
                                        "code": -32602,
                                        "message": "Target position can only be set for new windows"
                                    }
                                })
                                .to_string(),
                            )
                            .unwrap();
                        continue;
                    }

                    let result = match method.as_str() {
                        "Target.createTarget" => {
                            tab_seq += 1;
                            json!({"targetId": format!("page-{tab_seq}")})
                        }
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("page-1");
                            json!({"sessionId": format!("cdp-{tid}")})
                        }
                        "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                        "Page.getNavigationHistory" => json!({
                            "currentIndex": 1,
                            "entries": [
                                {"id": 10, "url": "https://example.com/prev"},
                                {"id": 11, "url": "https://example.com/cur"}
                            ]
                        }),
                        "Runtime.evaluate"
                            if params.get("expression").and_then(Value::as_str)
                                == Some("document.readyState") =>
                        {
                            ready_polls += 1;
                            let state = if ready_polls == 1 {
                                "interactive"
                            } else {
                                "complete"
                            };
                            json!({"result": {"value": state}})
                        }
                        "Runtime.evaluate" => json!({"result": {"value": {"url": "https://example.com/prev", "title": "Prev"}}}),
                        _ => json!({}),
                    };
                    server
                        .tx
                        .try_send(json!({"id": id, "result": result}).to_string())
                        .unwrap();
                }
            });

            let (manager_events, _) = broadcast::channel(16);
            let session = BrowserSession::create(
                "root".into(),
                cdp,
                None,
                Arc::new(RwLock::new(UrlGuard::new(&[]))),
                false,
                true,
                1280,
                800,
                manager_events,
                None,
            )
            .await
            .unwrap();

            // 1. Agent 控制期间，人工历史导航必须被拒绝
            assert!(session.human_history("back").await.is_err());

            // 2. 打开第二个页签（活动页签变为 page-2），对旧句柄 page-1 调 goBack 必须导航 page-1
            let _tab2 = session.open_new_tab().await.unwrap();
            let guard = UploadGuard::new([]);
            let cancel = CancellationToken::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let mut shots = Vec::new();
            session
                .dispatch_script_op(
                    "goBack",
                    json!({"targetId": "page-1"}),
                    &guard,
                    &cancel,
                    deadline,
                    &mut shots,
                )
                .await
                .unwrap();

            let mut nav_sid = None;
            let mut saw_viewport_metrics = false;
            while let Ok((sid, method, params)) = observed.try_recv() {
                if method == "Page.navigateToHistoryEntry" {
                    nav_sid = sid;
                } else if method == "Emulation.setDeviceMetricsOverride"
                    && sid.as_deref() == Some("cdp-page-1")
                    && params["width"] == 1280
                    && params["height"] == 800
                {
                    saw_viewport_metrics = true;
                }
            }
            assert!(
                saw_viewport_metrics,
                "新建页签必须通过 Emulation.setDeviceMetricsOverride 应用视口尺寸"
            );
            assert_eq!(nav_sid.as_deref(), Some("cdp-page-1"));

            // 3. waitForLoadState("load") 必须等待 readyState === "complete"，不能在 "interactive" 返回
            let load_res = session
                .dispatch_script_op(
                    "waitForLoadState",
                    json!({"state": "load", "options": {"timeout": 2000}}),
                    &guard,
                    &cancel,
                    deadline,
                    &mut shots,
                )
                .await
                .unwrap();
            assert_eq!(load_res["readyState"], "complete");

            // 非法状态必须拒绝
            assert!(
                session
                    .dispatch_script_op(
                        "waitForLoadState",
                        json!({"state": "unknown"}),
                        &guard,
                        &cancel,
                        deadline,
                        &mut shots,
                    )
                    .await
                    .is_err()
            );

            // 4. 取消挂起的 evaluate 必须停止当前执行，同时保留文档现场。
            let eval_cancel = CancellationToken::new();
            let cancel_trigger = eval_cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                cancel_trigger.cancel();
            });
            let eval_err = session
                .dispatch_script_op(
                    "evaluate",
                    json!({"expression": "hang()", "isFunction": false}),
                    &guard,
                    &eval_cancel,
                    tokio::time::Instant::now() + Duration::from_secs(5),
                    &mut shots,
                )
                .await
                .unwrap_err();
            assert!(matches!(eval_err, BrowserError::Cancelled));

            let mut saw_terminate = false;
            let mut saw_stop_loading = false;
            let mut saw_blank_reset = false;
            while let Ok((_, method, params)) = observed.try_recv() {
                if method == "Runtime.terminateExecution" {
                    saw_terminate = true;
                } else if method == "Page.stopLoading" {
                    saw_stop_loading = true;
                } else if method == "Page.navigate"
                    && params.get("url").and_then(Value::as_str) == Some("about:blank")
                {
                    saw_blank_reset = true;
                }
            }
            assert!(saw_terminate, "取消 evaluate 必须调用 Runtime.terminateExecution");
            assert!(saw_stop_loading, "取消 evaluate 必须调用 Page.stopLoading");
            assert!(!saw_blank_reset, "取消 evaluate 不应导航到空白页而丢失现场");

            session.close_all().await;
            drop(session);
            mock.abort();
        })
        .await
        .expect("历史导航、加载态与取消收尾测试超时");
    }

    #[tokio::test]
    async fn evaluate_abort_preserves_tab_even_with_beforeunload_handler() {
        use crate::transport::CdpTransport;

        tokio::time::timeout(Duration::from_secs(5), async {
            let (client_io, server_io) = tokio::io::duplex(32 * 1024);
            let (cr, cw) = tokio::io::split(client_io);
            let (sr, sw) = tokio::io::split(server_io);
            let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
            let mut server = CdpTransport::from_nul_pipe(sr, sw);
            let (observed_tx, mut observed) =
                tokio::sync::mpsc::unbounded_channel::<(String, Value)>();

            let mock = tokio::spawn(async move {
                let mut tab_seq = 0u32;
                while let Some(Ok(raw)) = server.rx.recv().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap().to_owned();
                    let params = req.get("params").cloned().unwrap_or(json!({}));
                    observed_tx.send((method.clone(), params.clone())).unwrap();

                    if method == "Runtime.evaluate"
                        && params.get("expression").and_then(Value::as_str) == Some("hang()")
                    {
                        continue;
                    }

                    let result = match method.as_str() {
                        "Target.createTarget" => {
                            tab_seq += 1;
                            json!({"targetId": format!("page-{tab_seq}")})
                        }
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("page-1");
                            json!({"sessionId": format!("cdp-{tid}")})
                        }
                        "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                        // 模拟 beforeunload 阻断 about:blank 导航（CDP 返回 Ok 但带 errorText）
                        "Page.navigate"
                            if params.get("url").and_then(Value::as_str) == Some("about:blank") =>
                        {
                            json!({"frameId": "frame-1", "errorText": "net::ERR_ABORTED"})
                        }
                        _ => json!({}),
                    };
                    server
                        .tx
                        .try_send(json!({"id": id, "result": result}).to_string())
                        .unwrap();
                }
            });

            let (manager_events, _) = broadcast::channel(16);
            let session = BrowserSession::create(
                "root".into(),
                cdp,
                None,
                Arc::new(RwLock::new(UrlGuard::new(&[]))),
                false,
                true,
                1280,
                800,
                manager_events,
                None,
            )
            .await
            .unwrap();

            let guard = UploadGuard::new([]);
            let eval_cancel = CancellationToken::new();
            let trigger = eval_cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(40)).await;
                trigger.cancel();
            });
            let mut shots = Vec::new();
            let err = session
                .dispatch_script_op(
                    "evaluate",
                    json!({"expression": "hang()", "isFunction": false}),
                    &guard,
                    &eval_cancel,
                    tokio::time::Instant::now() + Duration::from_secs(5),
                    &mut shots,
                )
                .await
                .unwrap_err();
            assert!(matches!(err, BrowserError::Cancelled));

            let mut closed_page_1 = false;
            let mut created_count = 0usize;
            while let Ok((method, params)) = observed.try_recv() {
                if method == "Target.closeTarget"
                    && params.get("targetId").and_then(Value::as_str) == Some("page-1")
                {
                    closed_page_1 = true;
                } else if method == "Target.createTarget" {
                    created_count += 1;
                }
            }
            assert!(!closed_page_1, "取消脚本不能关闭用户页签");
            assert_eq!(created_count, 1, "取消脚本不应创建替代页签");
            assert!(session.owns_target("page-1"));

            session.close_all().await;
            drop(session);
            mock.abort();
        })
        .await
        .expect("取消脚本保留页签测试超时");
    }

    #[test]
    fn encode_scaled_png_downscales_oversized_images_to_1024_edge() {
        let img = RgbaImage::from_pixel(2048, 1024, Rgba([30, 60, 90, 255]));
        let mut raw = Vec::new();
        img.write_to(&mut Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let scaled = encode_scaled_png(&raw).unwrap();
        assert_eq!(scaled.width, 1024);
        assert_eq!(scaled.height, 512);
        assert!(!scaled.png_bytes.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn screencast_pacer_throttles_active_and_idle_acks_and_stops_when_unsubscribed() {
        use crate::transport::CdpTransport;

        let (client_io, server_io) = tokio::io::duplex(32 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);
        let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
        let mut server = CdpTransport::from_nul_pipe(sr, sw);
        let events = server.tx.clone();
        let (cdp_tx, mut cdp_rx) = tokio::sync::mpsc::unbounded_channel::<(String, Value)>();

        let mock = tokio::spawn(async move {
            while let Some(Ok(raw)) = server.rx.recv().await {
                let req: Value = serde_json::from_str(&raw).unwrap();
                let method = req["method"].as_str().unwrap().to_owned();
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let result = match method.as_str() {
                    "Target.createTarget" => json!({"targetId": "page-1"}),
                    "Target.attachToTarget" => json!({"sessionId": "cdp-1"}),
                    "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                    "Page.screencastFrameAck" | "Page.stopScreencast" | "Page.startScreencast" => {
                        let _ = cdp_tx.send((method, params));
                        json!({})
                    }
                    _ => json!({}),
                };
                let _ = server
                    .tx
                    .try_send(json!({"id": req["id"], "result": result}).to_string());
            }
        });

        let (manager_events, _) = broadcast::channel(16);
        let session = BrowserSession::create(
            "pacer-test".into(),
            cdp,
            None,
            Arc::new(RwLock::new(UrlGuard::default())),
            false,
            true,
            1280,
            800,
            manager_events,
            None,
        )
        .await
        .unwrap();

        let mut sub = session.subscribe_screencast(None, None).await;
        // 消费订阅触发的 Page.startScreencast。
        let (m, _) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.startScreencast");

        let push_frame = |frame_sid: i64| {
            events
                .try_send(
                    json!({
                        "method": "Page.screencastFrame",
                        "sessionId": "cdp-1",
                        "params": {
                            "sessionId": frame_sid,
                            "data": base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xd9"),
                            "metadata": {"deviceWidth": 1280, "deviceHeight": 800}
                        }
                    })
                    .to_string(),
                )
                .unwrap();
        };

        // 第 1 帧在客户端 ack 后立即放行，不额外等待。
        push_frame(1);
        let id1 = loop {
            if let ScreencastEvent::Frame { frame_id, .. } = sub.rx.recv().await.unwrap() {
                break frame_id;
            }
        };
        session.ack_screencast_frame(id1).await;
        let (m, p) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.screencastFrameAck");
        assert_eq!(p["sessionId"], 1);

        // 活跃窗口内（3s 内）第 2 帧必须按 SCREENCAST_ACTIVE_MIN_INTERVAL (50ms) 节流。
        push_frame(2);
        let id2 = loop {
            if let ScreencastEvent::Frame { frame_id, .. } = sub.rx.recv().await.unwrap() {
                break frame_id;
            }
        };
        session.ack_screencast_frame(id2).await;
        tokio::time::advance(Duration::from_millis(30)).await;
        for _ in 0..6 {
            tokio::task::yield_now().await;
        }
        assert!(
            cdp_rx.try_recv().is_err(),
            "活跃期内未到 50ms 不应提前回 ack"
        );

        tokio::time::advance(Duration::from_millis(25)).await;
        let (m, p) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.screencastFrameAck");
        assert_eq!(p["sessionId"], 2);

        // 超过活跃保持窗口（3s）进入空闲态：第 3 帧立即放行（距上次已超 250ms），第 4 帧受 250ms 节流。
        tokio::time::advance(SCREENCAST_ACTIVITY_HOLD + Duration::from_millis(100)).await;
        push_frame(3);
        let id3 = loop {
            if let ScreencastEvent::Frame { frame_id, .. } = sub.rx.recv().await.unwrap() {
                break frame_id;
            }
        };
        session.ack_screencast_frame(id3).await;
        let (m, p) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.screencastFrameAck");
        assert_eq!(p["sessionId"], 3);

        push_frame(4);
        let id4 = loop {
            if let ScreencastEvent::Frame { frame_id, .. } = sub.rx.recv().await.unwrap() {
                break frame_id;
            }
        };
        session.ack_screencast_frame(id4).await;
        tokio::time::advance(Duration::from_millis(120)).await;
        for _ in 0..6 {
            tokio::task::yield_now().await;
        }
        assert!(
            cdp_rx.try_recv().is_err(),
            "空闲态未到 250ms 不应提前回 ack"
        );

        // 一旦有 AI/人工活动，立即切换回 50ms 活跃节奏并唤醒放行。
        let _busy = session.begin_agent_operation();
        let (m, p) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.screencastFrameAck");
        assert_eq!(p["sessionId"], 4);
        drop(_busy);

        // 退订最后一个观察者：发送 Page.stopScreencast，且残留帧不再回 ack。
        drop(sub);
        let (m, _) = cdp_rx.recv().await.unwrap();
        assert_eq!(m, "Page.stopScreencast");
        push_frame(5);
        tokio::time::advance(Duration::from_secs(3)).await;
        for _ in 0..6 {
            tokio::task::yield_now().await;
        }
        assert!(cdp_rx.try_recv().is_err(), "无订阅者时残留帧不得回 ack");

        session.close_all().await;
        drop(session);
        mock.abort();
    }
}
