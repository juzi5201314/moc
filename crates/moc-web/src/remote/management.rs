//! 仅已登录的本机浏览器可管理远程访问，带凭据的链接只通过 POST 返回。

use axum::extract::rejection::JsonRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::gateway::Entry;
use super::{Error, Remote, Start};

pub(crate) fn management<S: Clone + Send + Sync + 'static>(remote: Remote) -> Router<S> {
    Router::new()
        .route("/remote", post(act))
        .route("/remote/ws", get(subscribe))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(from_fn(local_only))
        .with_state(remote)
}

async fn local_only(
    axum::Extension(entry): axum::Extension<Entry>,
    request: Request,
    next: Next,
) -> Response {
    // 外层已校验来源；管理操作即使在本机也不允许省略 Origin。
    if !matches!(entry, Entry::Local(_)) || !request.headers().contains_key(header::ORIGIN) {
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
        domain: Option<String>,
        token: Option<String>,
        #[serde(default)]
        auto_start: bool,
    },
    VerifyStandard {
        id: u64,
        domain: String,
        auto_start: bool,
    },
    Stop {
        id: u64,
    },
    Pair {
        id: u64,
    },
    TunnelDecide {
        id: String,
        allow: bool,
    },
    Revoke {
        device: Option<String>,
    },
    Forget,
    Rename {
        device: String,
        name: String,
    },
    DirectEnable {
        enabled: bool,
    },
    DirectLan {
        lan: bool,
    },
    DirectAddress {
        address: Option<String>,
        proxy: Option<std::net::Ipv4Addr>,
    },
    DirectConfirm {
        address: String,
    },
    DirectLink,
    DirectDecide {
        id: String,
        allow: bool,
    },
    DirectRevoke {
        device: Option<String>,
    },
    DirectRename {
        device: String,
        name: String,
    },
}

#[derive(Default, Serialize)]
struct Reply {
    started: Option<u64>,
    pairing: Option<super::auth::Pairing>,
    direct: Option<super::direct::Credentials>,
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Busy => StatusCode::CONFLICT,
            Self::Storage | Self::Bind => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        };
        (status, Json(self)).into_response()
    }
}

async fn act(
    State(remote): State<Remote>,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Json<Reply>, Error> {
    let Json(action) = body.map_err(|_| Error::Invalid)?;
    let mut reply = Reply::default();
    match action {
        Action::Inspect => remote.inspect().await?,
        Action::StartQuick => reply.started = Some(remote.start(Start::Quick).await?),
        Action::StartStandard {
            domain,
            token,
            auto_start,
        } => {
            reply.started = Some(
                remote
                    .start(Start::Standard {
                        domain,
                        token,
                        auto_start,
                    })
                    .await?,
            );
        }
        Action::VerifyStandard {
            id,
            domain,
            auto_start,
        } => {
            remote.verify_standard(id, &domain, auto_start).await?;
        }
        Action::Stop { id } => remote.stop(id).await?,
        Action::Pair { id } => reply.pairing = Some(remote.pair(id).await?),
        Action::Revoke { device } => remote.revoke(device.as_deref()).await?,
        Action::Forget => remote.forget().await?,
        Action::Rename { device, name } => remote.rename(&device, &name).await?,
        Action::DirectEnable { enabled } => remote.set_network(Some(enabled), None).await?,
        Action::DirectLan { lan } => remote.set_network(None, Some(lan)).await?,
        Action::DirectAddress { address, proxy } => remote
            .direct
            .lock()
            .await
            .address(address.as_deref(), proxy)?,
        Action::DirectConfirm { address } => remote.direct.lock().await.confirm(&address)?,
        Action::DirectLink => reply.direct = Some(remote.direct.lock().await.credentials()?),
        Action::DirectDecide { id, allow } => {
            remote.direct.lock().await.approvals.decide(&id, allow)?
        }
        Action::TunnelDecide { id, allow } => {
            let mut inner = remote.inner.lock().await;
            let active = inner
                .active
                .as_mut()
                .filter(|a| !a.stop.is_cancelled())
                .ok_or(Error::Busy)?;
            active.approvals.decide(&id, allow)?;
        }
        Action::DirectRevoke { device } => remote.direct.lock().await.revoke(device.as_deref())?,
        Action::DirectRename { device, name } => {
            remote.direct.lock().await.rename(&device, &name)?
        }
    }
    Ok(Json(reply))
}

async fn subscribe(ws: WebSocketUpgrade, State(remote): State<Remote>) -> Response {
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
