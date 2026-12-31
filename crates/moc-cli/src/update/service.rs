//! 进程级更新状态。只缓存展示数据；点安装时按选定标签重新从源站获取附件和校验文件。

use std::sync::Arc;

use moc_shared::update::{Phase, ReleaseNote, UpdateService, UpdateStatus};
use serde::Serialize;
use tokio::sync::watch;

use super::install::{Identity, Progress};
use super::*;

const INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Serialize, Deserialize)]
struct Offer {
    notes: Arc<[ReleaseNote]>,
    size: Option<u64>,
}

impl Offer {
    fn from_releases(releases: Vec<Release>, current: &Version) -> Self {
        let mut notes = Vec::new();
        let mut size = None;
        for release in releases {
            if !eligible(&release.tag_name, current) {
                continue;
            }
            if notes.is_empty() {
                size = asset_file_name(&release.tag_name)
                    .and_then(|name| release.assets.iter().find(|asset| asset.name == name))
                    .and_then(|asset| asset.size);
            }
            notes.push(ReleaseNote {
                tag: release.tag_name,
                body: release.body.unwrap_or_default(),
            });
        }
        Self {
            notes: notes.into(),
            size,
        }
    }
}

fn eligible(tag: &str, current: &Version) -> bool {
    parse_tag(tag).is_some_and(|version| {
        version.cmp_precedence(current).is_gt()
            && UpdateChannel::for_current(current, false).allows(&version)
    })
}

struct Settings {
    home: PathBuf,
    exe: PathBuf,
    original: Option<Identity>,
    disabled: PathBuf,
    cache: PathBuf,
    #[cfg(test)]
    api: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Service {
    settings: Arc<Settings>,
    state: watch::Sender<UpdateStatus>,
    pub(crate) staged: Arc<parking_lot::Mutex<Option<install::Staged>>>,
    pub(crate) coordinated_restart: bool,
}

impl Service {
    pub(crate) fn start(home: PathBuf, exe: PathBuf) -> Self {
        // 只有由发布流程注入版本的构建可以主动访问发布源、替换自己。
        let supported = option_env!("MOC_RELEASE_VERSION").is_some()
            && Version::parse(CURRENT_VERSION).is_ok()
            && asset_file_name(CURRENT_VERSION).is_some();
        let service = Self::new(home, exe, supported);
        if supported {
            let scheduled = service.clone();
            moc_shared::task::spawn(async move {
                loop {
                    let enabled = !scheduled.settings.disabled.exists();
                    scheduled.state.send_if_modified(|s| {
                        if s.auto_check == enabled {
                            return false;
                        }
                        s.auto_check = enabled;
                        true
                    });
                    let mut delay = INTERVAL;
                    if enabled {
                        if let Some((offer, remaining)) = scheduled.cached() {
                            scheduled.state.send_if_modified(|s| {
                                if !s.auto_check
                                    || !matches!(s.phase, Phase::Idle | Phase::Available)
                                {
                                    return false;
                                }
                                Self::publish(s, offer);
                                true
                            });
                            delay = remaining;
                        } else {
                            scheduled.start_check(false);
                        }
                    }
                    tokio::time::sleep(delay).await;
                }
            });
        }
        service
    }

    fn new(home: PathBuf, exe: PathBuf, supported: bool) -> Self {
        let settings = Settings {
            original: Identity::read(&exe).ok(),
            exe,
            disabled: home.join("updates.disabled"),
            cache: home.join("cache").join(format!(
                "updates-{}-{}-{CURRENT_VERSION}.json",
                std::env::consts::OS,
                std::env::consts::ARCH
            )),
            home,
            #[cfg(test)]
            api: None,
        };
        let (state, _) = watch::channel(UpdateStatus {
            phase: if supported {
                Phase::Idle
            } else {
                Phase::Unavailable
            },
            current: CURRENT_VERSION,
            auto_check: supported && !settings.disabled.exists(),
            target: None,
            downloaded: 0,
            total: None,
            bytes_per_second: 0,
            notes: Arc::default(),
            error: None,
        });
        Self {
            settings: Arc::new(settings),
            state,
            staged: Default::default(),
            coordinated_restart: false,
        }
    }

    fn updater(&self) -> Result<Updater> {
        let settings = &self.settings;
        #[cfg(test)]
        if let Some(url) = &settings.api {
            return Updater::with_api(
                url.clone(),
                settings.exe.clone(),
                reqwest::Client::builder().no_proxy(),
            );
        }
        let route = moc_core::config::network::update_route(&settings.home)?;
        let mut updater = Updater::with_api(
            format!("https://api.github.com/repos/{REPO}"),
            settings.exe.clone(),
            route.client_builder(),
        )?;
        updater.original = settings.original.clone();
        Ok(updater)
    }

    fn cached(&self) -> Option<(Offer, Duration)> {
        let path = &self.settings.cache;
        let metadata = path.metadata().ok()?;
        let age = metadata.modified().ok()?.elapsed().ok()?;
        if age >= INTERVAL || metadata.len() > 4 * 1024 * 1024 {
            return None;
        }
        let cached = serde_json::from_slice::<Offer>(&std::fs::read(path).ok()?).ok()?;
        let current = Version::parse(CURRENT_VERSION).ok()?;
        if !cached.notes.iter().all(|n| eligible(&n.tag, &current)) {
            return None;
        }
        Some((cached, INTERVAL - age))
    }

    async fn query(&self) -> Result<Offer> {
        let current = Version::parse(CURRENT_VERSION)?;
        let releases = self
            .updater()?
            .releases(UpdateChannel::for_current(&current, false))
            .await?;
        let offer = Offer::from_releases(releases, &current);
        let path = &self.settings.cache;
        if let Some(parent) = path.parent()
            && let Ok(data) = serde_json::to_vec(&offer)
            && std::fs::create_dir_all(parent).is_ok()
        {
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            if let Ok(mut file) = std::fs::File::create_new(&temp) {
                use std::io::Write;
                if file.write_all(&data).is_ok() {
                    let _ = std::fs::rename(&temp, path);
                }
                let _ = std::fs::remove_file(temp);
            }
        }
        Ok(offer)
    }

    fn publish(s: &mut UpdateStatus, offer: Offer) {
        s.target = offer.notes.first().map(|note| note.tag.clone());
        s.total = offer.size;
        s.notes = offer.notes;
        s.error = None;
        s.phase = if s.target.is_some() {
            Phase::Available
        } else {
            Phase::Idle
        };
    }

    fn start_check(&self, manual: bool) -> bool {
        if !self.state.send_if_modified(|s| {
            if !(manual || s.auto_check)
                || !matches!(s.phase, Phase::Idle | Phase::Available | Phase::Failed)
            {
                return false;
            }
            s.phase = Phase::Checking;
            s.error = None;
            true
        }) {
            return false;
        }
        let service = self.clone();
        moc_shared::task::spawn(async move {
            let result = service.query().await;
            service.state.send_modify(|s| {
                s.phase = if s.target.is_some() {
                    Phase::Available
                } else {
                    Phase::Idle
                };
                match result {
                    Ok(offer) if manual || s.auto_check => Self::publish(s, offer),
                    Err(error) if manual => s.error = Some(error.to_string()),
                    _ => {}
                }
            });
        });
        true
    }

    async fn perform_install(&self, target: &str) -> Result<()> {
        let updater = self.updater()?;
        updater.cleanup_stale();
        let release = updater
            .fetch_tag(target)
            .await?
            .filter(|r| !r.draft && r.tag_name == target)
            .context(t!("cli.update.invalid_release").to_string())?;
        updater
            .install_release(&release, |progress| {
                self.state.send_modify(|s| match progress {
                    Progress::Download {
                        bytes,
                        total,
                        speed,
                    } => {
                        s.downloaded = bytes;
                        s.total = total;
                        s.bytes_per_second = speed;
                    }
                    Progress::Verifying => s.phase = Phase::Verifying,
                    Progress::Installing => s.phase = Phase::Installing,
                });
            })
            .await
    }
}

impl UpdateService for Service {
    fn subscribe(&self) -> watch::Receiver<UpdateStatus> {
        self.state.subscribe()
    }

    fn check(&self) -> bool {
        self.start_check(true)
    }

    fn install(&self, target: &str) -> bool {
        if !self.state.send_if_modified(|s| {
            if !matches!(s.phase, Phase::Available | Phase::Failed)
                || s.target.as_deref() != Some(target)
            {
                return false;
            }
            s.phase = Phase::Downloading;
            s.downloaded = 0;
            s.bytes_per_second = 0;
            s.error = None;
            true
        }) {
            return false;
        }
        let service = self.clone();
        let target = target.to_owned();
        moc_shared::task::spawn(async move {
            let result = service.perform_install(&target).await;
            service.state.send_modify(|s| match result {
                Ok(()) => s.phase = Phase::Ready,
                Err(ref error) if service.coordinated_restart && error.is::<install::Staged>() => {
                    *service.staged.lock() = error.downcast_ref::<install::Staged>().cloned();
                    s.phase = Phase::Ready;
                }
                Err(error) => {
                    s.phase = Phase::Failed;
                    s.error = Some(format!("{error:#}"));
                }
            });
        });
        true
    }

    fn set_auto_check(&self, enabled: bool) -> std::io::Result<()> {
        let path = &self.settings.disabled;
        if enabled {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e);
            }
        } else {
            std::fs::create_dir_all(&self.settings.home)?;
            std::fs::File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
        }
        self.state.send_modify(|s| s.auto_check = enabled);
        if enabled {
            self.start_check(false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
