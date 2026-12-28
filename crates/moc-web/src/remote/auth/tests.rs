use std::sync::atomic::Ordering;

use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::*;
use crate::remote::{Standard, gateway};

const HOST: &str = "moc.example.org";
const ORIGIN: &str = "https://moc.example.org";

async fn fixture(home: &std::path::Path, standard: bool) -> Remote {
    moc_llm::ensure_tls_provider();
    let remote = Remote::new(home.to_path_buf());
    let mut inner = remote.inner.lock().await;
    let lock = standard.then(|| remote.store.lock().unwrap());
    if standard {
        let profile = Standard {
            domain: HOST.to_owned(),
            port: 7433,
            token: "fixture-secret".into(),
        };
        inner.saved = remote.store.load().unwrap().configure(&profile, false);
        inner.memory = Some(profile);
    }
    inner.active = Some(Active {
        id: 1,
        stop: remote.shutdown.child_token(),
        url: Some(format!("{ORIGIN}/")),
        access: Access::default(),
        standard_lock: lock,
    });
    drop(inner);
    remote
}

fn ticket(pair: &Pairing) -> &str {
    pair.link.split_once("#pair=").unwrap().1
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

#[tokio::test]
async fn single_use_pairing_is_atomic_scoped_and_never_broadcasts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), false).await;
    let old = remote.pair(1, true).await.unwrap();
    let pair = remote.pair(1, true).await.unwrap();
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
    let pair = remote.pair(1, false).await.unwrap();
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
    let pair = remote.pair(1, false).await.unwrap();
    let fresh = remote.exchange(1, ticket(&pair)).await.unwrap();
    let auth = remote.authorize(1, &credential(&fresh)).await.unwrap();
    remote.shutdown.cancel();
    assert!(auth.is_cancelled());
}

#[tokio::test]
async fn persistent_authorization_is_private_renews_only_in_foreground_and_expires() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), true).await;
    assert!(matches!(remote.store.lock(), Err(Error::Locked)));
    let pair = remote.pair(1, true).await.unwrap();
    let value = remote.exchange(1, ticket(&pair)).await.unwrap();
    let key = credential(&value);
    for flag in [
        "__Host-",
        "HttpOnly",
        "Secure",
        "SameSite=Strict",
        "Path=/",
        "Max-Age=7776000",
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
        port: 7433,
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
    let remote = fixture(dir.path(), true).await;
    let connected = remote.authorize(1, &key).await.unwrap();
    remote.inner.lock().await.saved.devices[0].last_used -= TRUST_SECONDS - 60;
    assert!(remote.check(1, &key, false).await.unwrap().is_none());
    assert!(remote.check(1, &key, true).await.unwrap().is_some());
    assert!(remote.store.load().unwrap().devices[0].last_used >= now() - 1);
    remote.inner.lock().await.saved.devices[0].last_used -= TRUST_SECONDS;
    remote.expire(1).await;
    assert!(connected.is_cancelled());
    assert!(remote.authorize(1, &key).await.is_none());
}

#[tokio::test]
async fn loopback_tunnel_requires_verified_host_and_revocation_closes_existing_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), true).await;
    let gate = Gateway::new(
        remote.clone(),
        1,
        remote.shutdown.child_token(),
        HOST.into(),
    );
    let app = gate.protect(Router::new()
        .route("/data", get(|| async { "private" }))
        .route(
            "/ws",
            get(
                |ws: WebSocketUpgrade,
                 axum::Extension(cancel): axum::Extension<CancellationToken>| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        cancel.run_until_cancelled(socket.recv()).await;
                    })
                },
            ),
        ))
        .layer(from_fn_with_state(gate.clone(), gateway::ingress));
    let (listener, _) = crate::listen(0, false).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = moc_shared::task::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = moc_network::Route::direct()
        .client_builder()
        .build()
        .unwrap();
    let get_data = || {
        client
            .get(format!("http://{addr}/data?token=fixture-secret"))
            .header("host", HOST)
            .header("x-forwarded-proto", "https")
    };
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
    gate.ready.store(true, Ordering::Release);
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
            .get(format!("http://{addr}/data"))
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let pair = remote.pair(1, true).await.unwrap();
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
    let authorized = get_data().header("cookie", cookie).send().await.unwrap();
    assert_eq!(
        authorized.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let csp = authorized.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("wss://moc.example.org") && !csp.contains("localhost"));
    assert_eq!(authorized.text().await.unwrap(), "private");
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
    let id = remote.snapshot().await.devices[0].id.clone();
    remote.revoke(Some(&id)).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(1), ws.next())
        .await
        .unwrap();
    assert!(!matches!(ended, Some(Ok(_))));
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
    server.abort();
}
