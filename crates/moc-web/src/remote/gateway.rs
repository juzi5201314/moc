//! 本机、直连和隧道共用监听器。先核对 TCP 对端与 Host，再独立校验入口凭据。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header, uri::Authority};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use futures_util::StreamExt;
use moc_i18n::t;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{Remote, auth, direct};
use crate::constant_time_eq;

pub(super) const CHECK_PATH: &str = "/.well-known/moc-remote";

pub(super) struct Gateway {
    pub domain: String,
    pub challenge: String,
    csp: HeaderValue,
}

impl Gateway {
    pub fn new(domain: String) -> Arc<Self> {
        let csp = HeaderValue::from_str(&format!("{} wss://{domain}", crate::CSP_BASE))
            .expect("已校验的域名");
        Arc::new(Self {
            domain,
            challenge: crate::generate_token(),
            csp,
        })
    }
}

#[derive(Clone)]
pub(crate) enum Entry {
    Local(Arc<str>),
    Remote {
        remote: Remote,
        id: u64,
    },
    Direct {
        remote: Remote,
        route: direct::Route,
    },
}

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn loopback(host: &str) -> bool {
    let Ok(addr) = host.parse::<Authority>() else {
        return false;
    };
    matches!(addr.host(), "127.0.0.1" | "localhost" | "[::1]")
        && !host.contains('@')
        && (host == addr.host() || addr.port_u16().is_some())
}

fn proxy_markers(headers: &HeaderMap) -> bool {
    headers.keys().any(|name| {
        let name = name.as_str();
        name.starts_with("cf-") || name.starts_with("x-forwarded-") || name == "x-real-ip"
    })
}

fn https_proxy(headers: &HeaderMap, host: &str) -> bool {
    let port = host.split_once(':').map_or("443", |(_, port)| port);
    single(headers, "x-forwarded-proto") == Some("https")
        && (!headers.contains_key("x-forwarded-host")
            || single(headers, "x-forwarded-host") == Some(host))
        && (!headers.contains_key("x-forwarded-port")
            || single(headers, "x-forwarded-port") == Some(port))
}

/// 必须包住整个路由树，包括登录页、静态资源和 SPA 回退。
pub(crate) async fn ingress(
    State((remote, token)): State<(Remote, Arc<str>)>,
    mut request: Request,
    next: Next,
) -> Response {
    let forbidden = || StatusCode::FORBIDDEN.into_response();
    let Some(ConnectInfo(peer)) = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .copied()
    else {
        return forbidden();
    };
    let headers = request.headers();
    let Some(host) = single(headers, "host") else {
        return forbidden();
    };
    if headers.contains_key("forwarded")
        || headers.keys().any(|key| {
            (key.as_str().starts_with("x-forwarded-") || key == "x-real-ip")
                && headers.get_all(key).iter().nth(1).is_some()
        })
    {
        return forbidden();
    }
    if loopback(host) {
        if !peer.ip().is_loopback() || proxy_markers(headers) {
            return forbidden();
        }
        request.extensions_mut().insert(Entry::Local(token));
        return next.run(request).await;
    }

    // 命中隧道域名后禁止回退到直连，即使验证失败或隧道仍在启动。
    let tunnel = {
        let inner = remote.inner.lock().await;
        let domain = host
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        inner.active.as_ref().and_then(|active| {
            let gate = active.gateway.as_ref()?;
            domain.eq_ignore_ascii_case(&gate.domain).then(|| {
                (
                    gate.clone(),
                    active.id,
                    active.stop.clone(),
                    active.url.is_some(),
                )
            })
        })
    };
    let path = request.uri().path();
    let widget = path == "/widget-host";
    let asset = path.starts_with("/assets/");
    let (entry, stop, csp) = if let Some((gate, id, stop, ready)) = tunnel {
        if !peer.ip().is_loopback() || host != gate.domain || !https_proxy(headers, host) {
            return forbidden();
        }
        if stop.is_cancelled() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if path == CHECK_PATH && request.method() == Method::GET {
            return (
                [(header::CACHE_CONTROL, "no-store")],
                gate.challenge.clone(),
            )
                .into_response();
        }
        if !ready {
            return StatusCode::NOT_FOUND.into_response();
        }
        (Entry::Remote { remote, id }, stop, gate.csp.clone())
    } else {
        if headers.keys().any(|key| key.as_str().starts_with("cf-")) {
            return forbidden();
        }
        let secure = proxy_markers(headers);
        if secure && !https_proxy(headers, host) {
            return forbidden();
        }
        let Some(route) = remote.direct.lock().await.route(peer.ip(), host, secure) else {
            return forbidden();
        };
        let scheme = if secure { "wss" } else { "ws" };
        let Ok(csp) = HeaderValue::from_str(&format!("{} {scheme}://{host}", crate::CSP_BASE))
        else {
            return forbidden();
        };
        let stop = route.stop.clone();
        (Entry::Direct { remote, route }, stop, csp)
    };
    if path == "/remote" || path.starts_with("/remote/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    request.extensions_mut().insert(entry);
    let mut response = tokio::select! {
        biased;
        _ = stop.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        response = next.run(request) => response,
    };
    let headers = response.headers_mut();
    if !widget {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    if !asset {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    }
    response
}

fn origin_matches(request: &Request, remote: bool) -> bool {
    let headers = request.headers();
    if headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|v| v != "same-origin" && v != "none")
    {
        return false;
    }
    if !headers.contains_key(header::ORIGIN) {
        // 本机命令行客户端可以不发 Origin，但必须持有令牌。
        return !remote
            || (matches!(*request.method(), Method::GET | Method::HEAD)
                && !headers.contains_key(header::UPGRADE));
    }
    if let Some(Entry::Direct { route, .. }) = request.extensions().get::<Entry>() {
        return single(headers, "origin") == Some(route.origin.as_str());
    }
    let scheme = if remote { "https://" } else { "http://" };
    single(headers, "origin")
        .and_then(|origin| origin.strip_prefix(scheme))
        .is_some_and(|host| Some(host) == single(headers, "host"))
}

#[derive(Clone, Copy)]
enum Access {
    Private,
    LocalPublic,
}

pub(crate) fn protect<S: Clone + Send + Sync + 'static>(
    app: Router<S>,
    metadata: Router<S>,
) -> Router<S> {
    app.route_layer(from_fn_with_state(Access::Private, authorize))
        .merge(metadata.route_layer(from_fn_with_state(Access::LocalPublic, authorize)))
        .route("/auth", post(login))
        .route("/auth/request", post(login))
        .route("/auth/claim", post(login))
}

fn cross_site() -> Response {
    (
        StatusCode::FORBIDDEN,
        t!("web.err.csrf_denied").into_owned(),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        t!("web.err.unauthorized").into_owned(),
    )
        .into_response()
}

async fn login(Extension(entry): Extension<Entry>, request: Request) -> Response {
    let remote_entry = !matches!(entry, Entry::Local(_));
    if !origin_matches(&request, remote_entry) {
        return cross_site();
    }
    let (parts, body) = request.into_parts();
    if parts.uri.path() != "/auth" && !remote_entry {
        return StatusCode::NOT_FOUND.into_response();
    }
    let limit = if remote_entry { 128 } else { 2 * 1024 * 1024 };
    let Ok(body) = to_bytes(body, limit).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    match entry {
        Entry::Local(token) => {
            if constant_time_eq(token.as_bytes(), &body) {
                Json(true).into_response()
            } else {
                unauthorized()
            }
        }
        Entry::Remote { remote, id } => match std::str::from_utf8(&body) {
            Ok(supplied) => {
                remote
                    .tunnel_login(id, parts.uri.path(), &parts.headers, supplied)
                    .await
            }
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        },
        Entry::Direct { remote, route } => {
            let Ok(supplied) = std::str::from_utf8(&body) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            remote
                .direct_login(&route, parts.uri.path(), &parts.headers, supplied)
                .await
        }
    }
}

#[derive(Deserialize)]
struct AuthQuery {
    token: String,
}

async fn authorize(
    State(access): State<Access>,
    Extension(entry): Extension<Entry>,
    mut request: Request,
    next: Next,
) -> Response {
    if matches!(access, Access::LocalPublic) && matches!(entry, Entry::Local(_)) {
        return next.run(request).await;
    }
    if !origin_matches(&request, !matches!(entry, Entry::Local(_))) {
        return cross_site();
    }
    let cancel = match entry {
        Entry::Local(token) => {
            let Ok(Query(query)) = Query::<AuthQuery>::try_from_uri(request.uri()) else {
                return unauthorized();
            };
            if !constant_time_eq(query.token.as_bytes(), token.as_bytes()) {
                return unauthorized();
            }
            request.extensions_mut().insert(CancellationToken::new());
            return next.run(request).await;
        }
        Entry::Remote { remote, id } => {
            let Some(secret) = auth::cookie(request.headers()) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            remote.authorize(id, secret).await
        }
        Entry::Direct { remote, route } => remote
            .direct
            .lock()
            .await
            .authorize(&route, request.headers()),
    };
    let Some(cancel) = cancel else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    request.extensions_mut().insert(cancel.clone());
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return StatusCode::UNAUTHORIZED.into_response(),
        response = next.run(request) => response,
    };
    // 升级后的 WebSocket 自己监听取消信号；普通响应还需覆盖已交给 Hyper 的下载流。
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return response;
    }
    response
        .map(|body| Body::from_stream(body.into_data_stream().take_until(cancel.cancelled_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_allow_missing_origin_but_remote_writes_and_websockets_require_the_exact_site() {
        let mut request = Request::new(Body::empty());
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("moc.example.org"));
        assert!(origin_matches(&request, true));
        request
            .headers_mut()
            .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(!origin_matches(&request, true));
        request.headers_mut().remove(header::UPGRADE);
        *request.method_mut() = Method::POST;
        assert!(!origin_matches(&request, true));
        for origin in [
            "null",
            "http://moc.example.org",
            "https://evil.example.org",
            "https://moc.example.org:8080",
        ] {
            request
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            assert!(!origin_matches(&request, true));
        }
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://moc.example.org"),
        );
        assert!(origin_matches(&request, true));
        request
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!origin_matches(&request, true));
    }

    #[test]
    fn local_browser_requires_a_loopback_host_and_exact_origin() {
        for host in ["localhost:5173", "127.0.0.1:7432", "[::1]"] {
            assert!(loopback(host));
        }
        for host in [
            "example.org:7432",
            "x@localhost",
            "localhost:99999",
            "127.0.0.1.example.org",
        ] {
            assert!(!loopback(host));
        }
        let mut request = Request::new(Body::empty());
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("localhost:5173"));
        assert!(origin_matches(&request, false));
        for origin in ["null", "http://localhost:8000", "https://example.org"] {
            request
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            assert!(!origin_matches(&request, false));
        }
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:5173"),
        );
        assert!(origin_matches(&request, false));
        request.headers_mut().append(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:5173"),
        );
        assert!(!origin_matches(&request, false));
        request.headers_mut().remove(header::ORIGIN);
        request
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!origin_matches(&request, false));
    }
}
