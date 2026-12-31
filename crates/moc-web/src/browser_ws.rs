//! `/browser/{session_id}/ws`：浏览器实时 Screencast 二进制推流与人工接管输入通道，
//! 以及 `/browser/{session_id}/downloads/{download_id}` 浏览器下载产物安全回传端点。
//!
//! 传输约定：
//! - 服务端 → 客户端：
//!   - Binary 帧：`[u64 frame_id BE][u16 viewport_w BE][u16 viewport_h BE][u16 generation BE][u16 flags BE][JPEG 原始字节]`（16 字节帧头，零 Base64 膨胀）；
//!   - Text 帧：`state` / `action_hint` / `logs` / `console` / `network_error` / `network_request` /
//!     `css_cursor` / `dialog_open` / `dialog_closed` / `file_chooser` / `file_chooser_closed` /
//!     `download` / `downloads` / `context_menu` / `find_result` / `inspect_hover` /
//!     `inspect_picked` / `screenshot_captured` / `site_data_cleared` / `clipboard` / `error`。
//! - 客户端 → 服务端（Text JSON）：
//!   - `ack` / `viewport_hint` / `set_viewport` / `control` / `launch` / `tab` / `mouse` / `key` /
//!     `insert_text` / `copy` / `navigate` / `history` / `clear_logs` / `dialog_response` /
//!     `file_chooser_response` / `clear_site_data` / `find` / `clear_find` / `context_menu_query` /
//!     `inspect` / `capture_screenshot`。

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use moc_browser::page_session::ScreencastSubscription;
use moc_browser::{
    BrowserManager, HumanKeyEvent, HumanMouseEvent, ManagerEvent, ScreencastEvent, UploadGuard,
};
use serde::Deserialize;
use serde_json::json;

use crate::AppState;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Launch {
        url: Option<String>,
    },
    Tab {
        action: String,
        target_id: Option<String>,
        url: Option<String>,
    },
    SetViewport {
        width: u32,
        height: u32,
        #[serde(default)]
        mobile: bool,
        #[serde(default)]
        dpr: Option<f64>,
    },
    ClearLogs,
    Copy {
        #[serde(default)]
        cut: bool,
    },
    Ack {
        frame_id: u64,
    },
    ViewportHint {
        max_width: u32,
        max_height: u32,
        #[serde(default)]
        dpr: Option<f64>,
    },
    Control {
        action: String,
    },
    Mouse {
        kind: String,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        buttons: i64,
        #[serde(default = "default_click_count")]
        click_count: i64,
        #[serde(default)]
        delta_x: f64,
        #[serde(default)]
        delta_y: f64,
        #[serde(default)]
        modifiers: i64,
    },
    Key {
        kind: String,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key_code: Option<i64>,
        #[serde(default)]
        modifiers: i64,
        #[serde(default)]
        repeat: bool,
    },
    InsertText {
        text: String,
    },
    Navigate {
        url: String,
    },
    History {
        action: String,
    },
    DialogResponse {
        #[serde(default)]
        id: Option<String>,
        accept: bool,
        #[serde(default)]
        prompt_text: Option<String>,
    },
    FileChooserResponse {
        #[serde(default)]
        chooser_id: Option<String>,
        #[serde(default)]
        paths: Vec<String>,
    },
    ClearSiteData {
        origin: String,
    },
    Find {
        query: String,
        #[serde(default = "default_true")]
        forward: bool,
        #[serde(default)]
        match_case: bool,
    },
    ClearFind,
    ContextMenuQuery {
        x: f64,
        y: f64,
    },
    Inspect {
        action: String,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
    },
    CaptureScreenshot,
}

fn default_click_count() -> i64 {
    1
}

fn default_true() -> bool {
    true
}

/// WebSocket 升级入口：校验同源后按根会话 ID 挂载浏览器流。
pub async fn attach(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    axum::Extension(cancel): axum::Extension<tokio_util::sync::CancellationToken>,
    ws: WebSocketUpgrade,
) -> Response {
    let root_id = state.core.root_session_id(&session_id).await;
    let core = Arc::clone(&state.core);
    ws.on_upgrade(move |socket| async move {
        cancel
            .run_until_cancelled(serve(socket, core, root_id))
            .await;
    })
}

/// 中间件已核验令牌与 Origin；此处额外要求本机入口，不向画面订阅者发布任何消息。
pub async fn personal(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    axum::Extension(entry): axum::Extension<crate::remote::gateway::Entry>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !matches!(entry, crate::remote::gateway::Entry::Local(_)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let core = state.core;
    let root = core.root_session_id(&id).await;
    if root != id || core.read_access(&root).await.is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let origin = origin.to_owned();
    ws.max_message_size(8192)
        .on_upgrade(move |socket| serve_personal(socket, core, root, origin))
}

async fn serve_personal(
    socket: WebSocket,
    core: Arc<dyn moc_web_host::WebHost>,
    root: String,
    origin: String,
) {
    let cfg = core.session_browser_config(&root).await;
    let mut control = core
        .browser_manager()
        .borrow_control(&root, cfg.clone(), Some(origin));
    let (mut tx, mut rx) = socket.split();
    let (commands, mut input) = tokio::sync::mpsc::channel(8);
    // 即使 CDP 正在截图或等待页面响应，也要及时观察到控制端离开。原生 Pong 不依赖前台计时器。
    let reader = async {
        while let Ok(Some(Ok(msg))) =
            tokio::time::timeout(std::time::Duration::from_secs(15), rx.next()).await
        {
            match msg {
                Message::Text(raw) => {
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                        break;
                    };
                    if commands.try_send(v).is_err() {
                        break;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {}
                _ => break,
            }
        }
    };
    let worker = async {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(700));
        let mut ping = tokio::time::interval(std::time::Duration::from_secs(4));
        loop {
            let reply = tokio::select! {
                Some(v)=input.recv()=>{
                    if core.session_browser_config(&root).await!=cfg || core.read_access(&root).await.is_err(){break}
                    control.command(v).await.map(Some)
                },
                _=ping.tick()=>{
                    if tx.send(Message::Ping(Bytes::new())).await.is_err(){break}
                    continue;
                }
                _=interval.tick()=>control.poll().await,
            };
            let value = match reply {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(e) => json!({"type":"error","code":e.code()}),
            };
            if tx
                .send(Message::Text(value.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    };
    tokio::select! {biased; _=reader=>{},_=worker=>{}}
    control.disconnect().await;
}

/// 已完成浏览器下载产物安全回传端点（仅允许访问所属根会话 `browser/downloads/` 目录内文件）。
pub async fn download_file(
    State(state): State<AppState>,
    AxumPath((session_id, download_id)): AxumPath<(String, String)>,
) -> Response {
    let root_id = state.core.root_session_id(&session_id).await;
    let Ok(_access) = state.core.read_access(&root_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let manager = state.core.browser_manager();
    let Some(session) = manager.get_session(&root_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((path, filename)) = session.resolve_download_file(&download_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ascii_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_ascii = if ascii_name.is_empty() {
        "download".to_owned()
    } else {
        ascii_name
    };
    let disposition = format!("attachment; filename=\"{safe_ascii}\"");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (StatusCode::OK, headers, bytes).into_response()
}

async fn send_json(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    val: serde_json::Value,
) -> bool {
    tx.send(Message::Text(val.to_string().into())).await.is_ok()
}

async fn send_state(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    root_id: &str,
    state: moc_browser::BrowserStateSnapshot,
    headless: bool,
) -> bool {
    let dto = moc_web_host::browser_dto::map_state_snapshot(root_id.to_owned(), state, headless);
    send_json(tx, json!({ "type": "state", "state": dto })).await
}

async fn send_hint(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    root_id: &str,
    hint: moc_browser::ActionHint,
) -> bool {
    let dto = moc_web_host::browser_dto::map_action_hint(root_id.to_owned(), hint);
    send_json(tx, json!({ "type": "action_hint", "hint": dto })).await
}

/// 编码 16 字节大端帧头 + JPEG 负载：`[frame_id:u64][w:u16][h:u16][generation:u16][flags:u16][jpeg]`。
async fn send_frame(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    frame_id: u64,
    width: u32,
    height: u32,
    generation: u16,
    flags: u16,
    jpeg: Bytes,
) -> bool {
    let mut buf = Vec::with_capacity(16 + jpeg.len());
    buf.extend_from_slice(&frame_id.to_be_bytes());
    buf.extend_from_slice(&(width.min(u16::MAX as u32) as u16).to_be_bytes());
    buf.extend_from_slice(&(height.min(u16::MAX as u32) as u16).to_be_bytes());
    buf.extend_from_slice(&generation.to_be_bytes());
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&jpeg);
    tx.send(Message::Binary(Bytes::from(buf))).await.is_ok()
}

async fn send_error(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    message: impl Into<String>,
) -> bool {
    send_json(tx, json!({ "type": "error", "message": message.into() })).await
}

async fn flush_subscription_init(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    sub: &mut ScreencastSubscription,
) -> bool {
    if !sub.initial_downloads.is_empty() {
        let entries = std::mem::take(&mut sub.initial_downloads);
        if !send_json(tx, json!({ "type": "downloads", "entries": entries })).await {
            return false;
        }
    }
    if !sub.initial_css_cursor.is_empty() && sub.initial_css_cursor != "default" {
        let cur = std::mem::take(&mut sub.initial_css_cursor);
        if !send_json(tx, json!({ "type": "css_cursor", "cursor": cur })).await {
            return false;
        }
    }
    if let Some(dialog) = sub.initial_dialog.take()
        && !send_json(tx, json!({ "type": "dialog_open", "dialog": dialog })).await
    {
        return false;
    }
    if let Some(chooser) = sub.initial_file_chooser.take()
        && !send_json(tx, json!({ "type": "file_chooser", "chooser": chooser })).await
    {
        return false;
    }
    true
}

async fn next_sub_event(sub: &mut Option<ScreencastSubscription>) -> Option<ScreencastEvent> {
    match sub {
        Some(active) => loop {
            if let Some(logs) = active.initial_logs.take() {
                return Some(logs);
            }
            if let Some((target_id, jpeg, width, height, generation)) = active.initial_frame.take()
            {
                return Some(ScreencastEvent::Frame {
                    target_id,
                    frame_id: 0,
                    jpeg,
                    width,
                    height,
                    generation,
                    flags: 1,
                });
            }
            match active.rx.recv().await {
                Ok(ev) => return Some(ev),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        },
        None => std::future::pending().await,
    }
}

async fn effective_headless(
    core: &dyn moc_web_host::WebHost,
    manager: &BrowserManager,
    root_id: &str,
) -> bool {
    if let Some(headless) = manager.session_headless(root_id).await {
        return headless;
    }
    core.session_browser_config(root_id).await.headless
}

async fn ensure_download_dir_configured(
    core: &dyn moc_web_host::WebHost,
    session: &moc_browser::BrowserSession,
    root_id: &str,
) {
    if let Ok(dir) = core.session_browser_dir(root_id).await {
        let _ = session.set_download_dir(dir.join("downloads")).await;
    }
}

async fn serve(socket: WebSocket, core: Arc<dyn moc_web_host::WebHost>, root_id: String) {
    let manager = core.browser_manager();
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut manager_rx = manager.subscribe_events();
    let mut max_width: Option<u32> = None;
    let mut max_height: Option<u32> = None;
    let mut client_dpr: Option<f64> = None;

    // 连接建立即下发当前会话快照（非活跃时使用所属项目的有效视口与 headless 默认值）。
    let project_cfg = core.session_browser_config(&root_id).await;
    let initial = manager
        .session_state_with_defaults(&root_id, &project_cfg)
        .await;
    let headless = manager
        .session_headless(&root_id)
        .await
        .unwrap_or(project_cfg.headless);
    if !send_state(&mut ws_tx, &root_id, initial, headless).await {
        return;
    }

    if let Some(session) = manager.get_session(&root_id).await {
        ensure_download_dir_configured(core.as_ref(), &session, &root_id).await;
    }

    let mut sub = manager
        .subscribe_screencast(&root_id, max_width, max_height)
        .await;
    if let Some(active_sub) = sub.as_mut()
        && !flush_subscription_init(&mut ws_tx, active_sub).await
    {
        return;
    }

    loop {
        tokio::select! {
            sub_ev = next_sub_event(&mut sub) => {
                match sub_ev {
                    Some(ScreencastEvent::Frame { target_id, frame_id, jpeg, width, height, generation, flags }) => {
                        if let Some(session) = manager.get_session(&root_id).await
                            && !session.state_snapshot().tabs.iter().any(|tab| tab.id == target_id && tab.active) {
                            session.ack_screencast_frame(frame_id).await;
                            continue;
                        }
                        if !send_frame(&mut ws_tx, frame_id, width, height, generation, flags, jpeg).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::State(state)) => {
                        let active = state.active;
                        let headless = effective_headless(core.as_ref(), &manager, &root_id).await;
                        if !send_state(&mut ws_tx, &root_id, state, headless).await {
                            break;
                        }
                        if !active {
                            sub = None;
                        }
                    }
                    Some(ScreencastEvent::Logs { console, network, requests }) => {
                        if !send_json(&mut ws_tx, json!({"type": "logs", "console": console, "network": network, "requests": requests})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::Console(entry)) => {
                        if !send_json(&mut ws_tx, json!({"type": "console", "entry": entry})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::NetworkError(entry)) => {
                        if !send_json(&mut ws_tx, json!({"type": "network_error", "entry": entry})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::NetworkRequest(entry)) => {
                        if !send_json(&mut ws_tx, json!({"type": "network_request", "entry": entry})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::CssCursor(cursor)) => {
                        if !send_json(&mut ws_tx, json!({"type": "css_cursor", "cursor": cursor})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::DialogOpened(dialog)) => {
                        if !send_json(&mut ws_tx, json!({"type": "dialog_open", "dialog": dialog})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::DialogClosed { id }) => {
                        if !send_json(&mut ws_tx, json!({"type": "dialog_closed", "id": id})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::FileChooserOpened(chooser)) => {
                        if !send_json(&mut ws_tx, json!({"type": "file_chooser", "chooser": chooser})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::FileChooserClosed { chooser_id }) => {
                        if !send_json(&mut ws_tx, json!({"type": "file_chooser_closed", "chooser_id": chooser_id})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::Download(entry)) => {
                        if !send_json(&mut ws_tx, json!({"type": "download", "entry": entry})).await {
                            break;
                        }
                    }
                    Some(ScreencastEvent::ActionHint(hint)) => {
                        if !send_hint(&mut ws_tx, &root_id, hint).await {
                            break;
                        }
                    }
                    None => {
                        sub = None;
                    }
                }
            }
            mgr_ev = manager_rx.recv() => {
                match mgr_ev {
                    Ok(ManagerEvent::StateChanged { session_id, state }) if session_id == root_id => {
                        let active = state.active;
                        let headless = effective_headless(core.as_ref(), &manager, &root_id).await;
                        if sub.is_none() {
                            if !send_state(&mut ws_tx, &root_id, state, headless).await {
                                break;
                            }
                            if active {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    ensure_download_dir_configured(core.as_ref(), &session, &root_id).await;
                                    if let (Some(w), Some(h)) = (max_width, max_height) {
                                        session.set_screencast_viewport_with_dpr(w, h, client_dpr).await;
                                    }
                                }
                                sub = manager
                                    .subscribe_screencast(&root_id, max_width, max_height)
                                    .await;
                                if let Some(active_sub) = sub.as_mut()
                                    && !flush_subscription_init(&mut ws_tx, active_sub).await
                                {
                                    break;
                                }
                            }
                        } else if !active {
                            sub = None;
                            if !send_state(&mut ws_tx, &root_id, state, headless).await {
                                break;
                            }
                        }
                    }
                    Ok(ManagerEvent::ActionHint { session_id, hint }) if session_id == root_id => {
                        if sub.is_none() && !send_hint(&mut ws_tx, &root_id, hint).await {
                            break;
                        }
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = ws_rx.next() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Text(text) => {
                        let Ok(cmd) = serde_json::from_str::<ClientMessage>(&text) else {
                            continue;
                        };
                        match cmd {
                            ClientMessage::Ack { frame_id } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    session.ack_screencast_frame(frame_id).await;
                                }
                            }
                            ClientMessage::ViewportHint { max_width: w, max_height: h, dpr } => {
                                max_width = Some(w.clamp(320, 2560));
                                max_height = Some(h.clamp(240, 1600));
                                if let Some(d) = dpr {
                                    client_dpr = Some(d.clamp(1.0, 2.0));
                                }
                                if let Some(session) = manager.get_session(&root_id).await {
                                    session.set_screencast_viewport_with_dpr(
                                        max_width.unwrap(),
                                        max_height.unwrap(),
                                        client_dpr,
                                    ).await;
                                }
                            }
                            ClientMessage::Launch { url } => {
                                let config = core.session_browser_config(&root_id).await;
                                let result = async {
                                    let session = manager.ensure_session(&root_id, config).await?;
                                    ensure_download_dir_configured(core.as_ref(), &session, &root_id).await;
                                    if let (Some(w), Some(h)) = (max_width, max_height) {
                                        session.set_screencast_viewport_with_dpr(w, h, client_dpr).await;
                                    }
                                    if let Some(url) = url.as_deref().filter(|url| !url.trim().is_empty()) {
                                        session.human_navigate_ws(url).await?;
                                    }
                                    Ok::<_, moc_browser::BrowserError>(())
                                }.await;
                                if let Err(error) = result { send_error(&mut ws_tx, error.to_string()).await; }
                            }
                            ClientMessage::Tab { action, target_id, url } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let result = match action.as_str() {
                                        "new" => session.human_new_tab(url.as_deref()).await,
                                        "switch" => session.human_switch_tab(target_id.as_deref().unwrap_or_default()).await,
                                        "close" => session.human_close_tab(target_id.as_deref().unwrap_or_default()).await,
                                        _ => Err(moc_browser::BrowserError::InvalidArgument("unknown tab action".into())),
                                    };
                                    if let Err(error) = result { send_error(&mut ws_tx, error.to_string()).await; }
                                }
                            }
                            ClientMessage::SetViewport { width, height, mobile, dpr } => {
                                if let Some(d) = dpr {
                                    client_dpr = Some(d.clamp(1.0, 2.0));
                                }
                                if let Some(session) = manager.get_session(&root_id).await
                                    && let Err(error) = session.human_set_viewport_with_dpr(width, height, mobile, client_dpr).await {
                                    send_error(&mut ws_tx, error.to_string()).await;
                                }
                            }
                            ClientMessage::Copy { cut } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_copy_selection(cut).await {
                                        Ok(text) => { let _ = send_json(&mut ws_tx, json!({"type":"clipboard", "text":text})).await; }
                                        Err(error) => { send_error(&mut ws_tx, error.to_string()).await; }
                                    }
                                }
                            }
                            ClientMessage::ClearLogs => {
                                if let Some(session) = manager.get_session(&root_id).await { session.clear_logs(); }
                                let _ = send_json(&mut ws_tx, json!({"type": "logs", "console": [], "network": [], "requests": []})).await;
                            }
                            ClientMessage::Control { action } => {
                                let project_cfg = core.session_browser_config(&root_id).await;
                                let next_state = match action.as_str() {
                                    "takeover" => match manager.get_session(&root_id).await {
                                        Some(s) => s.takeover().await,
                                        None => {
                                            manager
                                                .session_state_with_defaults(&root_id, &project_cfg)
                                                .await
                                        }
                                    },
                                    "stop_agent" => {
                                        let _ = core.stop_browser_agent(&root_id).await;
                                        match manager.get_session(&root_id).await {
                                            Some(s) => s.state_snapshot(),
                                            None => {
                                                manager
                                                    .session_state_with_defaults(&root_id, &project_cfg)
                                                    .await
                                            }
                                        }
                                    }
                                    "release" | "resume_user_pause" => {
                                        match manager.get_session(&root_id).await {
                                            Some(s) => s.release(),
                                            None => {
                                                manager
                                                    .session_state_with_defaults(
                                                        &root_id,
                                                        &project_cfg,
                                                    )
                                                    .await
                                            }
                                        }
                                    }
                                    "close" => {
                                        sub = None;
                                        let _ = manager.close_session(&root_id).await;
                                        manager
                                            .session_state_with_defaults(&root_id, &project_cfg)
                                            .await
                                    }
                                    _ => {
                                        manager
                                            .session_state_with_defaults(&root_id, &project_cfg)
                                            .await
                                    }
                                };
                                let headless = manager
                                    .session_headless(&root_id)
                                    .await
                                    .unwrap_or(project_cfg.headless);
                                if !send_state(&mut ws_tx, &root_id, next_state, headless).await {
                                    break;
                                }
                            }
                            ClientMessage::Mouse {
                                kind,
                                x,
                                y,
                                button,
                                buttons,
                                click_count,
                                delta_x,
                                delta_y,
                                modifiers,
                            } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let event = match kind.as_str() {
                                        "move" | "mouseMoved" => "move",
                                        "down" | "mousePressed" => "down",
                                        "up" | "mouseReleased" => "up",
                                        "wheel" | "mouseWheel" => "wheel",
                                        other => other,
                                    };
                                    let _ = session
                                        .human_mouse_ws(HumanMouseEvent {
                                            event: event.to_owned(),
                                            x,
                                            y,
                                            button,
                                            buttons: Some(buttons),
                                            click_count: Some(click_count),
                                            delta_x: Some(delta_x),
                                            delta_y: Some(delta_y),
                                            modifiers: Some(modifiers),
                                        })
                                        .await;
                                }
                            }
                            ClientMessage::Key {
                                kind,
                                key,
                                code,
                                text,
                                key_code,
                                modifiers,
                                repeat,
                            } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let event = match kind.as_str() {
                                        "down" | "keyDown" => "down",
                                        "up" | "keyUp" => "up",
                                        "char" => "char",
                                        other => other,
                                    };
                                    let _ = session
                                        .human_key_ws(HumanKeyEvent {
                                            event: event.to_owned(),
                                            key: key.unwrap_or_default(),
                                            code,
                                            text,
                                            key_code,
                                            modifiers: Some(modifiers),
                                            repeat,
                                        })
                                        .await;
                                }
                            }
                            ClientMessage::InsertText { text } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let _ = session.human_insert_text_ws(&text).await;
                                }
                            }
                            ClientMessage::Navigate { url } => {
                                if let Some(session) = manager.get_session(&root_id).await
                                    && let Err(err) = session.human_navigate_ws(&url).await
                                    && !send_error(&mut ws_tx, err.to_string()).await
                                {
                                    break;
                                }
                            }
                            ClientMessage::History { action } => {
                                if let Some(session) = manager.get_session(&root_id).await
                                    && let Err(err) = session.human_history_ws(&action).await
                                    && !send_error(&mut ws_tx, err.to_string()).await
                                {
                                    break;
                                }
                            }
                            ClientMessage::DialogResponse { id, accept, prompt_text } => {
                                if let Some(session) = manager.get_session(&root_id).await
                                    && let Err(err) = session.respond_dialog(id.as_deref(), accept, prompt_text.as_deref()).await
                                {
                                    send_error(&mut ws_tx, err.to_string()).await;
                                }
                            }
                            ClientMessage::FileChooserResponse { chooser_id, paths } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let roots = match core.session_uploads_dir(&root_id).await {
                                        Ok(dir) => vec![dir],
                                        Err(_) => Vec::new(),
                                    };
                                    let guard = UploadGuard::new(roots);
                                    if let Err(err) = session
                                        .respond_file_chooser(chooser_id.as_deref(), &paths, &guard)
                                        .await
                                    {
                                        send_error(&mut ws_tx, err.to_string()).await;
                                    }
                                }
                            }
                            ClientMessage::ClearSiteData { origin } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_clear_site_data(&origin).await {
                                        Ok(()) => {
                                            let _ = send_json(&mut ws_tx, json!({"type": "site_data_cleared", "origin": origin})).await;
                                        }
                                        Err(err) => {
                                            send_error(&mut ws_tx, err.to_string()).await;
                                        }
                                    }
                                }
                            }
                            ClientMessage::Find { query, forward, match_case } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_find_in_page(&query, forward, match_case).await {
                                        Ok(result) => {
                                            let _ = send_json(&mut ws_tx, json!({"type": "find_result", "result": result})).await;
                                        }
                                        Err(err) => {
                                            send_error(&mut ws_tx, err.to_string()).await;
                                        }
                                    }
                                }
                            }
                            ClientMessage::ClearFind => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    let _ = session.human_clear_find().await;
                                }
                            }
                            ClientMessage::ContextMenuQuery { x, y } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_context_menu_hit(x, y).await {
                                        Ok(info) => {
                                            let _ = send_json(&mut ws_tx, json!({"type": "context_menu", "info": info})).await;
                                        }
                                        Err(err) => {
                                            send_error(&mut ws_tx, err.to_string()).await;
                                        }
                                    }
                                }
                            }
                            ClientMessage::Inspect { action, x, y } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match action.as_str() {
                                        "hover" => {
                                            if let (Some(px), Some(py)) = (x, y)
                                                && let Ok(info) = session.human_inspect_hover(px, py).await
                                            {
                                                let _ = send_json(&mut ws_tx, json!({"type": "inspect_hover", "info": info})).await;
                                            }
                                        }
                                        "pick" => {
                                            if let (Some(px), Some(py)) = (x, y) {
                                                match session.human_inspect_pick(px, py).await {
                                                    Ok(info) => {
                                                        let _ = send_json(&mut ws_tx, json!({"type": "inspect_picked", "info": info})).await;
                                                    }
                                                    Err(err) => {
                                                        send_error(&mut ws_tx, err.to_string()).await;
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            ClientMessage::CaptureScreenshot => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_capture_viewport_png().await {
                                        Ok((b64, width, height, url, title)) => {
                                            let _ = send_json(
                                                &mut ws_tx,
                                                json!({
                                                    "type": "screenshot_captured",
                                                    "data_base64": b64,
                                                    "width": width,
                                                    "height": height,
                                                    "url": url,
                                                    "title": title,
                                                }),
                                            )
                                            .await;
                                        }
                                        Err(err) => {
                                            send_error(&mut ws_tx, err.to_string()).await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // 显式 drop `sub`，触发 RAII Drop guard 减少订阅计数并在无订阅者时停止 Screencast。
    drop(sub);
}
