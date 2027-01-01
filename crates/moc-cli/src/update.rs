//! GitHub Releases 选版与自更新。命令行和常驻前端共用同一条下载、验证与安装路径。
mod install;
#[cfg(feature = "web")]
pub(crate) use install::Staged;
#[cfg(any(feature = "web", feature = "tui"))]
mod service;
#[cfg(any(feature = "web", feature = "tui"))]
pub(crate) use service::Service;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use moc_i18n::t;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const REPO: &str = "juzi5201314/moc";
const CURRENT_VERSION: &str = crate::VERSION;
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    draft: bool,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
}

struct Updater {
    client: reqwest::Client,
    api_base: String,
    exe: PathBuf,
    original: Option<install::Identity>,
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
            original: install::Identity::read(&exe).ok(),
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

        println!(
            "{}",
            t!("cli.update.downloading", tag = release.tag_name.as_str())
        );
        self.install_release(&release, |_| {}).await?;
        println!(
            "{}",
            t!(
                "cli.update.done",
                tag = release.tag_name.as_str(),
                v = CURRENT_VERSION
            )
        );
        Ok(())
    }

    async fn install_release(
        &self,
        release: &Release,
        report: impl Fn(install::Progress),
    ) -> Result<()> {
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

        let _lock = self.lock_install()?;
        let checksum = self
            .download_checksum(&checksum_asset.browser_download_url)
            .await?;
        let expected = parse_checksum(&checksum)?;
        self.download_and_install(asset, &expected, report).await
    }

    async fn fetch_latest(&self, channel: UpdateChannel) -> Result<Option<Release>> {
        Ok(self.releases(channel).await?.into_iter().next())
    }

    async fn releases(&self, channel: UpdateChannel) -> Result<Vec<Release>> {
        // GitHub 按时间而非版本排序，补发旧版时也必须跨页比较。
        let mut matches = Vec::new();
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
                matches.push((version, release));
            }
            if last_page {
                break;
            }
        }
        matches.sort_by(|(a, _), (b, _)| b.cmp_precedence(a));
        Ok(matches.into_iter().map(|(_, release)| release).collect())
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

    async fn download(&self, url: &str) -> Result<reqwest::Response> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .with_context(|| t!("cli.update.download_failed", url = url).into_owned())?;
        let response = response
            .error_for_status()
            .with_context(|| t!("cli.update.download_failed", url = url).into_owned())?;
        Ok(response)
    }

    async fn download_checksum(&self, url: &str) -> Result<String> {
        let mut response = self.download(url).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| t!("cli.update.read_failed", url = url).into_owned())?
        {
            moc_llm::record_rx(chunk.len() as u64);
            if bytes.len().saturating_add(chunk.len()) > 4096 {
                bail!("{}", t!("cli.update.bad_checksum"));
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).context(t!("cli.update.bad_checksum_utf8").to_string())
    }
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

fn verify_sha256(actual: &str, expected: &str) -> Result<()> {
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
mod tests;
