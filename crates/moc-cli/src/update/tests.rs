use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn release(tag: &str, available: bool, draft: bool) -> serde_json::Value {
    let assets = if available {
        let name = asset_file_name(tag).unwrap();
        vec![
            serde_json::json!({"name": name, "browser_download_url": "https://example.test/binary"}),
            serde_json::json!({"name": format!("{name}.sha256"), "browser_download_url": "https://example.test/checksum"}),
        ]
    } else {
        Vec::new()
    };
    serde_json::json!({"tag_name": tag, "draft": draft, "assets": assets})
}

fn release_without_checksum(tag: &str) -> serde_json::Value {
    let name = asset_file_name(tag).unwrap();
    serde_json::json!({
        "tag_name": tag,
        "draft": false,
        "assets": [{"name": name, "browser_download_url": "https://example.test/binary"}],
    })
}

#[test]
fn cleanup_only_removes_stale_unlocked_update_files() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("moc");
    std::fs::write(&exe, b"installed").unwrap();
    let updater = Updater::with_api(
        String::new(),
        exe.clone(),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    let old = |name: &str| {
        let path = dir.path().join(name);
        std::fs::File::create(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        path
    };
    let abandoned = old(".moc-update-123-1730000000000000000");
    let pending = old(".moc-update-123-1730000000000000001");
    let lock = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&pending)
        .unwrap();
    lock.lock().unwrap();
    let recent = dir.path().join(".moc-update-123-1730000000000000002");
    std::fs::write(&recent, []).unwrap();
    let unrelated = old(".moc-update-123-notes");
    let backup = old("moc.old-notes");
    updater.cleanup_stale();
    assert!(!abandoned.exists());
    assert!(pending.exists() && recent.exists() && unrelated.exists() && backup.exists());
    assert_eq!(std::fs::read(exe).unwrap(), b"installed");
}
#[test]
fn parses_version_tags() {
    assert_eq!(parse_tag("v1.2.3"), Some(Version::new(1, 2, 3)));
    assert_eq!(parse_tag("1.2.3-rc.2"), Version::parse("1.2.3-rc.2").ok());
    assert_eq!(parse_tag("nightly"), None);
}

#[test]
fn compares_versions() {
    assert!(is_newer("v0.2.0", "0.1.0").unwrap());
    assert!(!is_newer("v0.1.0", "0.1.0").unwrap());
    assert!(!is_newer("v0.1.0-rc.1", "0.1.0").unwrap());
    assert!(is_newer("v0.1.0", "0.1.0-rc.1").unwrap());
    assert!(is_newer("v0.2.0-beta.1", "0.1.9").unwrap());
    assert!(is_newer("v0.2.0-rc.10", "0.2.0-rc.2").unwrap());
    assert!(!is_newer("v0.2.0+build.2", "0.2.0+build.1").unwrap());
}
#[test]
fn update_channel_follows_the_installed_prerelease_family() {
    let stable = Version::parse("0.2.0").unwrap();
    let beta = Version::parse("0.2.0-beta.1").unwrap();
    let rc = Version::parse("0.2.0-rc.1").unwrap();
    let stable_channel = UpdateChannel::for_current(&stable, false);
    let beta_channel = UpdateChannel::for_current(&beta, false);
    let rc_channel = UpdateChannel::for_current(&rc, false);
    let all_channel = UpdateChannel::for_current(&stable, true);

    assert!(stable_channel.allows(&stable));
    assert!(!stable_channel.allows(&beta));
    assert!(beta_channel.allows(&beta));
    assert!(beta_channel.allows(&rc));
    assert!(beta_channel.allows(&stable));
    assert!(rc_channel.allows(&rc));
    assert!(!rc_channel.allows(&beta));
    assert!(rc_channel.allows(&stable));
    assert!(all_channel.allows(&beta));
    assert!(!beta_channel.allows(&Version::parse("0.3.0-nightly.1").unwrap()));
}

#[test]
fn parses_checksums() {
    let hash = "a".repeat(64);
    assert_eq!(parse_checksum(&format!("{hash}  moc\n")).unwrap(), hash);
    assert!(parse_checksum("").is_err());
    assert!(parse_checksum("not-a-hash  moc").is_err());
}

#[test]
fn update_arguments_distinguish_beta_from_exact_versions() {
    use clap::Parser;
    assert!(
        UpdateArgs::try_parse_from(["update", "--beta"])
            .unwrap()
            .beta
    );
    assert_eq!(
        UpdateArgs::try_parse_from(["update", "v0.2.0-rc.1"])
            .unwrap()
            .version
            .as_deref(),
        Some("v0.2.0-rc.1")
    );
    assert!(UpdateArgs::try_parse_from(["update", "--beta", "v0.2.0"]).is_err());
    assert!(UpdateArgs::try_parse_from(["update", "--unknown"]).is_err());
}

#[tokio::test]
async fn selects_highest_available_semver_across_pages_and_channels() {
    use wiremock::matchers::query_param;
    for stable_wins in [false, true] {
        let server = MockServer::start().await;
        let older = vec![serde_json::json!({"tag_name": "v0.1.0"}); 100];
        let mut releases = vec![
            release("v2.0.0", true, false),
            release("v2.1.0-rc.2", true, false),
            release("v2.3.0-alpha.1", true, false),
            release("v2.1.0-rc.10", true, false),
            release("v2.1.0-beta.1", true, false),
            release("v9.0.0", true, true),
            release("v2.1.0-beta.2", false, false),
            release_without_checksum("v2.2.0-beta.1"),
            release("v3.0.0", false, false),
        ];
        if stable_wins {
            releases.push(release("v2.1.0", true, false));
        }
        for (page, body) in [("1", older), ("2", releases)] {
            Mock::given(method("GET"))
                .and(path("/repos/test/moc/releases"))
                .and(query_param("page", page))
                .and(query_param("per_page", "100"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(4)
                .mount(&server)
                .await;
        }
        let updater = Updater::with_api(
            format!("{}/repos/test/moc", server.uri()),
            PathBuf::from("unused"),
            reqwest::Client::builder().no_proxy(),
        )
        .unwrap();
        assert_eq!(
            updater
                .fetch_latest(UpdateChannel::Stable)
                .await
                .unwrap()
                .unwrap()
                .tag_name,
            if stable_wins { "v2.1.0" } else { "v2.0.0" }
        );
        assert_eq!(
            updater
                .fetch_latest(UpdateChannel::Beta)
                .await
                .unwrap()
                .unwrap()
                .tag_name,
            if stable_wins {
                "v2.1.0"
            } else {
                "v2.1.0-rc.10"
            }
        );
        assert_eq!(
            updater
                .fetch_latest(UpdateChannel::Rc)
                .await
                .unwrap()
                .unwrap()
                .tag_name,
            if stable_wins {
                "v2.1.0"
            } else {
                "v2.1.0-rc.10"
            }
        );
        assert_eq!(
            updater
                .fetch_latest(UpdateChannel::All)
                .await
                .unwrap()
                .unwrap()
                .tag_name,
            "v2.3.0-alpha.1"
        );
    }
}
#[tokio::test]
async fn installs_matching_release_asset() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("moc");
    std::fs::write(&exe, b"old").unwrap();

    let payload = b"new moc binary";
    let hash = format!("{:x}", Sha256::digest(payload));
    let Some(asset_name) = asset_file_name("v9.9.9") else {
        return;
    };
    let checksum_name = format!("{asset_name}.sha256");
    let release = serde_json::json!({
        "tag_name": "v9.9.9",
        "assets": [
            {
                "name": asset_name,
                "browser_download_url": format!("{}/asset", server.uri()),
            },
            {
                "name": checksum_name,
                "browser_download_url": format!("{}/checksum", server.uri()),
            },
        ],
    });

    Mock::given(method("GET"))
        .and(path("/repos/test/moc/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![release]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/asset"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(payload))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/checksum"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!("{hash}  {asset_name}\n")))
        .mount(&server)
        .await;

    let updater = Updater::with_api(
        format!("{}/repos/test/moc", server.uri()),
        exe.clone(),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    updater.execute(None, UpdateChannel::Stable).await.unwrap();

    assert_eq!(std::fs::read(&exe).unwrap(), payload);
}
