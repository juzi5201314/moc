//! 只挂到本机监听器。订阅只发公开状态，单次票据只出现在生成它的 POST 响应中。

use axum::extract::rejection::JsonRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{Error, Remote, Start};
use crate::{AppState, local_request};

pub(crate) fn management(remote: Remote, state: AppState) -> Router<AppState> {
    Router::new()
        .route("/remote", post(act))
        .route("/remote/ws", get(subscribe))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(from_fn(local_only))
        .with_state((remote, state))
}

async fn local_only(request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !local_request(headers) || headers.get_all(header::ORIGIN).iter().count() != 1 {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Inspect,
    StartQuick,
    StartStandard {
        domain: String,
        port: u16,
        token: Option<String>,
        remember: bool,
    },
    Stop {
        id: u64,
    },
    Pair {
        id: u64,
        remember: bool,
    },
    Revoke {
        device: Option<String>,
    },
    Forget,
}

#[derive(Default, Serialize)]
struct Reply {
    started: Option<u64>,
    pairing: Option<super::auth::Pairing>,
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Busy => StatusCode::CONFLICT,
            Self::Storage => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        };
        (status, Json(self)).into_response()
    }
}

async fn act(
    State((remote, app)): State<(Remote, AppState)>,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Json<Reply>, Error> {
    let Json(action) = body.map_err(|_| Error::Invalid)?;
    let mut reply = Reply::default();
    match action {
        Action::Inspect => remote.inspect().await?,
        Action::StartQuick => reply.started = Some(remote.start(app, Start::Quick).await?),
        Action::StartStandard {
            domain,
            port,
            token,
            remember,
        } => {
            reply.started = Some(
                remote
                    .start(
                        app,
                        Start::Standard {
                            domain,
                            port,
                            token,
                            remember,
                        },
                    )
                    .await?,
            );
        }
        Action::Stop { id } => remote.stop(id).await?,
        Action::Pair { id, remember } => reply.pairing = Some(remote.pair(id, remember).await?),
        Action::Revoke { device } => remote.revoke(device.as_deref()).await?,
        Action::Forget => remote.forget().await?,
    }
    Ok(Json(reply))
}

async fn subscribe(
    ws: WebSocketUpgrade,
    State((remote, _)): State<(Remote, AppState)>,
) -> Response {
    ws.on_upgrade(move |socket| stream(socket, remote))
}

async fn stream(mut socket: WebSocket, remote: Remote) {
    let mut changes = remote.changes.subscribe();
    loop {
        changes.borrow_and_update();
        let snapshot = remote.snapshot().await;
        let json = serde_json::to_string(&snapshot).expect("远程访问状态可序列化");
        if socket.send(Message::Text(json.into())).await.is_err() {
            break;
        }
        tokio::select! {
            _ = remote.shutdown.cancelled() => break,
            _ = changes.changed() => {}
            frame = socket.recv() => {
                if !matches!(frame, Some(Ok(Message::Ping(_) | Message::Pong(_)))) { break; }
            }
        }
    }
}
