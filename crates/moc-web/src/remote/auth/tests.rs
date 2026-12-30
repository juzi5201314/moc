use std::net::SocketAddr;

mod approval;
mod direct;

use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::routing::get;
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::*;
use crate::remote::{Gateway, Standard, gateway, management};

const HOST: &str = "moc.example.org";
const ORIGIN: &str = "https://moc.example.org";

async fn fixture(home: &std::path::Path, standard: bool, port: u16) -> Remote {
    moc_llm::ensure_tls_provider();
    let remote = Remote::new(
        home.to_path_buf(),
        SocketAddr::from(([127, 0, 0, 1], port)),
        home.to_owned(),
    );
    let mut inner = remote.inner.lock().await;
    let lock = standard.then(|| remote.store.lock().unwrap());
    if standard {
        let profile = Standard {
            domain: HOST.to_owned(),
            token: "fixture-secret".into(),
        };
        inner.saved = remote.store.load().unwrap().configure(&profile, false);
        inner.memory = Some(profile);
    }
    inner.active = Some(Active {
        id: 1,
        stop: remote.shutdown.child_token(),
        route: None,
        submit: None,
        gateway: Some(Gateway::new(HOST.to_owned())),
        url: Some(format!("{ORIGIN}/")),
        access: Access::default(),
        approvals: crate::remote::Approvals::tunnel(&remote.changes),
        standard_lock: lock,
    });
    drop(inner);
    remote
}

fn ticket(pair: &Pairing) -> &str {
    pair.link.split_once('=').unwrap().1
}
fn credential(value: &HeaderValue) -> String {
    value
        .to_str()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn cookie_pair(response: &reqwest::Response) -> &str {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
}

#[tokio::test]
async fn single_use_pairing_is_atomic_scoped_and_never_broadcasts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), false, crate::DEFAULT_PORT).await;
    let old = remote.pair(1).await.unwrap();
    let pair = remote.pair(1).await.unwrap();
    assert_eq!(
        remote.exchange(1, ticket(&old)).await,
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        remote.exchange(2, ticket(&pair)).await,
        Err(StatusCode::UNAUTHORIZED)
    );
    let snapshot = serde_json::to_string(&remote.snapshot().await).unwrap();
    assert!(!snapshot.contains(ticket(&pair)));
    let (a, b) = tokio::join!(
        remote.exchange(1, ticket(&pair)),
        remote.exchange(1, ticket(&pair))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let value = a.or(b).unwrap();
    assert!(!value.to_str().unwrap().contains("Max-Age"));
    assert!(remote.store.load().unwrap().devices.is_empty());
    let auth = remote.authorize(1, &credential(&value)).await.unwrap();
    let pair = remote.pair(1).await.unwrap();
    remote
        .inner
        .lock()
        .await
        .active
        .as_mut()
        .unwrap()
        .access
        .ticket
        .as_mut()
        .unwrap()
        .expires = now();
    assert!(remote.exchange(1, ticket(&pair)).await.is_err());
    // 另一个实例运行固定隧道时，仍应能撤销本轮 Quick 设备。
    let _other = remote.store.lock().unwrap();
    let id = remote.snapshot().await.devices[0].id.clone();
    remote.revoke(Some(&id)).await.unwrap();
    assert!(auth.is_cancelled());
    assert!(remote.authorize(1, &credential(&value)).await.is_none());
    let pair = remote.pair(1).await.unwrap();
    let fresh = remote.exchange(1, ticket(&pair)).await.unwrap();
    let auth = remote.authorize(1, &credential(&fresh)).await.unwrap();
    remote.shutdown.cancel();
    assert!(auth.is_cancelled());
}

#[tokio::test]
async fn standard_link_is_reusable_port_independent_and_revocable() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), true, crate::DEFAULT_PORT).await;
    assert!(matches!(remote.store.lock(), Err(Error::Locked)));
    let pair = remote.pair(1).await.unwrap();
    assert!(pair.link.starts_with("https://moc.example.org/#token="));
    assert_eq!(pair.link, remote.pair(1).await.unwrap().link);
    assert!(pair.expires.is_none());
    assert!(remote.exchange(1, "fixture-secret").await.is_err());
    let value = remote.exchange(1, ticket(&pair)).await.unwrap();
    let key = credential(&value);
    for flag in [
        "__Host-",
        "HttpOnly",
        "Secure",
        "SameSite=Strict",
        "Path=/",
        "Max-Age=34560000",
    ] {
        assert!(value.to_str().unwrap().contains(flag));
    }
    let path = dir.path().join("web-remote.toml");
    let disk = std::fs::read_to_string(&path).unwrap();
    let json = serde_json::to_string(&remote.snapshot().await).unwrap();
    for secret in [key.as_str(), "fixture-secret", ticket(&pair)] {
        assert!(!disk.contains(secret) && !json.contains(secret));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let other = Standard {
        domain: HOST.into(),
        token: "changed".into(),
    };
    assert!(
        remote
            .store
            .load()
            .unwrap()
            .configure(&other, true)
            .devices
            .is_empty()
    );
    drop(remote);
    let other_port = fixture(dir.path(), true, 8080).await;
    assert!(other_port.authorize(1, &key).await.is_some());
    assert_eq!(other_port.pair(1).await.unwrap().link, pair.link);
    drop(other_port);
    let remote = fixture(dir.path(), true, crate::DEFAULT_PORT).await;
    let connected = remote.authorize(1, &key).await.unwrap();
    remote.inner.lock().await.saved.devices[0].last_used -= COOKIE_SECONDS;
    {
        let mut inner = remote.inner.lock().await;
        assert!(remote.check(&mut inner, 1, &key, false).unwrap().is_none());
        assert!(remote.check(&mut inner, 1, &key, true).unwrap().is_some());
    }
    assert!(remote.store.load().unwrap().devices[0].last_used >= now() - 1);
    let other = credential(&remote.exchange(1, ticket(&pair)).await.unwrap());
    let id = remote.snapshot().await.devices[0].id.clone();
    remote.revoke(Some(&id)).await.unwrap();
    assert!(connected.is_cancelled());
    assert!(remote.authorize(1, &key).await.is_none());
    assert!(remote.authorize(1, &other).await.is_some());
    assert!(remote.exchange(1, ticket(&pair)).await.is_err());
    let rotated = remote.pair(1).await.unwrap();
    assert_ne!(rotated.link, pair.link);
    remote.revoke(None).await.unwrap();
    assert!(remote.authorize(1, &other).await.is_none());
    assert!(remote.exchange(1, ticket(&rotated)).await.is_err());
    let reset = remote.pair(1).await.unwrap();
    drop(remote);
    let restarted = fixture(dir.path(), true, 8080).await;
    assert_eq!(restarted.pair(1).await.unwrap().link, reset.link);
    assert!(restarted.exchange(1, ticket(&pair)).await.is_err());
}

fn test_app(remote: Remote) -> Router {
    let app = Router::new()
        .merge(management(remote.clone()))
        .route("/data", get(|| async { "private" }))
        .route(
            "/download",
            get(|| async {
                let first = futures_util::stream::once(async { Ok::<_, std::io::Error>("start") });
                axum::body::Body::from_stream(first.chain(futures_util::stream::pending()))
            }),
        )
        .route(
            "/ws",
            get(
                |ws: WebSocketUpgrade,
                 axum::Extension(cancel): axum::Extension<CancellationToken>| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        cancel
                            .run_until_cancelled(async {
                                if let Some(Ok(message)) = socket.recv().await {
                                    let _ = socket.send(message).await;
                                }
                            })
                            .await;
                    })
                },
            ),
        );
    let metadata = Router::new().route("/commands.json", get(crate::commands_handler));
    let app = gateway::protect(app, metadata).fallback(get(crate::static_handler));
    crate::web_pages(app, "local-fixture".into(), remote)
}

#[tokio::test]
async fn management_requires_a_local_token_and_matching_origin_even_with_no_tunnel() {
    moc_llm::ensure_tls_provider();
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = crate::listen(0, false).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let remote = Remote::new(dir.path().to_owned(), addr, dir.path().to_owned());
    let app = test_app(remote);
    let server = moc_shared::task::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = moc_network::Route::direct()
        .client_builder()
        .build()
        .unwrap();
    let origin = format!("http://{addr}");
    let inspect = |query: &str| {
        client
            .post(format!("{origin}/remote{query}"))
            .header("content-type", "application/json")
            .body(r#"{"action":"inspect"}"#)
    };
    let authed = || inspect("?token=local-fixture");
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
    assert_eq!(
        status(inspect("").header("origin", &origin)).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(status(authed()).await, StatusCode::FORBIDDEN);
    assert_eq!(
        status(authed().header("origin", ORIGIN)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(authed().header("origin", &origin)).await,
        StatusCode::OK
    );
    let foreign = client
        .get(format!("{origin}/?token=local-fixture"))
        .header("host", HOST)
        .header("x-forwarded-proto", "https");
    assert_eq!(status(foreign).await, StatusCode::FORBIDDEN);
    // 未开启直连时，外部 Host 的首页和升级请求都不能借用回环连接。
    let phone = format!("100.97.23.10:{}", addr.port());
    for path in ["/", "/ws"] {
        let mut request = client.get(format!("{origin}{path}")).header("host", &phone);
        if path == "/ws" {
            request = request
                .header("origin", format!("http://{phone}"))
                .header("connection", "Upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-version", "13")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        }
        assert_eq!(status(request).await, StatusCode::FORBIDDEN);
    }
    server.abort();
}

#[tokio::test]
async fn loopback_tunnel_requires_verified_host_and_revocation_closes_existing_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = crate::listen(0, false).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let remote = fixture(dir.path(), true, addr.port()).await;
    let gate = Gateway::new(HOST.into());
    {
        let mut inner = remote.inner.lock().await;
        let active = inner.current(1).unwrap();
        active.url = None;
        active.gateway = Some(gate.clone());
    }
    let app = test_app(remote.clone());
    let server = moc_shared::task::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = moc_network::Route::direct()
        .client_builder()
        .build()
        .unwrap();
    let local = |path: &str| client.get(format!("http://{addr}{path}"));
    let tunnel = |path: &str| {
        local(path)
            .header("host", HOST)
            .header("x-forwarded-proto", "https")
    };
    let get_data = || tunnel("/data?token=local-fixture");
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
    assert_eq!(status(local("/data")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        status(local("/data?token=local-fixture")).await,
        StatusCode::OK
    );
    assert_eq!(status(local("/commands.json")).await, StatusCode::OK);
    assert_eq!(status(tunnel("/auth")).await, StatusCode::NOT_FOUND);
    for (value, expected) in [
        ("", StatusCode::UNAUTHORIZED),
        ("wrong", StatusCode::UNAUTHORIZED),
        ("local-fixture", StatusCode::OK),
    ] {
        let request = client
            .post(format!("http://{addr}/auth"))
            .header("host", "localhost:5173")
            .header("origin", "http://localhost:5173")
            .body(value);
        assert_eq!(status(request).await, expected);
    }
    assert_eq!(
        get_data().send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let check = client
        .get(format!("http://{addr}{}", gateway::CHECK_PATH))
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(check.text().await.unwrap(), gate.challenge);
    remote.inner.lock().await.current(1).unwrap().url = Some(format!("{ORIGIN}/"));
    assert_eq!(
        status(tunnel("/commands.json")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(local("/data?token=local-fixture").header("cf-ray", "proxy")).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(local("/data?token=local-fixture").header("host", "example.org")).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(get_data().header("x-forwarded-proto", "https")).await,
        StatusCode::FORBIDDEN
    );
    let html = tunnel("/reports")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("moc-remote") && !html.contains("local-fixture"));
    let page = local("/reports?token=local-fixture").send().await.unwrap();
    assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
    let html = page.text().await.unwrap();
    assert!(!html.contains("moc-remote") && !html.contains("local-fixture"));
    assert_eq!(
        get_data().send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get_data()
            .header("origin", "null")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("http://{addr}/data?token=local-fixture"))
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let pair = remote.pair(1).await.unwrap();
    let response = client
        .post(format!("http://{addr}/auth"))
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("x-forwarded-proto", "https")
        .body(ticket(&pair).to_owned())
        .send()
        .await
        .unwrap();
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        status(local("/data").header("cookie", cookie)).await,
        StatusCode::UNAUTHORIZED
    );
    for path in [
        "/remote?token=local-fixture",
        "/remote/ws?token=local-fixture",
    ] {
        assert_eq!(
            status(tunnel(path).header("cookie", cookie)).await,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        status(tunnel("/commands.json").header("cookie", cookie)).await,
        StatusCode::OK
    );
    let authorized = get_data().header("cookie", cookie).send().await.unwrap();
    let again = client
        .post(format!("http://{addr}/auth"))
        .header("host", HOST)
        .header("origin", ORIGIN)
        .header("x-forwarded-proto", "https")
        .header("cookie", cookie)
        .body(ticket(&pair).to_owned());
    assert_eq!(status(again).await, StatusCode::OK);
    assert_eq!(remote.snapshot().await.devices.len(), 1);
    assert_eq!(
        authorized.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let csp = authorized.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("wss://moc.example.org") && !csp.contains("localhost"));
    assert_eq!(authorized.text().await.unwrap(), "private");
    let mut download = tunnel("/download")
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(download.chunk().await.unwrap().unwrap(), "start");
    let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
    for (key, value) in [
        ("host", HOST),
        ("origin", ORIGIN),
        ("cookie", cookie),
        ("x-forwarded-proto", "https"),
    ] {
        request.headers_mut().insert(key, value.parse().unwrap());
    }
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let (mut local_ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token=local-fixture"))
            .await
            .unwrap();
    let id = remote.snapshot().await.devices[0].id.clone();
    remote.revoke(Some(&id)).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(1), ws.next())
        .await
        .unwrap();
    assert!(!matches!(ended, Some(Ok(_))));
    let next = tokio::time::timeout(Duration::from_secs(1), download.chunk())
        .await
        .unwrap();
    assert!(next.unwrap().is_none());
    assert_eq!(
        get_data()
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(remote.store.load().unwrap().devices.is_empty());
    remote.inner.lock().await.current(1).unwrap().stop.cancel();
    assert!(!status(get_data()).await.is_success());
    assert_eq!(
        status(local("/data?token=local-fixture")).await,
        StatusCode::OK
    );
    // 停止隧道后，本机已建立的 WebSocket 仍可交换数据。
    use futures_util::SinkExt;
    local_ws.send("ping".into()).await.unwrap();
    let echo = tokio::time::timeout(Duration::from_secs(1), local_ws.next())
        .await
        .unwrap();
    assert_eq!(echo.unwrap().unwrap().into_text().unwrap(), "ping");
    server.abort();
}
