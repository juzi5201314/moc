use axum::http::{HeaderMap, StatusCode, header};

use super::*;

fn phone(direct: &Direct, port: u16) -> Route {
    direct
        .route(
            Ipv4Addr::LOCALHOST.into(),
            &format!("100.97.23.10:{port}"),
            false,
        )
        .unwrap()
}

#[tokio::test]
async fn standalone_web_keeps_the_direct_lease_acquired_before_bind() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let start = async || {
        let mut options = crate::WebOptions {
            port: 0,
            fallback: false,
            token: crate::generate_token(),
            cwd: home.to_owned(),
            open_browser: false,
            log_path: None,
        };
        crate::bind_standalone(home.to_owned(), &mut options)
            .await
            .unwrap()
    };
    let (listener, first) = start().await;
    {
        let mut direct = first.direct.lock().await;
        assert_eq!(direct.status().error, None);
        assert_eq!(direct.port, listener.local_addr().unwrap().port());
        direct.enable(true).unwrap();
    }
    let (_listener, second) = start().await;
    assert_eq!(
        second.direct.lock().await.status().error,
        Some(Error::Locked)
    );
}

#[test]
fn directory_lease_and_port_changes_preserve_only_the_right_workbench() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let start = |port| {
        let mut direct = Direct::prepare(home, home);
        direct.bound(port);
        direct
    };
    let mut direct = start(7432);
    assert!(!direct.config.enabled);
    direct.enable(true).unwrap();
    direct.listen_lan(true).unwrap();
    assert_eq!(direct.bind_ip(), Ipv4Addr::LOCALHOST);
    let route = phone(&direct, 7432);
    let cookie = direct.issue(&route, "Chrome".into()).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie);
    let link = direct.credentials().unwrap();
    assert!(link.link.is_some());
    let blocked = start(8080);
    assert_eq!(blocked.status().error, Some(Error::Locked));
    assert_eq!(blocked.bind_ip(), Ipv4Addr::LOCALHOST);
    let other = Direct::prepare(home, &home.join("other"));
    assert!(!other.status().enabled);
    assert_ne!(other.cookie, direct.cookie);
    drop(direct);
    let mut direct = start(8080);
    assert_eq!(direct.bind_ip(), Ipv4Addr::UNSPECIFIED);
    assert_eq!(
        direct.status().address.as_deref(),
        Some("http://100.97.23.10:8080")
    );
    assert_ne!(direct.credentials().unwrap().id, link.id);
    assert!(direct.credentials().unwrap().link.is_none());
    assert_eq!(direct.credentials().unwrap().token, link.token);
    let route = phone(&direct, 8080);
    assert!(direct.authorize(&route, &headers).is_some());
    direct.config.devices[0].last_used -= auth::COOKIE_SECONDS;
    let renewed = direct.login(&route, "/auth", &headers, "renew");
    assert!(renewed.headers().contains_key(header::SET_COOKIE));
    assert!(
        direct
            .credentials()
            .unwrap()
            .link
            .unwrap()
            .contains(":8080/")
    );
    assert_eq!(direct.config.devices.len(), 1);
    direct.address(None, None).unwrap();
    let route = phone(&direct, 8080);
    let checked = direct.login(&route, "/auth", &headers, "");
    assert_eq!(checked.status(), StatusCode::OK);
    assert_eq!(direct.status().address, Some(route.origin.clone()));
    assert_eq!(direct.config.devices.len(), 1);
    direct
        .address(Some("https://gateway.example.org:8443/"), None)
        .unwrap();
    assert!(route.stop.is_cancelled());
    drop(direct);
    let mut direct = start(9123);
    let target = "https://gateway.example.org:8443";
    assert_eq!(direct.status().address.as_deref(), Some(target));
    assert!(!direct.status().confirmed);
    direct.confirm(target).unwrap();
    let secure = direct
        .route(Ipv4Addr::LOCALHOST.into(), "gateway.example.org:8443", true)
        .unwrap();
    assert!(direct.authorize(&secure, &headers).is_none());
    let cookie = direct.issue(&secure, "Safari".into()).unwrap();
    assert!(cookie.to_str().unwrap().starts_with("__Host-moc-direct-"));
    assert!(cookie.to_str().unwrap().contains("; Secure"));
    assert!(
        direct
            .credentials()
            .unwrap()
            .link
            .unwrap()
            .starts_with(target)
    );
    assert_eq!(direct.config.devices.len(), 2);
    direct.enable(false).unwrap();
    drop(direct);
    assert_eq!(start(7432).bind_ip(), Ipv4Addr::LOCALHOST);
}

#[test]
fn rejects_invalid_targets_and_stale_approval_handles() {
    let dir = tempfile::tempdir().unwrap();
    let mut direct = Direct::prepare(dir.path(), dir.path());
    direct.bound(7432);
    direct.enable(true).unwrap();
    for url in [
        "https://localhost",
        "http://user@gateway.example.org",
        "http://host/ws",
        "http://host?token=bad",
        "https://*.example.org",
        "file:///tmp",
    ] {
        assert_eq!(direct.address(Some(url), None), Err(Error::Invalid));
    }
    let route = phone(&direct, 7432);
    let request = direct.approvals.request(&route.origin, &HeaderMap::new());
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        request.headers()[header::SET_COOKIE].clone(),
    );
    let pending = serde_json::to_value(direct.status()).unwrap();
    let id = pending["pending"][0]["id"].as_str().unwrap();
    direct.approvals.decide(id, false).unwrap();
    assert_eq!(direct.approvals.decide(id, true), Err(Error::Invalid));
    assert_eq!(
        direct.approvals.approved_name(&route.origin, &headers),
        Err(StatusCode::FORBIDDEN)
    );
    let _ = direct.approvals.request(&route.origin, &HeaderMap::new());
    let deadline = direct.approvals.next_deadline().unwrap();
    direct.approvals.expire_at(deadline);
    assert!(direct.approvals.next_deadline().is_none());
    let _ = direct.approvals.request(&route.origin, &HeaderMap::new());
    direct.revoke(None).unwrap();
    assert!(direct.approvals.next_deadline().is_none());
    assert!(route.stop.is_cancelled());
}
