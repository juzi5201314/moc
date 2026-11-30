//! 单会话浏览器控制器：Isolated World 注入、Playwright 动作派发、CDP 键鼠输入 + DOM 回退、
//! 有界控制台/网络观测缓冲、≤1024px 截图缩放、Screencast 推流背压与人工接管协调。

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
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
use crate::guard::{UploadGuard, UrlGuard};
use crate::{
    ActionHint, BrowserError, BrowserStateSnapshot, CapturedScreenshot, ConsoleEntry, ControlMode,
    CursorState, ManagerEvent, NetworkErrorEntry, PAGE_AGENT_JS, now_ms,
};

/// 控制台与网络错误环形缓冲容量（有界，防止长页面 OOM）。
const LOG_RING_CAPACITY: usize = 100;
/// 截图长边上限（像素）。
const MAX_SCREENSHOT_EDGE: u32 = 1024;

/// 推送给 `/browser/{session_id}/ws` 订阅者的事件。
#[derive(Debug, Clone)]
pub enum ScreencastEvent {
    Frame {
        frame_id: u64,
        jpeg: Bytes,
        width: u32,
        height: u32,
    },
    State(BrowserStateSnapshot),
    ActionHint(ActionHint),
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
}

/// `Page.screencastFrame` 背压确认槽。
struct PendingAck {
    cdp_session_id: String,
    frame_session_id: i64,
}

/// 一个顶层会话独占的浏览器页签与接管上下文。
pub struct BrowserSession {
    session_id: String,
    cdp: CdpClient,
    browser_context_id: Option<String>,
    url_guard: Arc<RwLock<UrlGuard>>,
    is_windows_host: bool,
    manager_events: broadcast::Sender<ManagerEvent>,

    tabs: Mutex<Vec<TabState>>,
    active_target: Mutex<String>,
    viewport: Mutex<(u32, u32)>,

    control_mode: RwLock<ControlMode>,
    pause_reason: RwLock<Option<String>>,
    control_notify: Notify,
    /// 保证单次 AI 原子输入动作完整结束后才移交人工接管。
    action_lock: tokio::sync::Mutex<()>,

    console_logs: Mutex<VecDeque<ConsoleEntry>>,
    network_errors: Mutex<VecDeque<NetworkErrorEntry>>,

    screencast_tx: broadcast::Sender<ScreencastEvent>,
    screencast_subs: Arc<AtomicUsize>,
    screencast_max_w: AtomicU32,
    screencast_max_h: AtomicU32,
    next_frame_id: AtomicU64,
    pending_acks: Mutex<HashMap<u64, PendingAck>>,

    event_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// RAII 订阅守卫：最后一个 WebSocket 观察者断开后自动调用 `Page.stopScreencast`。
pub struct ScreencastSubscription {
    session: Arc<BrowserSession>,
    pub rx: broadcast::Receiver<ScreencastEvent>,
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
    /// 创建新会话并打开首个初始页签。
    pub(crate) async fn create(
        session_id: String,
        cdp: CdpClient,
        browser_context_id: Option<String>,
        url_guard: Arc<RwLock<UrlGuard>>,
        is_windows_host: bool,
        viewport_width: u32,
        viewport_height: u32,
        manager_events: broadcast::Sender<ManagerEvent>,
    ) -> Result<Arc<Self>, BrowserError> {
        let (screencast_tx, _) = broadcast::channel(64);
        let session = Arc::new(Self {
            session_id,
            cdp,
            browser_context_id,
            url_guard,
            is_windows_host,
            manager_events,
            tabs: Mutex::new(Vec::new()),
            active_target: Mutex::new(String::new()),
            viewport: Mutex::new((viewport_width, viewport_height)),
            control_mode: RwLock::new(ControlMode::Agent),
            pause_reason: RwLock::new(None),
            control_notify: Notify::new(),
            action_lock: tokio::sync::Mutex::new(()),
            console_logs: Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            network_errors: Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)),
            screencast_tx,
            screencast_subs: Arc::new(AtomicUsize::new(0)),
            screencast_max_w: AtomicU32::new(viewport_width.min(1280)),
            screencast_max_h: AtomicU32::new(viewport_height.min(800)),
            next_frame_id: AtomicU64::new(1),
            pending_acks: Mutex::new(HashMap::new()),
            event_task: Mutex::new(None),
        });

        session.start_event_loop();
        session.open_new_tab().await?;
        session.broadcast_state();
        Ok(session)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn screencast_subscriber_count(&self) -> usize {
        self.screencast_subs.load(Ordering::Acquire)
    }

    pub fn browser_context_id(&self) -> Option<&str> {
        self.browser_context_id.as_deref()
    }

    /// 获取当前会话状态快照。
    pub fn state_snapshot(&self) -> BrowserStateSnapshot {
        let (vw, vh) = *self.viewport.lock();
        let tabs = self.tabs.lock();
        let active_id = self.active_target.lock().clone();
        let active_tab = tabs
            .iter()
            .find(|t| t.target_id == active_id)
            .or_else(|| tabs.first());
        let (url, title) = active_tab
            .map(|t| (t.url.clone(), t.title.clone()))
            .unwrap_or_default();
        BrowserStateSnapshot {
            active: !tabs.is_empty() && self.cdp.is_alive(),
            url,
            title,
            control_mode: *self.control_mode.read(),
            pause_reason: self.pause_reason.read().clone(),
            viewport_width: vw,
            viewport_height: vh,
            tab_count: tabs.len(),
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
        let hint = ActionHint {
            state,
            intent: intent.into(),
            x: rect.map(|(x, _, _, _)| x),
            y: rect.map(|(_, y, _, _)| y),
            width: rect.map(|(_, _, w, _)| w),
            height: rect.map(|(_, _, _, h)| h),
            at_ms: now_ms(),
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
        let mut rx = self.cdp.subscribe();
        let task = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(session) = weak.upgrade() else {
                    break;
                };
                session.handle_cdp_event(ev).await;
            }
        });
        *self.event_task.lock() = Some(task);
    }

    async fn handle_cdp_event(self: &Arc<Self>, ev: CdpEvent) {
        // 浏览器级弹窗 targetCreated 拦截
        if ev.method == "Target.targetCreated" {
            if let Some(info) = ev.params.get("targetInfo") {
                let target_type = info.get("type").and_then(Value::as_str).unwrap_or_default();
                let ctx_id = info.get("browserContextId").and_then(Value::as_str);
                let url = info.get("url").and_then(Value::as_str).unwrap_or_default();
                let target_id = info
                    .get("targetId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let same_ctx = match (&self.browser_context_id, ctx_id) {
                    (Some(mine), Some(other)) => mine == other,
                    (None, _) => true,
                    _ => false,
                };
                if target_type == "page"
                    && same_ctx
                    && !url.is_empty()
                    && !target_id.is_empty()
                    && self.url_guard.read().check(url).is_err()
                {
                    let _ = self
                        .cdp
                        .call("Target.closeTarget", json!({"targetId": target_id}))
                        .await;
                }
            }
            return;
        }

        let Some(sid) = ev.session_id.as_deref() else {
            return;
        };
        let owns_tab = self.tabs.lock().iter().any(|tab| tab.cdp_session_id == sid);
        if !owns_tab {
            return;
        }

        match ev.method.as_str() {
            "Fetch.requestPaused" => {
                let Some(request_id) = ev.params.get("requestId").and_then(Value::as_str) else {
                    return;
                };
                let url = ev
                    .params
                    .pointer("/request/url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // Request 阶段会对重定向的每一跳重新暂停，覆盖导航、iframe 与子资源。
                let blocked = self.url_guard.read().check(url).is_err();
                let (method, params) = if blocked {
                    (
                        "Fetch.failRequest",
                        json!({"requestId": request_id, "errorReason": "BlockedByClient"}),
                    )
                } else {
                    ("Fetch.continueRequest", json!({"requestId": request_id}))
                };
                if let Err(err) = self.cdp.call_session(sid, method, params).await {
                    tracing::warn!(%err, "浏览器请求拦截响应失败");
                }
            }
            "Page.frameNavigated" => {
                if let Some(frame) = ev.params.get("frame")
                    && frame.get("parentId").is_none()
                {
                    let url = frame
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let frame_id = frame.get("id").and_then(Value::as_str).map(str::to_owned);
                    let blocked = !url.is_empty() && self.url_guard.read().check(&url).is_err();
                    if blocked {
                        let _ = self
                            .cdp
                            .call_session(sid, "Page.navigate", json!({"url": "about:blank"}))
                            .await;
                        return;
                    }
                    {
                        let mut tabs = self.tabs.lock();
                        if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid) {
                            tab.url = url;
                            tab.main_frame_id = frame_id.or(tab.main_frame_id.take());
                            tab.isolated_world_id = None;
                        }
                    }
                    self.broadcast_state();
                }
            }
            "Page.navigatedWithinDocument" => {
                if let Some(url) = ev.params.get("url").and_then(Value::as_str) {
                    {
                        let mut tabs = self.tabs.lock();
                        if let Some(tab) = tabs.iter_mut().find(|t| t.cdp_session_id == sid) {
                            tab.url = url.to_owned();
                        }
                    }
                    self.broadcast_state();
                }
            }
            "Page.screencastFrame" => {
                let Some(data_b64) = ev.params.get("data").and_then(Value::as_str) else {
                    return;
                };
                let frame_sid = ev
                    .params
                    .get("sessionId")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                let width = ev
                    .params
                    .pointer("/metadata/deviceWidth")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.viewport.lock().0 as u64) as u32;
                let height = ev
                    .params
                    .pointer("/metadata/deviceHeight")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.viewport.lock().1 as u64) as u32;
                let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_b64) else {
                    let _ = self
                        .cdp
                        .call_session(
                            sid,
                            "Page.screencastFrameAck",
                            json!({"sessionId": frame_sid}),
                        )
                        .await;
                    return;
                };
                let frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed);
                {
                    let mut acks = self.pending_acks.lock();
                    // 防止长期未 ack 积压内存
                    if acks.len() > 64 {
                        acks.clear();
                    }
                    acks.insert(
                        frame_id,
                        PendingAck {
                            cdp_session_id: sid.to_owned(),
                            frame_session_id: frame_sid,
                        },
                    );
                }
                let sent = self
                    .screencast_tx
                    .send(ScreencastEvent::Frame {
                        frame_id,
                        jpeg: Bytes::from(raw),
                        width,
                        height,
                    })
                    .is_ok();
                if !sent {
                    // 无订阅者时立刻回 ack 并停止推流
                    self.pending_acks.lock().remove(&frame_id);
                    let _ = self
                        .cdp
                        .call_session(
                            sid,
                            "Page.screencastFrameAck",
                            json!({"sessionId": frame_sid}),
                        )
                        .await;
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
                    let mut logs = self.console_logs.lock();
                    if logs.len() >= LOG_RING_CAPACITY {
                        logs.pop_front();
                    }
                    logs.push_back(ConsoleEntry {
                        level,
                        text: truncate_chars(&text, 400),
                        at_ms: now_ms(),
                    });
                }
            }
            "Runtime.exceptionThrown" => {
                let desc = ev
                    .params
                    .pointer("/exceptionDetails/exception/description")
                    .or_else(|| ev.params.pointer("/exceptionDetails/text"))
                    .and_then(Value::as_str)
                    .unwrap_or("Uncaught exception");
                let mut logs = self.console_logs.lock();
                if logs.len() >= LOG_RING_CAPACITY {
                    logs.pop_front();
                }
                logs.push_back(ConsoleEntry {
                    level: "error".into(),
                    text: truncate_chars(desc, 400),
                    at_ms: now_ms(),
                });
            }
            "Network.loadingFailed" => {
                let error = ev
                    .params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
                    .to_owned();
                let kind = ev
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("other");
                let mut errs = self.network_errors.lock();
                if errs.len() >= LOG_RING_CAPACITY {
                    errs.pop_front();
                }
                errs.push_back(NetworkErrorEntry {
                    url: format!("({kind})"),
                    method: "GET".into(),
                    status: None,
                    error: truncate_chars(&error, 200),
                    at_ms: now_ms(),
                });
            }
            "Network.responseReceived" => {
                let status = ev
                    .params
                    .pointer("/response/status")
                    .and_then(Value::as_u64)
                    .unwrap_or(200);
                if status >= 400 {
                    let url = ev
                        .params
                        .pointer("/response/url")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let status_text = ev
                        .params
                        .pointer("/response/statusText")
                        .and_then(Value::as_str)
                        .unwrap_or("HTTP error");
                    let mut errs = self.network_errors.lock();
                    if errs.len() >= LOG_RING_CAPACITY {
                        errs.pop_front();
                    }
                    errs.push_back(NetworkErrorEntry {
                        url: truncate_chars(url, 240),
                        method: "HTTP".into(),
                        status: Some(status as u16),
                        error: truncate_chars(status_text, 120),
                        at_ms: now_ms(),
                    });
                }
            }
            "Page.javascriptDialogOpening" => {
                // 无人接管时自动关闭同步弹窗防止卡死渲染线程，并记入控制台日志。
                if *self.control_mode.read() == ControlMode::Agent {
                    let msg = ev
                        .params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let dtype = ev
                        .params
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("alert");
                    let _ = self
                        .cdp
                        .call_session(
                            sid,
                            "Page.handleJavaScriptDialog",
                            json!({"accept": dtype == "alert"}),
                        )
                        .await;
                    let mut logs = self.console_logs.lock();
                    if logs.len() >= LOG_RING_CAPACITY {
                        logs.pop_front();
                    }
                    logs.push_back(ConsoleEntry {
                        level: "warn".into(),
                        text: format!("[auto-handled {dtype} dialog] {}", truncate_chars(msg, 240)),
                        at_ms: now_ms(),
                    });
                }
            }
            _ => {}
        }
    }

    /// 打开新标签页并初始化 CDP 域、视口与 Isolated World 注入。
    pub async fn open_new_tab(&self) -> Result<String, BrowserError> {
        let (vw, vh) = *self.viewport.lock();
        let mut create_params = json!({
            "url": "about:blank",
            "width": vw,
            "height": vh,
        });
        if let Some(ctx_id) = &self.browser_context_id {
            create_params["browserContextId"] = Value::String(ctx_id.clone());
        }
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
        let cdp_session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp {
                code: -32000,
                message: "Target.attachToTarget missing sessionId".into(),
            })?
            .to_owned();

        // 启用核心 CDP 域与新文档自动注入 Isolated World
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
                    "deviceScaleFactor": 1,
                    "mobile": false,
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
            tabs.push(TabState {
                target_id: target_id.clone(),
                cdp_session_id: cdp_session_id.clone(),
                main_frame_id,
                isolated_world_id: None,
                url: "about:blank".into(),
                title: String::new(),
            });
        }
        // 在允许调用方导航前启用请求拦截；启用失败时回收页签，不能带着失效的守卫继续。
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
        *self.active_target.lock() = target_id.clone();

        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
        }
        self.broadcast_state();
        Ok(target_id)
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
            .or_else(|| tabs.first())
            .cloned()
            .ok_or_else(|| BrowserError::Page {
                code: "E_NO_PAGE".into(),
                message: "Target page not found".into(),
            })
    }

    /// 确保目标页的 Isolated World 已创建并注入 `page_agent.js`，返回其 `executionContextId`。
    async fn ensure_isolated_world(&self, target_id: &str) -> Result<(String, i64), BrowserError> {
        let tab = self.resolve_tab(Some(target_id))?;
        if let Some(ctx_id) = tab.isolated_world_id {
            // 校验缓存的 context 是否仍有效且已挂载 __mocPageAgent
            let check = self
                .cdp
                .call_session(
                    &tab.cdp_session_id,
                    "Runtime.evaluate",
                    json!({
                        "expression": "Boolean(globalThis.__mocPageAgent && globalThis.__mocPageAgent.__version === 1)",
                        "contextId": ctx_id,
                        "returnByValue": true,
                    }),
                )
                .await;
            if let Ok(val) = check
                && val.pointer("/result/value").and_then(Value::as_bool) == Some(true)
            {
                return Ok((tab.cdp_session_id, ctx_id));
            }
        }

        let frame_id = match tab.main_frame_id {
            Some(id) => id,
            None => self
                .cdp
                .call_session(&tab.cdp_session_id, "Page.getFrameTree", json!({}))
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
                &tab.cdp_session_id,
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

        self.cdp
            .call_session(
                &tab.cdp_session_id,
                "Runtime.evaluate",
                json!({
                    "expression": PAGE_AGENT_JS,
                    "contextId": ctx_id,
                    "returnByValue": false,
                }),
            )
            .await?;

        {
            let mut tabs = self.tabs.lock();
            if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == target_id) {
                entry.main_frame_id = Some(frame_id);
                entry.isolated_world_id = Some(ctx_id);
            }
        }
        Ok((tab.cdp_session_id, ctx_id))
    }

    /// 在 Isolated World 内调用 `globalThis.__mocPageAgent.<method>(...args)` 并返回反序列化 JSON。
    async fn call_page_agent(
        &self,
        target_id: &str,
        method: &str,
        args_json: Value,
        await_promise: bool,
    ) -> Result<Value, BrowserError> {
        let (sid, ctx_id) = self.ensure_isolated_world(target_id).await?;
        let serialized_args = serde_json::to_string(&args_json)
            .map_err(|err| BrowserError::InvalidArgument(err.to_string()))?;
        let expr = format!("globalThis.__mocPageAgent[{method:?}](...{serialized_args})");
        let resp = self
            .cdp
            .call_session(
                &sid,
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "contextId": ctx_id,
                    "returnByValue": true,
                    "awaitPromise": await_promise,
                }),
            )
            .await?;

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

    /// 同步刷新页签当前 URL 与标题。
    async fn refresh_tab_meta(&self, target_id: &str) -> (String, String) {
        let Ok(tab) = self.resolve_tab(Some(target_id)) else {
            return (String::new(), String::new());
        };
        let eval = self
            .cdp
            .call_session(
                &tab.cdp_session_id,
                "Runtime.evaluate",
                json!({
                    "expression": "({ url: location.href, title: document.title || '' })",
                    "returnByValue": true,
                }),
            )
            .await;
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
            let mut changed = false;
            {
                let mut tabs = self.tabs.lock();
                if let Some(entry) = tabs.iter_mut().find(|t| t.target_id == target_id)
                    && (entry.url != url || entry.title != title)
                {
                    entry.url.clone_from(&url);
                    entry.title.clone_from(&title);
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

    /// 等待控制权归还 AI（若当前正被人工接管则挂起直到交还或取消）。
    pub async fn wait_for_agent_control(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserError> {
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
        if prev == 0 {
            let _ = self.start_screencast_on_active().await;
        }
        ScreencastSubscription {
            session: Arc::clone(self),
            rx,
        }
    }

    pub async fn set_screencast_viewport(&self, max_width: u32, max_height: u32) {
        self.screencast_max_w
            .store(max_width.clamp(320, 1920), Ordering::Relaxed);
        self.screencast_max_h
            .store(max_height.clamp(240, 1200), Ordering::Relaxed);
        if self.screencast_subs.load(Ordering::Acquire) > 0 {
            let _ = self.start_screencast_on_active().await;
        }
    }

    async fn start_screencast_on_active(&self) -> Result<(), BrowserError> {
        let tab = self.resolve_tab(None)?;
        let max_w = self.screencast_max_w.load(Ordering::Relaxed);
        let max_h = self.screencast_max_h.load(Ordering::Relaxed);
        let _ = self
            .cdp
            .call_session(
                &tab.cdp_session_id,
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 70,
                    "maxWidth": max_w,
                    "maxHeight": max_h,
                    "everyNthFrame": 1,
                }),
            )
            .await;
        Ok(())
    }

    async fn stop_screencast_if_idle(&self) {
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
        self.pending_acks.lock().clear();
    }

    /// 客户端绘制完一帧后回传确认，触发 `Page.screencastFrameAck` 背压放行下一帧。
    pub async fn ack_screencast_frame(&self, frame_id: u64) {
        let ack = self.pending_acks.lock().remove(&frame_id);
        if let Some(ack) = ack {
            let _ = self
                .cdp
                .call_session(
                    &ack.cdp_session_id,
                    "Page.screencastFrameAck",
                    json!({"sessionId": ack.frame_session_id}),
                )
                .await;
        }
    }

    // —— 前端人工接管输入转发 ——

    pub async fn human_mouse(&self, ev: HumanMouseEvent) -> Result<(), BrowserError> {
        if *self.control_mode.read() == ControlMode::Agent {
            return Err(BrowserError::InvalidArgument(
                "take over control before sending manual mouse input".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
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
            params["button"] = json!(ev.button.unwrap_or_else(|| "left".into()));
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

    pub async fn human_key(&self, ev: HumanKeyEvent) -> Result<(), BrowserError> {
        if *self.control_mode.read() == ControlMode::Agent {
            return Err(BrowserError::InvalidArgument(
                "take over control before sending manual keyboard input".into(),
            ));
        }
        let tab = self.resolve_tab(None)?;
        let cdp_type = match ev.event.as_str() {
            "down" => "keyDown",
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
            "modifiers": ev.modifiers.unwrap_or(0),
        });
        if let Some(code) = ev.code {
            params["code"] = json!(code);
        }
        if let Some(text) = ev.text {
            params["text"] = json!(text);
        }
        if let Some(vk) = ev.key_code {
            params["windowsVirtualKeyCode"] = json!(vk);
            params["nativeVirtualKeyCode"] = json!(vk);
        }
        self.cdp
            .call_session(&tab.cdp_session_id, "Input.dispatchKeyEvent", params)
            .await?;
        Ok(())
    }

    pub async fn human_insert_text(&self, text: &str) -> Result<(), BrowserError> {
        if *self.control_mode.read() == ControlMode::Agent {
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

    pub async fn human_navigate(&self, url: &str) -> Result<BrowserStateSnapshot, BrowserError> {
        if *self.control_mode.read() == ControlMode::Agent {
            return Err(BrowserError::InvalidArgument(
                "take over control before manual navigation".into(),
            ));
        }
        let checked = self.url_guard.read().check(url)?;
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

    pub async fn human_history(&self, action: &str) -> Result<(), BrowserError> {
        let tab = self.resolve_tab(None)?;
        match action {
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
    pub async fn snapshot(&self, opts: Value) -> Result<Value, BrowserError> {
        let tab = self.resolve_tab(None)?;
        self.refresh_tab_meta(&tab.target_id).await;
        self.call_page_agent(&tab.target_id, "snapshot", json!([opts]), false)
            .await
    }

    /// 截取当前视口或指定元素/整页截图，等比缩放到长边 ≤1024px PNG。
    pub async fn screenshot(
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
    pub async fn screenshot_element(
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

    pub async fn dispatch_script_op(
        &self,
        op: &str,
        params: Value,
        upload_guard: &UploadGuard,
        cancel: &CancellationToken,
        screenshots: &mut Vec<CapturedScreenshot>,
    ) -> Result<Value, BrowserError> {
        let target_id_opt = params.get("targetId").and_then(Value::as_str);

        // 只读查询不抢控制权锁，也不触发光标移动
        match op {
            "url" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let (url, _) = self.refresh_tab_meta(&tab.target_id).await;
                return Ok(Value::String(url));
            }
            "title" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let (_, title) = self.refresh_tab_meta(&tab.target_id).await;
                return Ok(Value::String(title));
            }
            "viewportSize" => {
                let (w, h) = *self.viewport.lock();
                return Ok(json!({"width": w, "height": h}));
            }
            "consoleLogs" => {
                let limit = params
                    .pointer("/options/limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                return Ok(
                    serde_json::to_value(self.recent_console_logs(limit)).unwrap_or(json!([]))
                );
            }
            "networkErrors" => {
                let limit = params
                    .pointer("/options/limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                return Ok(
                    serde_json::to_value(self.recent_network_errors(limit)).unwrap_or(json!([]))
                );
            }
            "listPages" => {
                let ids: Vec<String> = self
                    .tabs
                    .lock()
                    .iter()
                    .map(|t| t.target_id.clone())
                    .collect();
                return Ok(json!(ids));
            }
            "snapshot" => {
                let tab = self.resolve_tab(target_id_opt)?;
                self.refresh_tab_meta(&tab.target_id).await;
                let opts = params.get("options").cloned().unwrap_or(json!({}));
                return self
                    .call_page_agent(&tab.target_id, "snapshot", json!([opts]), false)
                    .await;
            }
            "count" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let res = self
                    .call_page_agent(&tab.target_id, "queryLocator", json!([chain]), false)
                    .await?;
                return Ok(res.get("count").cloned().unwrap_or(json!(0)));
            }
            "isVisible" | "isEnabled" | "isChecked" | "boundingBox" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let res = self
                    .call_page_agent(&tab.target_id, "queryLocator", json!([chain]), false)
                    .await?;
                let first = res.pointer("/matches/0");
                return Ok(match op {
                    "isVisible" => json!(
                        first
                            .and_then(|m| m.get("visible"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    ),
                    "isEnabled" => json!(
                        !first
                            .and_then(|m| m.get("disabled"))
                            .and_then(Value::as_bool)
                            .unwrap_or(true)
                    ),
                    "isChecked" => json!(
                        first
                            .and_then(|m| m.get("checked"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    ),
                    "boundingBox" => first
                        .and_then(|m| m.get("rect"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                });
            }
            "textContent" | "innerText" | "inputValue" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let res = self
                    .call_page_agent(&tab.target_id, "readText", json!([chain, op]), false)
                    .await?;
                return check_page_result(res, "value");
            }
            "getAttribute" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let attr = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let res = self
                    .call_page_agent(&tab.target_id, "readAttr", json!([chain, attr]), false)
                    .await?;
                return check_page_result(res, "value");
            }
            _ => {}
        }

        // 所有写/导航/交互操作前先确认控制权归 AI，并持有原子动作锁
        self.wait_for_agent_control(cancel).await?;
        let _action_guard = self.action_lock.lock().await;
        if *self.control_mode.read() != ControlMode::Agent {
            return Err(BrowserError::HumanControlled);
        }

        match op {
            "newPage" => {
                let target_id = self.open_new_tab().await?;
                Ok(json!({"targetId": target_id}))
            }
            "bringToFront" => {
                let tab = self.resolve_tab(target_id_opt)?;
                *self.active_target.lock() = tab.target_id.clone();
                let _ = self
                    .cdp
                    .call_session(&tab.cdp_session_id, "Page.bringToFront", json!({}))
                    .await;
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
                let checked = self.url_guard.read().check(raw_url)?;
                let tab = self.resolve_tab(target_id_opt)?;
                self.emit_action_hint(
                    CursorState::Browsing,
                    format!("Navigating to {}", truncate_chars(&checked, 64)),
                    None,
                );
                let mut events = self.cdp.subscribe();
                let nav = self
                    .cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Page.navigate",
                        json!({"url": checked}),
                    )
                    .await?;
                if let Some(err_text) = nav.get("errorText").and_then(Value::as_str)
                    && !err_text.is_empty()
                {
                    return Err(BrowserError::Page {
                        code: "E_NAV_FAILED".into(),
                        message: format!("navigation failed: {err_text}"),
                    });
                }
                let timeout_ms = params
                    .pointer("/options/timeout")
                    .and_then(Value::as_u64)
                    .unwrap_or(20_000);
                self.wait_load_event(&tab.cdp_session_id, &mut events, timeout_ms, cancel)
                    .await?;
                let (url, title) = self.refresh_tab_meta(&tab.target_id).await;
                // 导航后检查重定向落点是否触碰安全守卫
                if !url.is_empty() {
                    self.url_guard.read().check(&url)?;
                }
                let _ = self
                    .call_page_agent(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!([{"quietMs": 100, "timeoutMs": 2000}]),
                        true,
                    )
                    .await;
                Ok(json!({"url": url, "title": title}))
            }
            "reload" => {
                let tab = self.resolve_tab(target_id_opt)?;
                self.emit_action_hint(CursorState::Browsing, "Reloading page", None);
                let mut events = self.cdp.subscribe();
                self.cdp
                    .call_session(&tab.cdp_session_id, "Page.reload", json!({}))
                    .await?;
                self.wait_load_event(&tab.cdp_session_id, &mut events, 15_000, cancel)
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
                self.human_history(action).await?;
                let (url, title) = self.refresh_tab_meta(&tab.target_id).await;
                Ok(json!({"url": url, "title": title}))
            }
            "waitForLoadState" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let timeout_ms = params
                    .pointer("/options/timeout")
                    .and_then(Value::as_u64)
                    .unwrap_or(15_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    let ready = self
                        .cdp
                        .call_session(
                            &tab.cdp_session_id,
                            "Runtime.evaluate",
                            json!({"expression": "document.readyState", "returnByValue": true}),
                        )
                        .await
                        .ok()
                        .and_then(|v| {
                            v.pointer("/result/value")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        });
                    if matches!(ready.as_deref(), Some("complete" | "interactive")) {
                        return Ok(json!({"readyState": ready}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(BrowserError::Timeout("waitForLoadState timed out".into()));
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(80)) => {}
                    }
                }
            }
            "waitForDomSettle" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let opts = params.get("options").cloned().unwrap_or(json!({}));
                self.call_page_agent(&tab.target_id, "waitForDomSettle", json!([opts]), true)
                    .await
            }
            "waitForSelector" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let opts = params.get("options").cloned().unwrap_or(json!({}));
                let res = self
                    .call_page_agent(
                        &tab.target_id,
                        "waitForSelector",
                        json!([chain, opts]),
                        true,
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
                    .unwrap_or(10_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    let (url, _) = self.refresh_tab_meta(&tab.target_id).await;
                    if url_matches_pattern(&url, &pattern) {
                        return Ok(Value::String(url));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(BrowserError::Timeout(format!(
                            "waitForURL timed out (current: {url})"
                        )));
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }
            }
            "waitForTimeout" => {
                let ms = params
                    .get("ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(30_000);
                tokio::select! {
                    _ = cancel.cancelled() => Err(BrowserError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => Ok(Value::Null),
                }
            }
            "setViewportSize" => {
                let width = params.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
                let height = params.get("height").and_then(Value::as_u64).unwrap_or(800) as u32;
                let width = width.clamp(320, 3840);
                let height = height.clamp(240, 2160);
                *self.viewport.lock() = (width, height);
                let tab = self.resolve_tab(target_id_opt)?;
                self.cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Emulation.setDeviceMetricsOverride",
                        json!({
                            "width": width,
                            "height": height,
                            "deviceScaleFactor": 1,
                            "mobile": false,
                        }),
                    )
                    .await?;
                self.broadcast_state();
                Ok(json!({"width": width, "height": height}))
            }
            "click" | "dblclick" | "hover" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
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
                    .call_page_agent(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!([{"quietMs": 80, "timeoutMs": 1500}]),
                        true,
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
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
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
                    .call_page_agent(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!([{"quietMs": 80, "timeoutMs": 1000}]),
                        true,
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
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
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
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
                let (cx, cy, rect) = target_center_and_rect(&target);
                self.emit_action_hint(CursorState::Typing, format!("Pressing {key}"), Some(rect));
                self.cdp_mouse_move(&tab.cdp_session_id, cx, cy).await?;
                self.cdp_mouse_click(&tab.cdp_session_id, cx, cy, 1).await?;
                self.cdp_press_key(&tab.cdp_session_id, key).await?;
                let _ = self
                    .call_page_agent(
                        &tab.target_id,
                        "waitForDomSettle",
                        json!([{"quietMs": 80, "timeoutMs": 1200}]),
                        true,
                    )
                    .await;
                Ok(Value::Null)
            }
            "selectOption" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let chain = params.get("chain").cloned().unwrap_or(json!([]));
                let values = params.get("values").cloned().unwrap_or(json!([]));
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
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
                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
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
                let validated = upload_guard.validate(&raw_files)?;
                let browser_paths: Vec<String> = validated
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

                let target = self.resolve_locator_target(&tab.target_id, chain).await?;
                let (_, _, rect) = target_center_and_rect(&target);
                let ref_id = target
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.emit_action_hint(CursorState::Clicking, "Uploading file(s)", Some(rect));

                let token = uuid::Uuid::now_v7().to_string();
                let marked = self
                    .call_page_agent(
                        &tab.target_id,
                        "markElementForUpload",
                        json!([ref_id, token]),
                        false,
                    )
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if !marked {
                    return Err(BrowserError::Page {
                        code: "E_NOT_FOUND".into(),
                        message: "File input element detached".into(),
                    });
                }
                let doc = self
                    .cdp
                    .call_session(&tab.cdp_session_id, "DOM.getDocument", json!({"depth": 0}))
                    .await?;
                let root_node_id = doc
                    .pointer("/root/nodeId")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let queried = self
                    .cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "DOM.querySelector",
                        json!({
                            "nodeId": root_node_id,
                            "selector": format!("[data-moc-upload-target=\"{token}\"]"),
                        }),
                    )
                    .await;
                let _ = self
                    .call_page_agent(&tab.target_id, "clearUploadMarker", json!([token]), false)
                    .await;
                let node_id = queried?
                    .get("nodeId")
                    .and_then(Value::as_i64)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| BrowserError::Page {
                        code: "E_NOT_FOUND".into(),
                        message: "Could not resolve DOM node for file input (shadow DOM file inputs must be in main document)".into(),
                    })?;
                self.cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "DOM.setFileInputFiles",
                        json!({"nodeId": node_id, "files": browser_paths}),
                    )
                    .await?;
                Ok(json!({"uploaded": browser_paths.len()}))
            }
            "mouse" => {
                let tab = self.resolve_tab(target_id_opt)?;
                let action = params
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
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
                        self.emit_action_hint(CursorState::Scrolling, "Scrolling page", None);
                        self.cdp
                            .call_session(
                                &tab.cdp_session_id,
                                "Input.dispatchMouseEvent",
                                json!({"type": "mouseWheel", "x": 640, "y": 400, "deltaX": dx, "deltaY": dy}),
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
                let resp = self
                    .cdp
                    .call_session(
                        &tab.cdp_session_id,
                        "Runtime.evaluate",
                        json!({
                            "expression": eval_expr,
                            "returnByValue": true,
                            "awaitPromise": true,
                        }),
                    )
                    .await?;
                if let Some(exc) = resp.get("exceptionDetails") {
                    let msg = exc
                        .pointer("/exception/description")
                        .or_else(|| exc.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("page.evaluate threw an exception");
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

    async fn resolve_locator_target(
        &self,
        target_id: &str,
        chain: Value,
    ) -> Result<Value, BrowserError> {
        let res = self
            .call_page_agent(
                target_id,
                "resolveTarget",
                json!([chain, {"scroll": true}]),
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

    async fn wait_load_event(
        &self,
        cdp_session_id: &str,
        events: &mut broadcast::Receiver<CdpEvent>,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserError> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BrowserError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => return Ok(()),
                ev = events.recv() => match ev {
                    Ok(ev) if ev.session_id.as_deref() == Some(cdp_session_id)
                        && matches!(ev.method.as_str(), "Page.loadEventFired" | "Page.frameStoppedLoading") => {
                        return Ok(());
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }

    async fn cdp_mouse_move(&self, sid: &str, x: f64, y: f64) -> Result<(), BrowserError> {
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

    async fn cdp_press_key(&self, sid: &str, key: &str) -> Result<(), BrowserError> {
        let (norm_key, code, vk, text) = map_key_spec(key);
        let mut down = json!({
            "type": "keyDown",
            "key": norm_key,
            "code": code,
            "windowsVirtualKeyCode": vk,
        });
        if let Some(t) = text {
            down["text"] = json!(t);
        }
        self.cdp
            .call_session(sid, "Input.dispatchKeyEvent", down)
            .await?;
        self.cdp
            .call_session(
                sid,
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": norm_key,
                    "code": code,
                    "windowsVirtualKeyCode": vk,
                }),
            )
            .await?;
        Ok(())
    }

    async fn close_tab(&self, target_id: &str) -> Result<(), BrowserError> {
        let removed = {
            let mut tabs = self.tabs.lock();
            tabs.iter()
                .position(|t| t.target_id == target_id)
                .map(|idx| tabs.remove(idx))
        };
        if let Some(tab) = removed {
            let _ = self
                .cdp
                .call("Target.closeTarget", json!({"targetId": tab.target_id}))
                .await;
            let next_active = self.tabs.lock().first().map(|t| t.target_id.clone());
            *self.active_target.lock() = next_active.unwrap_or_default();
            self.broadcast_state();
        }
        Ok(())
    }

    /// 关闭当前会话的全部标签页与独立 `BrowserContext`（ephemeral 模式）。
    pub async fn close_all(&self) {
        if let Some(task) = self.event_task.lock().take() {
            task.abort();
        }
        let tabs: Vec<TabState> = std::mem::take(&mut *self.tabs.lock());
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

fn url_matches_pattern(url: &str, pattern: &Value) -> bool {
    if let Some(s) = pattern.as_str() {
        if let Some(prefix) = s.strip_suffix('*') {
            url.starts_with(prefix) || url.contains(prefix)
        } else {
            url == s || url.contains(s)
        }
    } else if let Some(re_src) = pattern.get("__regex").and_then(Value::as_str) {
        // 轻量通配/子串兜底，避免引入额外 regex 依赖
        let cleaned = re_src.trim_matches(['^', '$']);
        url.contains(cleaned)
    } else {
        false
    }
}

fn map_key_spec(key: &str) -> (&str, String, i64, Option<String>) {
    match key {
        "Enter" => ("Enter", "Enter".into(), 13, Some("\r".into())),
        "Tab" => ("Tab", "Tab".into(), 9, None),
        "Escape" => ("Escape", "Escape".into(), 27, None),
        "Backspace" => ("Backspace", "Backspace".into(), 8, None),
        "Delete" => ("Delete", "Delete".into(), 46, None),
        "ArrowUp" => ("ArrowUp", "ArrowUp".into(), 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown".into(), 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft".into(), 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight".into(), 39, None),
        "Home" => ("Home", "Home".into(), 36, None),
        "End" => ("End", "End".into(), 35, None),
        "PageUp" => ("PageUp", "PageUp".into(), 33, None),
        "PageDown" => ("PageDown", "PageDown".into(), 34, None),
        "Space" | " " => (" ", "Space".into(), 32, Some(" ".into())),
        other => {
            let vk = other
                .chars()
                .next()
                .map(|c| c.to_ascii_uppercase() as i64)
                .unwrap_or(0);
            let text = (other.chars().count() == 1).then(|| other.to_owned());
            (
                other,
                format!("Key{}", other.to_ascii_uppercase()),
                vk,
                text,
            )
        }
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
                        .send(json!({"id": req["id"], "result": result}).to_string())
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
                1280,
                800,
                manager_events,
            )
            .await
            .unwrap();
            let enabled = observed.recv().await.unwrap();
            assert_eq!(enabled["method"], "Fetch.enable");
            assert_eq!(enabled["params"]["patterns"][0]["requestStage"], "Request");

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
}
