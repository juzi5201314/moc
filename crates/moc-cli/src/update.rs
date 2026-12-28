use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use moc_i18n::t;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const REPO: &str = "juzi5201314/moc";
const CURRENT_VERSION: &str = crate::VERSION;
const MAX_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    draft: bool,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

struct Updater {
    client: reqwest::Client,
    api_base: String,
    exe: PathBuf,
}
#[derive(Clone, Copy)]
enum UpdateChannel {
    Stable,
    Beta,
    Rc,
    All,
}

impl UpdateChannel {
    fn for_current(current: &Version, include_all: bool) -> Self {
        if include_all {
            Self::All
        } else if current.pre.is_empty() {
            Self::Stable
        } else if has_prerelease_identifier(current, "rc") {
            Self::Rc
        } else {
            Self::Beta
        }
    }

    fn allows(self, version: &Version) -> bool {
        if version.pre.is_empty() {
            return true;
        }
        match self {
            Self::Stable => false,
            Self::Beta => {
                has_prerelease_identifier(version, "beta")
                    || has_prerelease_identifier(version, "rc")
            }
            Self::Rc => has_prerelease_identifier(version, "rc"),
            Self::All => true,
        }
    }
}

fn has_prerelease_identifier(version: &Version, expected: &str) -> bool {
    version.pre.as_str().split('.').any(|part| part == expected)
}

#[derive(Debug, clap::Parser)]
#[command(name = "moc update", bin_name = "moc update", about = t!("cli.update.help").into_owned())]
pub struct UpdateArgs {
    #[arg(conflicts_with = "beta", help = t!("cli.update.version_help").into_owned())]
    pub version: Option<String>,
    #[arg(long, help = t!("cli.update.beta_help").into_owned())]
    pub beta: bool,
}

pub async fn run(args: UpdateArgs) -> Result<()> {
    let updater = Updater::new()?;
    updater.cleanup_stale();
    let current =
        Version::parse(CURRENT_VERSION).context(t!("cli.update.bad_current").to_string())?;
    updater
        .execute(
            args.version,
            UpdateChannel::for_current(&current, args.beta),
        )
        .await
}

impl Updater {
    fn new() -> Result<Self> {
        let route = moc_core::config::network::update_route(&moc_core::CoreConfig::default().home)?;
        Self::with_api(
            format!("https://api.github.com/repos/{REPO}"),
            std::env::current_exe().context(t!("cli.update.no_exe").to_string())?,
            route.client_builder(),
        )
    }

    fn with_api(api_base: String, exe: PathBuf, builder: reqwest::ClientBuilder) -> Result<Self> {
        moc_llm::ensure_tls_provider();
        let client = builder
            .user_agent(format!("moc-updater/{CURRENT_VERSION}"))
            .timeout(Duration::from_secs(300))
            .build()
            .context(t!("cli.update.no_http_client").to_string())?;
        Ok(Self {
            client,
            api_base,
            exe,
        })
    }

    async fn execute(&self, requested: Option<String>, channel: UpdateChannel) -> Result<()> {
        let release = match requested.as_deref() {
            Some(input) => {
                let release = self.fetch_requested(input).await?;
                let current = Version::parse(CURRENT_VERSION)
                    .context(t!("cli.update.bad_current").to_string())?;
                if parse_tag(&release.tag_name).as_ref() == Some(&current) {
                    println!("{}", t!("cli.update.latest", v = CURRENT_VERSION));
                    return Ok(());
                }
                release
            }
            None => {
                let Some(release) = self.fetch_latest(channel).await? else {
                    bail!("{}", t!("cli.update.no_release"));
                };
                if !is_newer(&release.tag_name, CURRENT_VERSION)? {
                    println!("{}", t!("cli.update.latest", v = CURRENT_VERSION));
                    return Ok(());
                }
                release
            }
        };

        let tag = release.tag_name.as_str();
        let asset = asset_file_name(tag)
            .and_then(|name| release.assets.iter().find(|asset| asset.name == name));
        let Some(asset) = asset else {
            bail!(
                "{}",
                t!(
                    "cli.update.unsupported",
                    tag = tag,
                    platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
                )
            );
        };
        let checksum_name = format!("{}.sha256", asset.name);
        let Some(checksum_asset) = release
            .assets
            .iter()
            .find(|asset| asset.name == checksum_name)
        else {
            bail!(
                "{}",
                t!("cli.update.no_checksum", tag = tag, file = checksum_name)
            );
        };

        println!("{}", t!("cli.update.downloading", tag = tag));
        let checksum = self
            .download_text(&checksum_asset.browser_download_url)
            .await?;
        let expected = parse_checksum(&checksum)?;
        let bytes = self.download_bytes(&asset.browser_download_url).await?;
        verify_sha256(&bytes, &expected)?;
        self.install(&bytes)?;

        println!("{}", t!("cli.update.done", tag = tag, v = CURRENT_VERSION));
        Ok(())
    }

    async fn fetch_latest(&self, channel: UpdateChannel) -> Result<Option<Release>> {
        // GitHub 列表按时间排列，必须遍历所有页才能正确处理补发旧版与预发布版。
        let mut latest: Option<(Version, Release)> = None;
        for page in 1u64.. {
            let mut url = self.release_url(None)?;
            url.query_pairs_mut()
                .append_pair("per_page", "100")
                .append_pair("page", &page.to_string());
            let releases: Vec<Release> = self
                .client
                .get(url)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .context(t!("cli.update.gh_unreachable").to_string())?
                .error_for_status()
                .context(t!("cli.update.gh_failed").to_string())?
                .json()
                .await
                .context(t!("cli.update.gh_parse").to_string())?;
            let last_page = releases.len() < 100;
            for release in releases {
                let Some(version) = parse_tag(&release.tag_name) else {
                    continue;
                };
                if release.draft || !channel.allows(&version) || !has_platform_assets(&release) {
                    continue;
                }
                if latest
                    .as_ref()
                    .is_none_or(|(current, _)| version.cmp_precedence(current).is_gt())
                {
                    latest = Some((version, release));
                }
            }
            if last_page {
                break;
            }
        }
        Ok(latest.map(|(_, release)| release))
    }

    async fn fetch_requested(&self, input: &str) -> Result<Release> {
        let input = input.trim();
        if input.is_empty() {
            bail!("{}", t!("cli.update.empty_version"));
        }
        let mut candidates = vec![input.to_owned()];
        match input.strip_prefix('v') {
            Some(rest) if !rest.is_empty() => candidates.push(rest.to_owned()),
            None => candidates.push(format!("v{input}")),
            Some(_) => {}
        }
        for tag in candidates {
            if let Some(release) = self.fetch_tag(&tag).await? {
                return Ok(release);
            }
        }
        bail!("{}", t!("cli.update.not_found", input = input))
    }

    async fn fetch_tag(&self, tag: &str) -> Result<Option<Release>> {
        let url = self.release_url(Some(tag))?;
        let response = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context(t!("cli.update.gh_unreachable").to_string())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = response
            .error_for_status()
            .context(t!("cli.update.gh_failed").to_string())?;
        response
            .json()
            .await
            .context(t!("cli.update.gh_parse").to_string())
            .map(Some)
    }

    fn release_url(&self, tag: Option<&str>) -> Result<reqwest::Url> {
        let mut url = reqwest::Url::parse(&self.api_base)
            .context(t!("cli.update.bad_api_url").to_string())?;
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| anyhow!("{}", t!("cli.update.bad_api_url")))?;
        segments.push("releases");
        if let Some(tag) = tag {
            segments.push("tags");
            segments.push(tag);
        }
        drop(segments);
        Ok(url)
    }

    async fn download_text(&self, url: &str) -> Result<String> {
        let bytes = self.download_bytes(url).await?;
        String::from_utf8(bytes).context(t!("cli.update.bad_checksum_utf8").to_string())
    }

    async fn download_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .with_context(|| t!("cli.update.download_failed", url = url).into_owned())?;
        let response = response
            .error_for_status()
            .with_context(|| t!("cli.update.download_failed", url = url).into_owned())?;
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| t!("cli.update.read_failed", url = url).into_owned())?
        {
            moc_llm::record_rx(chunk.len() as u64);
            if bytes.len().saturating_add(chunk.len()) > MAX_DOWNLOAD_BYTES {
                return Err(anyhow!("download exceeds {MAX_DOWNLOAD_BYTES} byte limit"))
                    .with_context(|| t!("cli.update.read_failed", url = url).into_owned());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    fn install(&self, bytes: &[u8]) -> Result<()> {
        let dir = self
            .exe
            .parent()
            .context(t!("cli.update.no_dir").to_string())?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = dir.join(format!(".moc-update-{}-{stamp}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .with_context(|| {
                t!("cli.update.create_failed", path = tmp.display().to_string()).into_owned()
            })?;
        let result = (|| {
            // 持锁到替换完成，清扫任务不能删除仍在写入的文件。
            file.lock().with_context(|| {
                t!("cli.update.write_failed", path = tmp.display().to_string()).into_owned()
            })?;
            file.write_all(bytes).with_context(|| {
                t!("cli.update.write_failed", path = tmp.display().to_string()).into_owned()
            })?;
            file.sync_all().with_context(|| {
                t!("cli.update.write_failed", path = tmp.display().to_string()).into_owned()
            })?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&self.exe)
                    .map(|meta| meta.permissions().mode())
                    .unwrap_or(0o755);
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
                    .with_context(|| {
                        t!("cli.update.chmod_failed", path = tmp.display().to_string()).into_owned()
                    })?;
            }

            replace_file(&tmp, &self.exe).context(t!("cli.update.replace_failed").to_string())?;
            Ok(())
        })();
        drop(file);
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn cleanup_stale(&self) {
        let Some(dir) = self.exe.parent() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let backup_prefix = self
            .exe
            .file_name()
            .and_then(|n| n.to_str())
            .map(|name| format!("{name}.old-"));
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let temporary = name
                .strip_prefix(".moc-update-")
                .and_then(|s| s.split_once('-'))
                .is_some_and(|(pid, stamp)| {
                    valid_pid(pid) && stamp.len() == 19 && stamp.bytes().all(|b| b.is_ascii_digit())
                });
            // Windows 安装器用 GUID，内置更新器用 PID；没有可用的新程序时不能动回滚副本。
            let backup = cfg!(windows)
                && backup_prefix
                    .as_deref()
                    .and_then(|prefix| name.strip_prefix(prefix))
                    .is_some_and(|s| {
                        valid_pid(s) || (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    })
                && self.exe.symlink_metadata().is_ok_and(|m| m.is_file());
            if !(temporary || backup) || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            if entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|mtime| {
                    mtime.elapsed().unwrap_or_default() >= Duration::from_secs(86_400)
                })
                && let Ok(file) = std::fs::File::options()
                    .read(true)
                    .write(true)
                    .open(entry.path())
                && file.try_lock().is_ok()
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn valid_pid(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u32>().is_ok()
}

#[cfg(unix)]
fn replace_file(tmp: &Path, exe: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, exe)
}

#[cfg(windows)]
fn replace_file(tmp: &Path, exe: &Path) -> std::io::Result<()> {
    // Windows 允许重命名正在运行的 exe，但不允许直接覆盖；先把旧文件挪走再落新文件。
    let old = exe.with_file_name(format!(
        "{}.old-{}",
        exe.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "moc.exe".into()),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old)?;
    if let Err(err) = std::fs::rename(tmp, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(err);
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn replace_file(_tmp: &Path, _exe: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        t!("cli.update.unsupported_self_update").to_string(),
    ))
}

fn asset_file_name(tag: &str) -> Option<String> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64-musl",
        ("linux", "aarch64") => "linux-aarch64-musl",
        ("macos", "x86_64") => "macos-x86_64",
        ("macos", "aarch64") => "macos-aarch64",
        ("windows", "x86_64") => "windows-x86_64-msvc",
        ("windows", "aarch64") => "windows-aarch64-msvc",
        _ => return None,
    };
    let extension = if cfg!(windows) { ".exe" } else { "" };
    Some(format!("moc-{tag}-{platform}{extension}"))
}

fn has_platform_assets(release: &Release) -> bool {
    let Some(name) = asset_file_name(&release.tag_name) else {
        return true;
    };
    let checksum = format!("{name}.sha256");
    release.assets.iter().any(|asset| asset.name == name)
        && release.assets.iter().any(|asset| asset.name == checksum)
}

fn parse_tag(tag: &str) -> Option<Version> {
    let tag = tag.trim();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    Version::parse(version).ok()
}

fn is_newer(tag: &str, current: &str) -> Result<bool> {
    let latest =
        parse_tag(tag).with_context(|| t!("cli.update.bad_tag", tag = tag).into_owned())?;
    let current = Version::parse(current).context(t!("cli.update.bad_current").to_string())?;
    Ok(latest.cmp_precedence(&current).is_gt())
}

fn parse_checksum(text: &str) -> Result<String> {
    let hash = text
        .split_whitespace()
        .next()
        .context(t!("cli.update.empty_checksum").to_string())?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("{}", t!("cli.update.bad_checksum"));
    }
    Ok(hash.to_ascii_lowercase())
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<()> {
    let actual = format!("{:x}", Sha256::digest(bytes));
    if actual != expected {
        bail!(
            "{}",
            t!(
                "cli.update.verify_failed",
                expected = expected,
                actual = actual
            )
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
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
            .respond_with(
                ResponseTemplate::new(200).set_body_string(format!("{hash}  {asset_name}\n")),
            )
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
}
