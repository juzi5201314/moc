use super::*;
use axum::extract::ConnectInfo;
use serde_json::{Value, json};

fn cookie_pair(response: &reqwest::Response) -> &str {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
}

#[tokio::test]
async fn direct_approval_is_single_use_bound_to_origin_and_independent_of_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = crate::listen(0, false).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let remote = fixture(dir.path(), true, addr.port()).await;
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
    let local = format!("http://{addr}");
    let host = format!("100.97.23.10:{}", addr.port());
    let origin = format!("http://{host}");
    let get = |path: &str| client.get(format!("{local}{path}")).header("host", &host);
    let post = |path: &str| {
        client
            .post(format!("{local}{path}"))
            .header("host", &host)
            .header("origin", &origin)
    };
    let manage = async |body: Value| {
        let response = client
            .post(format!("{local}/remote?token=local-fixture"))
            .header("origin", &local)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_str::<Value>(&response.text().await.unwrap()).unwrap()
    };
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
    manage(json!({"action":"direct_enable", "enabled":true})).await;
    let page = get("/reports").send().await.unwrap();
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains(&format!("ws://{host}"))
    );
    assert!(
        page.text()
            .await
            .unwrap()
            .contains(r#"name="moc-remote" content="direct""#)
    );
    assert_eq!(
        status(get("/data?token=local-fixture")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(post("/auth").body("local-fixture")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(post("/auth/request").header("origin", ORIGIN)).await,
        StatusCode::FORBIDDEN
    );
    let first = post("/auth/request").send().await.unwrap();
    let receipt = cookie_pair(&first).to_owned();
    let code = first.text().await.unwrap();
    let claim = || post("/auth/claim").header("cookie", &receipt);
    assert_eq!(status(claim()).await, StatusCode::ACCEPTED);
    assert_eq!(
        post("/auth/request")
            .header("cookie", &receipt)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        code
    );
    let state = serde_json::to_value(remote.snapshot().await).unwrap();
    let waiting = state["direct"]["pending"].as_array().unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["code"].to_string(), code);
    assert_eq!(waiting[0]["origin"], origin);
    assert!(state["direct"]["address"].is_null());
    assert!(
        !state
            .to_string()
            .contains(receipt.split_once('=').unwrap().1)
    );
    manage(json!({"action":"direct_decide","id":waiting[0]["id"],"allow":true})).await;
    let other = format!("192.168.1.2:{}", addr.port());
    assert_eq!(
        status(
            client
                .post(format!("{local}/auth/claim"))
                .header("host", &other)
                .header("origin", format!("http://{other}"))
                .header("cookie", &receipt)
        )
        .await,
        StatusCode::GONE
    );
    assert_eq!(
        status(post("/auth/claim").body(code)).await,
        StatusCode::GONE
    );
    let result = claim().send().await.unwrap();
    let cookie = cookie_pair(&result);
    let flags = result.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        flags.contains("HttpOnly")
            && flags.contains("SameSite=Strict")
            && flags.contains("Max-Age=34560000")
    );
    assert!(!flags.contains("Secure") && !flags.contains("Domain="));
    assert_eq!(status(claim()).await, StatusCode::GONE);
    assert_eq!(
        status(get("/data").header("cookie", cookie)).await,
        StatusCode::OK
    );
    assert_eq!(
        status(get("/remote/ws").header("cookie", cookie)).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status(client.get(format!("{local}/data")).header("cookie", cookie)).await,
        StatusCode::UNAUTHORIZED
    );
    let private = manage(json!({"action":"direct_link"})).await;
    let token = private["direct"]["token"].as_str().unwrap();
    assert_eq!(
        private["direct"]["link"],
        format!("{origin}/#token={token}")
    );
    let login = || post("/auth").body(token.to_owned());
    assert_eq!(
        status(login().header("cookie", cookie)).await,
        StatusCode::OK
    );
    let pending = post("/auth/request").send().await.unwrap();
    let second = login()
        .header("cookie", cookie_pair(&pending))
        .send()
        .await
        .unwrap();
    let state = serde_json::to_value(remote.snapshot().await).unwrap();
    assert!(state["direct"]["pending"].as_array().unwrap().is_empty());
    assert_eq!(state["direct"]["devices"].as_array().unwrap().len(), 2);
    assert!(!state.to_string().contains(token));
    assert!(
        !state
            .to_string()
            .contains(cookie.split_once('=').unwrap().1)
    );
    let tunnel = remote.pair(1).await.unwrap();
    assert_eq!(
        status(post("/auth").body(ticket(&tunnel).to_owned())).await,
        StatusCode::UNAUTHORIZED
    );
    assert!(remote.exchange(1, token).await.is_err());
    let mut download = get("/download")
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(download.chunk().await.unwrap().unwrap(), "start");
    let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
    for (key, value) in [
        ("host", host.as_str()),
        ("origin", &origin),
        ("cookie", cookie),
    ] {
        request.headers_mut().insert(key, value.parse().unwrap());
    }
    let (mut ws, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    manage(json!({"action":"direct_revoke", "device":state["direct"]["devices"][0]["id"]})).await;
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .unwrap(),
        Some(Ok(_))
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), download.chunk())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(status(login()).await, StatusCode::UNAUTHORIZED);
    let second_data = || get("/data").header("cookie", cookie_pair(&second));
    assert_eq!(status(second_data()).await, StatusCode::OK);
    manage(json!({"action":"direct_enable","enabled":false})).await;
    assert_eq!(status(second_data()).await, StatusCode::FORBIDDEN);
    assert_eq!(remote.pair(1).await.unwrap().link, tunnel.link);
    manage(json!({"action":"direct_enable","enabled":true})).await;
    assert_eq!(status(second_data()).await, StatusCode::OK);
    manage(json!({"action":"direct_revoke","device":null})).await;
    assert_eq!(status(second_data()).await, StatusCode::UNAUTHORIZED);
    server.abort();
}

#[tokio::test]
async fn non_loopback_peer_cannot_choose_local_tunnel_or_trusted_proxy_by_headers() {
    let dir = tempfile::tempdir().unwrap();
    let remote = fixture(dir.path(), false, 7432).await;
    {
        let mut direct = remote.direct.lock().await;
        direct.enable(true).unwrap();
        direct.listen_lan(true).unwrap();
        direct
            .address(
                Some("https://private.example.org"),
                Some([192, 168, 0, 3].into()),
            )
            .unwrap();
    }
    drop(remote);
    let remote = fixture(dir.path(), false, 7432).await;
    let client = moc_network::Route::direct()
        .client_builder()
        .build()
        .unwrap();
    for peer in [
        "192.168.0.2:9000",
        "192.168.0.3:9000",
        "100.64.1.2:9000",
        "203.0.113.9:9000",
    ] {
        remote.direct.lock().await.enable(true).unwrap();
        let (listener, _) = crate::listen(0, false).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = test_app(remote.clone()).layer(axum::Extension(ConnectInfo(
            peer.parse::<SocketAddr>().unwrap(),
        )));
        let server =
            moc_shared::task::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let request = |host: &str, path: &str| {
            client
                .get(format!("http://{addr}{path}"))
                .header("host", host)
        };
        let status =
            async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
        let denied = StatusCode::FORBIDDEN;
        let tunnel = |path| request(HOST, path).header("x-forwarded-proto", "https");
        assert_eq!(
            status(request("localhost:7432", "/?token=local-fixture")).await,
            denied
        );
        assert_eq!(status(tunnel("/")).await, denied);
        assert_eq!(status(tunnel(gateway::CHECK_PATH)).await, denied);
        let direct = || request("100.97.23.10:7432", "/");
        assert_eq!(
            status(direct()).await,
            if peer.starts_with("203.") {
                denied
            } else {
                StatusCode::OK
            }
        );
        assert_eq!(status(direct().header("cf-ray", "proxy")).await, denied);
        let proxy = || request("private.example.org", "/").header("x-forwarded-proto", "https");
        assert_eq!(
            status(proxy()).await,
            if peer.starts_with("192.168.0.3:") {
                StatusCode::OK
            } else {
                denied
            }
        );
        assert_eq!(
            status(proxy().header("x-forwarded-proto", "http")).await,
            denied
        );
        remote.direct.lock().await.enable(false).unwrap();
        assert_eq!(status(direct()).await, denied);
        assert_eq!(status(tunnel(gateway::CHECK_PATH)).await, denied);
        server.abort();
    }
}
