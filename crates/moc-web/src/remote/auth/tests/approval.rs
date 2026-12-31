use super::*;
use serde_json::json;

#[tokio::test]
async fn tunnel_approval_is_local_single_use_and_independent_of_login_links() {
    for standard in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (listener, _) = crate::listen(0, false).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let remote = fixture(dir.path(), standard, addr.port()).await;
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
        let post = |path: &str| {
            client
                .post(format!("{local}{path}"))
                .header("host", HOST)
                .header("origin", ORIGIN)
                .header("x-forwarded-proto", "https")
        };
        let status =
            async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
        let manage = |action: &str, id: &str, allow: bool| {
            client
                .post(format!("{local}/remote?token=local-fixture"))
                .header("origin", &local)
                .header("content-type", "application/json")
                .body(json!({"action":action, "id":id, "allow":allow}).to_string())
        };
        let link = remote.pair(1).await.unwrap();
        assert_eq!(
            status(post("/auth/request").header("sec-fetch-site", "cross-site")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(
                client
                    .post(format!("{local}/auth/request"))
                    .header("origin", &local)
            )
            .await,
            StatusCode::NOT_FOUND
        );
        let request = post("/auth/request")
            .header("user-agent", "Firefox/1 Linux")
            .send()
            .await
            .unwrap();
        let flags = request.headers()[header::SET_COOKIE].to_str().unwrap();
        for flag in [
            "__Host-",
            "Secure",
            "HttpOnly",
            "SameSite=Strict",
            "Max-Age=120",
        ] {
            assert!(flags.contains(flag));
        }
        let receipt = cookie_pair(&request).to_owned();
        let code: String = serde_json::from_str(&request.text().await.unwrap()).unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        let claim = || post("/auth/claim").header("cookie", &receipt);
        assert_eq!(status(claim()).await, StatusCode::ACCEPTED);
        assert_eq!(
            status(post("/auth/request").header("cookie", &receipt)).await,
            StatusCode::OK
        );
        let snapshot = serde_json::to_value(remote.snapshot().await).unwrap();
        assert!(
            !snapshot
                .to_string()
                .contains(receipt.split_once('=').unwrap().1)
        );
        let pending = snapshot["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["code"], code);
        assert_eq!(pending[0]["origin"], ORIGIN);
        assert_eq!(pending[0]["name"], "Firefox · Linux");
        assert_eq!(snapshot["direct"]["pending"], json!([]));
        let id = pending[0]["id"].as_str().unwrap();
        assert_eq!(
            status(post("/remote?token=local-fixture")).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(manage("direct_decide", id, true)).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(manage("tunnel_decide", id, true)).await,
            StatusCode::OK
        );
        assert_eq!(
            status(manage("tunnel_decide", id, false)).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(post("/auth/claim").body(code)).await,
            StatusCode::GONE
        );
        let (one, two) = tokio::join!(claim().send(), claim().send());
        let mut results = [one.unwrap(), two.unwrap()];
        results.sort_by_key(|r| r.status());
        assert_eq!(results[0].status(), StatusCode::OK);
        assert_eq!(results[1].status(), StatusCode::GONE);
        let device = &results[0].headers()[header::SET_COOKIE];
        assert_eq!(device.to_str().unwrap().contains("Max-Age="), standard);
        let session = remote.authorize(1, &credential(device)).await.unwrap();
        assert_eq!(
            remote.store.load().unwrap().devices.len(),
            usize::from(standard)
        );
        let cookie = cookie_pair(&results[0]);
        assert_eq!(
            post("/auth/request")
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "true"
        );
        let next = post("/auth/request").send().await.unwrap();
        let receipt = cookie_pair(&next);
        assert_eq!(
            status(
                post("/auth")
                    .header("cookie", receipt)
                    .body(ticket(&link).to_owned())
            )
            .await,
            StatusCode::OK
        );
        assert!(remote.snapshot().await.pending.is_empty());
        assert_eq!(
            status(post("/auth/claim").header("cookie", receipt)).await,
            StatusCode::GONE
        );
        let last = post("/auth/request").send().await.unwrap();
        let receipt = cookie_pair(&last);
        let state = serde_json::to_value(remote.snapshot().await).unwrap();
        let id = state["pending"][0]["id"].as_str().unwrap();
        assert_eq!(
            status(manage("tunnel_decide", id, true)).await,
            StatusCode::OK
        );
        remote.revoke(None).await.unwrap();
        assert!(session.is_cancelled());
        assert_eq!(
            status(post("/auth/claim").header("cookie", receipt)).await,
            StatusCode::GONE
        );
        server.abort();
    }
}
