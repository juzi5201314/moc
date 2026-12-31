//! 安装目录内的临时文件、互斥与平台替换。

use super::*;
use std::fs::File;
use std::time::Instant;
use tokio::io::AsyncWriteExt;

/// 防止长期运行的旧进程覆盖其他进程已装好的新版。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Identity {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    created: std::time::SystemTime,
}

impl Identity {
    pub(super) fn read(path: &Path) -> std::io::Result<Self> {
        let meta = path.metadata()?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&meta),
            #[cfg(windows)]
            created: meta.created()?,
        })
    }
}

pub(super) enum Progress {
    Download {
        bytes: u64,
        total: Option<u64>,
        speed: u64,
    },
    Verifying,
    Installing,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Staged {
    path: PathBuf,
    original: Identity,
    checksum: String,
}

impl std::fmt::Display for Staged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Core 正在使用此程序，更新已暂存，尚未安装：{}",
            self.path.display()
        )
    }
}
impl std::error::Error for Staged {}

#[cfg(feature = "web")]
impl Staged {
    pub(crate) async fn apply(self, exe: &Path) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let _exclusive = loop {
            match crate::shared::image::exclusive(exe) {
                Ok(lock) => break lock,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                Err(error) => return Err(error.into()),
            }
        };
        anyhow::ensure!(
            self.path.parent() == exe.parent()
                && self.path.symlink_metadata()?.is_file()
                && Identity::read(exe)? == self.original,
            "程序或暂存路径已变化"
        );
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(&self.path)?, &mut hash)?;
        verify_sha256(&format!("{:x}", hash.finalize()), &self.checksum)?;
        replace_file(&self.path, exe)?;
        Ok(())
    }
}

struct Pending(PathBuf);

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Updater {
    fn check_original(&self) -> Result<()> {
        let current =
            Identity::read(&self.exe).context(t!("cli.update.install_changed").to_string())?;
        if self.original.as_ref() != Some(&current) {
            bail!("{}", t!("cli.update.install_changed"));
        }
        Ok(())
    }

    pub(super) fn lock_install(&self) -> Result<File> {
        // 锁文件不能随二进制一起更名，也不能在解锁时删除，否则新旧 inode 可同时获锁。
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.exe.with_file_name(".moc-update.lock"))
            .context(t!("cli.update.install_access").to_string())?;
        file.try_lock()
            .context(t!("cli.update.install_busy").to_string())?;
        self.check_original()?;
        Ok(file)
    }

    pub(super) async fn download_and_install(
        &self,
        asset: &Asset,
        expected: &str,
        report: impl Fn(Progress),
    ) -> Result<()> {
        let url = &asset.browser_download_url;
        let mut response = self.download(url).await?;
        let total = asset.size.or_else(|| response.content_length());
        if total.is_some_and(|size| size == 0 || size > MAX_DOWNLOAD_BYTES) {
            bail!("{}", t!("cli.update.download_size"));
        }
        let stamp = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
        let path = self
            .exe
            .with_file_name(format!(".moc-update-{}-{stamp}", std::process::id()));
        let file = File::options()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| {
                t!(
                    "cli.update.create_failed",
                    path = path.display().to_string()
                )
                .into_owned()
            })?;
        let pending = Pending(path);
        let write_error = || {
            t!(
                "cli.update.write_failed",
                path = pending.0.display().to_string()
            )
            .into_owned()
        };
        file.lock().with_context(write_error)?;
        let mut writer =
            tokio::io::BufWriter::with_capacity(256 * 1024, tokio::fs::File::from_std(file));
        let mut hash = Sha256::new();
        let (mut bytes, mut last_bytes, mut last_at) = (0, 0, Instant::now());
        let mut speed = 0;
        report(Progress::Download {
            bytes,
            total,
            speed,
        });
        // 以固定频率采样，不用每个网络包都通知 UI；连接停滞时速率也要回落。
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.reset();
        loop {
            let chunk = tokio::select! {
                result = response.chunk() => result
                    .with_context(|| t!("cli.update.read_failed", url = url.as_str()).into_owned())?,
                _ = tick.tick() => {
                    let elapsed = last_at.elapsed().as_secs_f64();
                    let sample = ((bytes - last_bytes) as f64 / elapsed) as u64;
                    if sample > 0 || speed > 0 {
                        speed = if speed == 0 || sample == 0 { sample } else { (speed * 2 + sample) / 3 };
                        report(Progress::Download {bytes, total, speed});
                    }
                    last_bytes = bytes;
                    last_at = Instant::now();
                    continue;
                }
            };
            let Some(chunk) = chunk else { break };
            moc_llm::record_rx(chunk.len() as u64);
            bytes += chunk.len() as u64;
            if bytes > total.unwrap_or(MAX_DOWNLOAD_BYTES) {
                bail!("{}", t!("cli.update.download_size"));
            }
            writer.write_all(&chunk).await.with_context(write_error)?;
            hash.update(&chunk);
        }
        if bytes == 0 || total.is_some_and(|size| size != bytes) {
            bail!("{}", t!("cli.update.download_size"));
        }
        report(Progress::Download {
            bytes,
            total: Some(bytes),
            speed,
        });
        report(Progress::Verifying);
        verify_sha256(&format!("{:x}", hash.finalize()), expected)?;
        writer.flush().await.with_context(write_error)?;
        let file = writer.into_inner();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = self.exe.metadata()?.permissions().mode() & 0o777;
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .await
                .with_context(|| {
                    t!(
                        "cli.update.chmod_failed",
                        path = pending.0.display().to_string()
                    )
                    .into_owned()
                })?;
        }
        file.sync_all().await.with_context(write_error)?;
        drop(file);
        let _exclusive = match crate::shared::image::exclusive(&self.exe) {
            Ok(guard) => guard,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let staged = pending.0.with_extension("staged");
                std::fs::rename(&pending.0, &staged)?;
                return Err(Staged {
                    path: staged,
                    original: self.original.clone().context("程序身份已变化")?,
                    checksum: expected.to_owned(),
                }
                .into());
            }
            Err(error) => return Err(error.into()),
        };
        self.check_original()?;
        report(Progress::Installing);
        replace_file(&pending.0, &self.exe).context(t!("cli.update.replace_failed").to_string())?;
        Ok(())
    }
}

impl Updater {
    pub(super) fn cleanup_stale(&self) {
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
        std::fs::rename(&old, exe).map_err(|rollback| {
            std::io::Error::new(
                rollback.kind(),
                t!(
                    "cli.update.rollback_failed",
                    path = old.display().to_string()
                )
                .to_string(),
            )
        })?;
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
