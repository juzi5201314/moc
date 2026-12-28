//! 仅挂到隧道专用监听器。回源检查通过前，连已有的设备凭据也不能使用。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{Remote, auth};
use crate::{
    AppState, business_routes, commands_handler, fonts, marked_page, needs_origin, web_pages,
};

pub(super) const CHECK_PATH: &str = "/.well-known/moc-remote";

pub(super) struct Gateway {
    pub remote: Remote,
    pub id: u64,
    pub stop: CancellationToken,
    pub domain: String,
    pub challenge: String,
    pub ready: AtomicBool,
    csp: HeaderValue,
}

impl Gateway {
    pub fn new(remote: Remote, id: u64, stop: CancellationToken, domain: String) -> Arc<Self> {
        let csp = HeaderValue::from_str(&format!("{} wss://{domain}", crate::CSP_BASE))
            .expect("已校验的域名");
        Arc::new(Self {
            remote,
            id,
            stop,
            domain,
            challenge: crate::generate_token(),
            ready: AtomicBool::new(false),
            csp,
        })
    }

    pub fn router(self: &Arc<Self>, state: AppState) -> Router {
        let app = business_routes()
            .route("/commands.json", get(commands_handler))
            .route("/fonts/file/{id}", get(fonts::serve_file));
        web_pages(self.protect(app), state, Some(marked_page("moc-remote")))
            .layer(from_fn_with_state(self.clone(), ingress))
    }

    pub(super) fn protect<S: Clone + Send + Sync + 'static>(
        self: &Arc<Self>,
        app: Router<S>,
    ) -> Router<S> {
        app.route_layer(from_fn_with_state(self.clone(), device))
            .route(
                "/auth",
                post(auth::login)
                    .with_state(self.clone())
                    .layer(DefaultBodyLimit::max(128)),
            )
            .route_layer(from_fn_with_state(self.clone(), same_origin))
    }
}

fn exact(headers: &HeaderMap, name: &'static str, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().is_some_and(|v| v == expected) && values.next().is_none()
}

/// 不相信回源代理传来的客户端地址，也不允许用转发头替代浏览器凭据。
pub(super) async fn ingress(
    State(gate): State<Arc<Gateway>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let widget = path == "/widget-host";
    let asset = path.starts_with("/assets/");
    let mut response = if !exact(request.headers(), "host", &gate.domain)
        || !exact(request.headers(), "x-forwarded-proto", "https")
    {
        StatusCode::FORBIDDEN.into_response()
    } else if gate.stop.is_cancelled() {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    } else if path == CHECK_PATH && request.method() == Method::GET {
        gate.challenge.clone().into_response()
    } else if !gate.ready.load(Ordering::Acquire)
        || path == "/remote"
        || path.starts_with("/remote/")
    {
        StatusCode::NOT_FOUND.into_response()
    } else {
        tokio::select! {
            biased;
            _ = gate.stop.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            response = next.run(request) => response,
        }
    };
    let headers = response.headers_mut();
    if !widget {
        headers.insert(header::CONTENT_SECURITY_POLICY, gate.csp.clone());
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

fn origin_matches(request: &Request, domain: &str) -> bool {
    let headers = request.headers();
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin" && v != "none")
    {
        return false;
    }
    if !headers.contains_key(header::ORIGIN) {
        return !needs_origin(request);
    }
    exact(headers, "origin", &format!("https://{domain}"))
}

async fn same_origin(State(gate): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if !origin_matches(&request, &gate.domain) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

async fn device(State(gate): State<Arc<Gateway>>, mut request: Request, next: Next) -> Response {
    let Some(secret) = auth::cookie(request.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(cancel) = gate.remote.authorize(gate.id, secret).await else {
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
    fn reads_allow_missing_origin_but_writes_and_websockets_require_the_exact_site() {
        let domain = "moc.example.org";
        let mut request = Request::new(Body::empty());
        assert!(origin_matches(&request, domain));
        request
            .headers_mut()
            .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(!origin_matches(&request, domain));
        request.headers_mut().clear();
        *request.method_mut() = Method::POST;
        assert!(!origin_matches(&request, domain));
        for origin in [
            "null",
            "http://moc.example.org",
            "https://evil.example.org",
            "https://moc.example.org:8080",
        ] {
            request
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            assert!(!origin_matches(&request, domain));
        }
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://moc.example.org"),
        );
        assert!(origin_matches(&request, domain));
        request
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!origin_matches(&request, domain));
    }
}
