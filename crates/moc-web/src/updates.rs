//! Web 进程级更新接口。与 PTY 一样由入口统一鉴权，不把可执行文件操作开放给会话 RPC。

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::Response;
use moc_shared::update::{Phase, ReleaseNote, UpdateService, UpdateStatus};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::AppState;

#[derive(Clone)]
pub(super) struct Updates {
    pub service: Arc<dyn UpdateService>,
    pub restart: CancellationToken,
    /// 重启前等待中的 HTTP 写操作（特别是创建终端、生图）不能与空闲检查交错。
    pub writes: Arc<tokio::sync::RwLock<()>>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize)]
struct Activity {
    active: usize,
    jobs: usize,
    terminals: usize,
}

#[derive(Serialize)]
struct Snapshot {
    #[serde(flatten)]
    status: UpdateStatus,
    #[serde(flatten)]
    activity: Activity,
    restarting: bool,
}

pub(super) async fn subscribe(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    axum::Extension(cancel): axum::Extension<CancellationToken>,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        cancel.run_until_cancelled(stream(socket, state)).await;
    })
}

async fn stream(mut socket: WebSocket, state: AppState) {
    let mut rx = state.updates.service.subscribe();
    let mut last = None;
    loop {
        let changed = rx.has_changed().unwrap_or(false);
        let status = rx.borrow_and_update().clone();
        let ready = status.phase == Phase::Ready;
        let activity = if ready {
            let (operations, jobs) = state.core.restart_activity(None).await;
            Activity {
                active: operations + state.image_playground.active_count(),
                jobs,
                terminals: state.terminals.live_count(),
            }
        } else {
            Activity::default()
        };
        let restarting = state.updates.restart.is_cancelled();
        if last != Some(activity) || changed || restarting {
            let snapshot = Snapshot {
                status,
                activity,
                restarting,
            };
            let Ok(json) = serde_json::to_string(&snapshot) else {
                break;
            };
            if socket.send(Message::Text(json.into())).await.is_err() || restarting {
                break;
            }
            last = Some(activity);
        }
        tokio::select! {
            result = rx.changed() => {
                if result.is_err() { break; }
                last = None;
            }
            _ = state.updates.restart.cancelled() => {}
            _ = tokio::time::sleep(Duration::from_secs(1)), if ready => {}
            frame = socket.recv() => {
                if !matches!(frame, Some(Ok(Message::Ping(_) | Message::Pong(_)))) { break; }
            }
        }
    }
}

pub(super) async fn notes(State(state): State<AppState>) -> Json<Arc<[ReleaseNote]>> {
    let rx = state.updates.service.subscribe();
    Json(rx.borrow().notes.clone())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Check,
    Install {
        target: String,
    },
    AutoCheck {
        enabled: bool,
    },
    Restart {
        target: String,
        terminals: usize,
        jobs: usize,
    },
}

pub(super) async fn act(State(state): State<AppState>, Json(action): Json<Action>) -> StatusCode {
    let service = &state.updates.service;
    let rx = service.subscribe();
    let status = rx.borrow().clone();
    if status.phase == Phase::Unavailable || state.updates.restart.is_cancelled() {
        return StatusCode::CONFLICT;
    }
    let accepted = match action {
        Action::Check => service.check(),
        Action::Install { target } => service.install(&target),
        Action::AutoCheck { enabled } => {
            if service.set_auto_check(enabled).is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
            true
        }
        Action::Restart {
            target,
            terminals,
            jobs,
        } => {
            let Ok(_guard) = state.updates.writes.try_write() else {
                return StatusCode::CONFLICT;
            };
            if status.phase != Phase::Ready
                || status.target.as_deref() != Some(target.as_str())
                || state.terminals.live_count() > terminals
                || state.image_playground.active_count() != 0
            {
                return StatusCode::CONFLICT;
            }
            // 在服务端重新检查并原子地关闭准入，不能信任发起重启的单个页面看到的忙闲状态。
            let (active, live_jobs) = state.core.restart_activity(Some(jobs)).await;
            if active != 0 || live_jobs > jobs {
                return StatusCode::CONFLICT;
            }
            state.updates.restart.cancel();
            true
        }
    };
    if accepted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::CONFLICT
    }
}
