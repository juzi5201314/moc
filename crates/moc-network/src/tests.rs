use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

#[test]
fn fixed_routes_validate_urls_and_replace_both_cases_without_mutating_the_host() {
    for bad in [
        "",
        "inherit",
        "host:8080",
        "ftp://test",
        "socks5://test",
        "http://x:0",
        "http://x/a",
        "http://user:pw@secret:1",
        "http://x?key=value",
    ] {
        assert!(Route::parse(bad, "").is_none(), "{bad}");
    }
    let fixed = Route::fixed("socks5h://[::1]:1080", LOOPBACK.to_owned(), "internal.test").unwrap();
    let env: std::collections::BTreeMap<_, _> = fixed.env().collect();
    assert_eq!(env["HTTPS_PROXY"], Some("socks5h://[::1]:1080"));
    assert_eq!(env["http_proxy"], env["ALL_PROXY"]);
    assert!(env["no_proxy"].unwrap().contains("internal.test"));
    let mut args = Vec::new();
    fixed.chromium_args(&mut args);
    assert_eq!(args[0], "--proxy-server=socks5://[::1]:1080");
    let mut cmd = Command::new("unused");
    fixed.apply(&mut cmd);
    Route::direct().apply(&mut cmd);
    assert!(cmd.get_envs().all(|(_, value)| value.is_none()));
    let mut bypass = String::from(LOOPBACK);
    append_bypass(&mut bypass, "*,example.com");
    assert_eq!(bypass, "*");
}

#[tokio::test]
async fn proxy_handles_external_http_but_never_loopback_or_excluded_hosts() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let proxy = MockServer::start().await;
    let local = MockServer::start().await;
    for (server, text) in [(&proxy, "代理"), (&local, "直连")] {
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(text))
            .mount(server)
            .await;
    }
    let route = Route::fixed(&proxy.uri(), LOOPBACK.to_owned(), "internal.test").unwrap();
    let client = route
        .client_builder()
        .resolve("internal.test", *local.address())
        .build()
        .unwrap();
    for (url, expected) in [
        ("http://external.invalid/page".to_owned(), "代理"),
        (local.uri(), "直连"),
        (
            format!("http://internal.test:{}/", local.address().port()),
            "直连",
        ),
    ] {
        assert_eq!(
            client.get(url).send().await.unwrap().text().await.unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn socks5h_sends_destination_name_to_the_proxy() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let route = Route::fixed(
        &format!("socks5h://{}", listener.local_addr().unwrap()),
        LOOPBACK.to_owned(),
        "",
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut hello = [0; 3];
        socket.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 1, 0]);
        socket.write_all(&[5, 0]).await.unwrap();
        let mut header = [0; 5];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(&header[..4], &[5, 1, 0, 3]);
        let mut host = vec![0; header[4] as usize];
        socket.read_exact(&mut host).await.unwrap();
        assert_eq!(host, b"external.invalid");
        assert_eq!(socket.read_u16().await.unwrap(), 80);
        socket
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let mut request = [0; 1024];
        socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
    });
    let response = route
        .client_builder()
        .build()
        .unwrap()
        .get("http://external.invalid/")
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    server.await.unwrap();
}
