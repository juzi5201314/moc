//! `/browser/{session_id}/ws`：浏览器实时 Screencast 二进制推流与人工接管输入通道。
//!
//! 传输约定：
//! - 服务端 → 客户端：
//!   - Binary 帧：`[8 字节大端 u64 frame_id][JPEG 原始字节]`（零 Base64 膨胀）；
//!   - Text 帧：`{"type":"state","state":...}` / `{"type":"action_hint","hint":...}` / `{"type":"error","message":...}`。
//! - 客户端 → 服务端（Text JSON）：
//!   - `ack` / `viewport_hint` / `control` / `mouse` / `key` / `insert_text` / `navigate` / `history`。

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use moc_browser::page_session::ScreencastSubscription;
use moc_browser::{BrowserManager, HumanKeyEvent, HumanMouseEvent, ManagerEvent, ScreencastEvent};
use serde::Deserialize;
use serde_json::json;

use crate::{AppState, origin_allowed};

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
}

fn default_click_count() -> i64 {
    1
}

/// WebSocket 升级入口：校验同源后按根会话 ID 挂载浏览器流。
pub async fn attach(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !origin_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let root_id = state.core.root_session_id(&session_id).await;
    let core = Arc::clone(&state.core);
    ws.on_upgrade(move |socket| serve(socket, core, root_id))
}

async fn send_state(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    root_id: &str,
    state: moc_browser::BrowserStateSnapshot,
    headless: bool,
) -> bool {
    let dto = moc_shared::browser_dto::map_state_snapshot(root_id.to_owned(), state, headless);
    let payload = json!({ "type": "state", "state": dto }).to_string();
    tx.send(Message::Text(payload.into())).await.is_ok()
}

async fn send_hint(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    root_id: &str,
    hint: moc_browser::ActionHint,
) -> bool {
    let dto = moc_shared::browser_dto::map_action_hint(root_id.to_owned(), hint);
    let payload = json!({ "type": "action_hint", "hint": dto }).to_string();
    tx.send(Message::Text(payload.into())).await.is_ok()
}

async fn send_frame(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    frame_id: u64,
    jpeg: Bytes,
) -> bool {
    let mut buf = Vec::with_capacity(8 + jpeg.len());
    buf.extend_from_slice(&frame_id.to_be_bytes());
    buf.extend_from_slice(&jpeg);
    tx.send(Message::Binary(Bytes::from(buf))).await.is_ok()
}

async fn send_error(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    message: impl Into<String>,
) -> bool {
    let payload = json!({ "type": "error", "message": message.into() }).to_string();
    tx.send(Message::Text(payload.into())).await.is_ok()
}

async fn next_sub_event(sub: &mut Option<ScreencastSubscription>) -> Option<ScreencastEvent> {
    match sub {
        Some(active) => loop {
            if let Some(logs) = active.initial_logs.take() {
                return Some(logs);
            }
            if let Some((target_id, jpeg, width, height)) = active.initial_frame.take() {
                return Some(ScreencastEvent::Frame {
                    target_id,
                    frame_id: 0,
                    jpeg,
                    width,
                    height,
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
    core: &dyn moc_shared::host::WebHost,
    manager: &BrowserManager,
    root_id: &str,
) -> bool {
    if let Some(headless) = manager.session_headless(root_id).await {
        return headless;
    }
    core.session_browser_config(root_id).await.headless
}

async fn serve(
    socket: WebSocket,
    core: Arc<dyn moc_shared::host::WebHost>,
    root_id: String,
) {
    let manager = core.browser_manager();
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut manager_rx = manager.subscribe_events();
    let mut max_width: Option<u32> = None;
    let mut max_height: Option<u32> = None;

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

    let mut sub = manager
        .subscribe_screencast(&root_id, max_width, max_height)
        .await;

    loop {
        tokio::select! {
            sub_ev = next_sub_event(&mut sub) => {
                match sub_ev {
                    Some(ScreencastEvent::Frame { target_id, frame_id, jpeg, .. }) => {
                        if let Some(session) = manager.get_session(&root_id).await
                            && !session.state_snapshot().tabs.iter().any(|tab| tab.id == target_id && tab.active) {
                            session.ack_screencast_frame(frame_id).await;
                            continue;
                        }
                        if !send_frame(&mut ws_tx, frame_id, jpeg).await {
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
                    Some(ScreencastEvent::Logs { console, network }) => {
                        if ws_tx.send(Message::Text(json!({"type": "logs", "console": console, "network": network}).to_string().into())).await.is_err() { break; }
                    }
                    Some(ScreencastEvent::Console(entry)) => {
                        if ws_tx.send(Message::Text(json!({"type": "console", "entry": entry}).to_string().into())).await.is_err() { break; }
                    }
                    Some(ScreencastEvent::NetworkError(entry)) => {
                        if ws_tx.send(Message::Text(json!({"type": "network_error", "entry": entry}).to_string().into())).await.is_err() { break; }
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
                                sub = manager
                                    .subscribe_screencast(&root_id, max_width, max_height)
                                    .await;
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
                            ClientMessage::ViewportHint { max_width: w, max_height: h } => {
                                max_width = Some(w.clamp(320, 1920));
                                max_height = Some(h.clamp(240, 1200));
                                if let Some(session) = manager.get_session(&root_id).await {
                                    session.set_screencast_viewport(
                                        max_width.unwrap(),
                                        max_height.unwrap(),
                                    ).await;
                                }
                            }
                            ClientMessage::Launch { url } => {
                                let config = core.session_browser_config(&root_id).await;
                                let result = async {
                                    let session = manager.ensure_session(&root_id, config).await?;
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
                            ClientMessage::SetViewport { width, height, mobile } => {
                                if let Some(session) = manager.get_session(&root_id).await
                                    && let Err(error) = session.human_set_viewport(width, height, mobile).await {
                                    send_error(&mut ws_tx, error.to_string()).await;
                                }
                            }
                            ClientMessage::Copy { cut } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    match session.human_copy_selection(cut).await {
                                        Ok(text) => { let _ = ws_tx.send(Message::Text(json!({"type":"clipboard", "text":text}).to_string().into())).await; }
                                        Err(error) => { send_error(&mut ws_tx, error.to_string()).await; }
                                    }
                                }
                            }
                            ClientMessage::ClearLogs => {
                                if let Some(session) = manager.get_session(&root_id).await { session.clear_logs(); }
                                let _ = ws_tx.send(Message::Text(json!({"type": "logs", "console": [], "network": []}).to_string().into())).await;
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
                                if let Some(session) = manager.get_session(&root_id).await {
                                    if let Err(err) = session.human_navigate_ws(&url).await
                                        && !send_error(&mut ws_tx, err.to_string()).await
                                    {
                                        break;
                                    }
                                }
                            }
                            ClientMessage::History { action } => {
                                if let Some(session) = manager.get_session(&root_id).await {
                                    if let Err(err) = session.human_history_ws(&action).await
                                        && !send_error(&mut ws_tx, err.to_string()).await
                                    {
                                        break;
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
