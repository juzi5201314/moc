use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn wait(rx: &mut watch::Receiver<UpdateStatus>, phase: Phase) -> UpdateStatus {
    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|s| s.phase == phase))
        .await
        .unwrap()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn restart_checks_for_updates_despite_fresh_cache() {
    let Some(name) = asset_file_name("v9.9.9") else {
        return;
    };
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let service = || {
        let mut service = Service::new(dir.path().into(), dir.path().join("moc"), true);
        Arc::get_mut(&mut service.settings).unwrap().api = Some(server.uri());
        service
    };
    Mock::given(method("GET"))
        .and(path("/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let release = serde_json::json!({
        "tag_name": "v9.9.9",
        "assets": [
            { "name": name, "browser_download_url": "" },
            { "name": format!("{name}.sha256"), "browser_download_url": "" },
        ]
    });
    Mock::given(method("GET"))
        .and(path("/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json([release]))
        .expect(1)
        .mount(&server)
        .await;

    service().query().await.unwrap();
    let restarted = service();
    assert!(restarted.cached().unwrap().0.notes.is_empty());
    let mut rx = restarted.subscribe();
    moc_shared::task::spawn(restarted.run_checks());
    let offer = wait(&mut rx, Phase::Available).await;
    assert_eq!(offer.target.as_deref(), Some("v9.9.9"));
}

#[tokio::test]
async fn shared_install_requires_offered_version_and_preserves_original_on_failure() {
    let Some(name) = asset_file_name("v9.9.9") else {
        return;
    };
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("moc");
    std::fs::write(&exe, b"old").unwrap();
    let mut service = Service::new(dir.path().into(), exe.clone(), true);
    Arc::get_mut(&mut service.settings).unwrap().api = Some(server.uri());
    let mut one = service.subscribe();
    let mut two = service.subscribe();
    let payload = b"updated";
    let release = serde_json::json!({
        "tag_name": "v9.9.9", "body": "### Changes",
        "assets": [
            { "name": name, "size": payload.len(), "browser_download_url": format!("{}/bin", server.uri()) },
            { "name": format!("{name}.sha256"), "browser_download_url": format!("{}/checksum", server.uri()) },
        ]
    });
    let earlier = serde_json::json!({
        "tag_name": "v9.9.8", "body": "older",
        "assets": [
            { "name": name.replace("9.9.9", "9.9.8"), "browser_download_url": "" },
            { "name": format!("{}.sha256", name.replace("9.9.9", "9.9.8")), "browser_download_url": "" },
        ]
    });
    Mock::given(method("GET"))
        .and(path("/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json([&earlier, &release]))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/releases/tags/v9.9.9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&release))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/checksum"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!("{:x}", Sha256::digest(payload))),
        )
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"corrupt"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(payload))
        .expect(1)
        .mount(&server)
        .await;

    service.set_auto_check(false).unwrap();
    assert!(!service.start_check(false));
    assert!(service.check());
    assert!(!service.check());
    let offer = wait(&mut one, Phase::Available).await;
    assert_eq!(offer.target.as_deref(), Some("v9.9.9"));
    assert_eq!(offer.total, Some(payload.len() as u64));
    assert_eq!(offer.notes[0].body, "### Changes");
    assert_eq!(service.cached().unwrap().0.notes[1].tag, "v9.9.8");
    assert!(!service.install("v9.9.8"));
    assert!(service.install("v9.9.9"));
    assert!(!service.install("v9.9.9"));
    assert!(wait(&mut two, Phase::Failed).await.error.is_some());
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    assert!(service.install("v9.9.9"));
    assert_eq!(
        wait(&mut one, Phase::Ready).await.downloaded,
        payload.len() as u64
    );
    assert_eq!(two.borrow().phase, Phase::Ready);
    assert!(!service.check());
    assert_eq!(std::fs::read(&exe).unwrap(), payload);
}

#[cfg(feature = "web")]
#[tokio::test]
async fn embedded_web_stages_until_the_core_releases_the_image() {
    let Some(name) = asset_file_name("v9.9.9") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("moc");
    std::fs::write(&exe, b"old").unwrap();
    let image = crate::shared::image::shared(&exe).unwrap();
    let server = MockServer::start().await;
    let mut service = Service::new(dir.path().into(), exe.clone(), true);
    Arc::get_mut(&mut service.settings).unwrap().api = Some(server.uri());
    let mut rx = service.subscribe();
    service.state.send_modify(|s| {
        s.phase = Phase::Available;
        s.target = Some("v9.9.9".into());
    });
    let payload = b"new";
    let release = serde_json::json!({
        "tag_name": "v9.9.9",
        "assets": [
            { "name": name, "browser_download_url": format!("{}/bin", server.uri()) },
            { "name": format!("{name}.sha256"), "browser_download_url": format!("{}/checksum", server.uri()) },
        ]
    });
    let checksum = format!("{:x}", Sha256::digest(payload));
    for (url, response) in [
        (
            "/releases/tags/v9.9.9",
            ResponseTemplate::new(200).set_body_json(release),
        ),
        (
            "/checksum",
            ResponseTemplate::new(200).set_body_string(checksum),
        ),
        ("/bin", ResponseTemplate::new(200).set_body_bytes(payload)),
    ] {
        Mock::given(path(url))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    assert!(service.install("v9.9.9"));
    let status = tokio::time::timeout(
        Duration::from_secs(5),
        rx.wait_for(|s| matches!(s.phase, Phase::Ready | Phase::Failed)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status.phase, Phase::Ready, "{:?}", status.error);
    assert!(status.error.is_none());
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    let staged = service.staged.lock().take().unwrap();
    drop(image);
    staged.apply(&exe).unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), payload);
}

#[test]
fn development_build_rejects_network_and_install_actions() {
    let service = Service::new(PathBuf::new(), PathBuf::new(), false);
    assert!(!service.check());
    assert!(!service.install("v1.0.0"));
    assert_eq!(service.subscribe().borrow().phase, Phase::Unavailable);
}
