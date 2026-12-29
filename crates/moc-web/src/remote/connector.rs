//! 管理前台 cloudflared 进程。输出只提取临时域名和已知错误，不回显原始行。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use moc_shared::shell::ChildKind;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Error, probe};

pub(super) fn executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CLOUDFLARED_PATH") {
        let path = PathBuf::from(path);
        return usable(&path).then_some(path);
    }
    let path = std::env::var_os("PATH")?;
    let program = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|p| usable(p))
}

fn usable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && path.is_file()
    }
}

pub(super) struct Connector {
    pub path: PathBuf,
    pub origin_url: String,
    pub standard: Option<super::storage::Standard>,
}

impl Connector {
    fn command(&self, dir: &Path) -> Command {
        let mut cmd = Command::from(ChildKind::Helper.command(&self.path));
        // 不读取用户的默认隧道或凭据文件；保留 Helper 注入的网络策略。
        for key in std::env::vars_os().map(|(key, _)| key) {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("TUNNEL_")
                || name.starts_with("CLOUDFLARED_")
                || name == "QUICK_TUNNEL_SERVICE"
            {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(dir)
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .args(["tunnel", "--config"])
            .arg(dir.join("config.yml"))
            .args(["--no-autoupdate", "--metrics", "127.0.0.1:0", "--pidfile"])
            .arg(dir.join("pid"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(standard) = &self.standard {
            cmd.arg("run").env("TUNNEL_TOKEN", &standard.token);
        } else {
            cmd.arg("--url").arg(&self.origin_url);
        }
        cmd
    }

    /// 无论回源失败、主动停止还是子进程退出，先关入口再等待进程回收。
    pub async fn run(
        self,
        stop: CancellationToken,
        serve: impl AsyncFnOnce(String) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut scratch = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            scratch.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = scratch
            .prefix("moc-tunnel-")
            .tempdir()
            .map_err(|_| Error::Storage)?;
        tokio::fs::write(dir.path().join("config.yml"), b"{}\n")
            .await
            .map_err(|_| Error::Storage)?;
        if stop.is_cancelled() {
            return Ok(());
        }
        let mut child = self
            .command(dir.path())
            .spawn()
            .map_err(|_| Error::Missing)?;
        let pid = child.id().expect("刚启动的连接器有进程号").to_string();
        let stdout = child.stdout.take().expect("已管道化标准输出");
        let stderr = child.stderr.take().expect("已管道化标准错误");
        let (tx, rx) = watch::channel(Report::default());
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            _ = async { tokio::join!(child.wait(), monitor(stdout, &tx), monitor(stderr, &tx)).0 } => {
                Err(if tx.borrow().invalid_token { Error::Token } else { Error::Disconnected })
            },
            result = async {
                let known = self.standard.map(|s| s.domain);
                let host = registered(dir.path(), &pid, known, rx).await?;
                serve(host).await
            } => result,
        };
        stop.cancel();
        if child.id().is_some() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        result
    }
}

#[derive(Default)]
struct Report {
    domain: Option<String>,
    invalid_token: bool,
}

async fn registered(
    dir: &Path,
    pid: &str,
    mut domain: Option<String>,
    report: watch::Receiver<Report>,
) -> Result<String, Error> {
    let file = dir.join("pid");
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            if report.borrow().invalid_token {
                return Err(Error::Token);
            }
            if domain.is_none() {
                domain = report.borrow().domain.clone();
            }
            if let Some(host) = &domain
                && tokio::fs::read_to_string(&file)
                    .await
                    .is_ok_and(|s| s.trim() == pid)
            {
                return Ok(host.clone());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .map_err(|_| Error::Disconnected)?
}

fn parse(line: &[u8], tx: &watch::Sender<Report>) {
    let line = String::from_utf8_lossy(line);
    let lower = line.to_ascii_lowercase();
    let need_domain = tx.borrow().domain.is_none();
    if lower.contains("unauthorized")
        || lower.contains("invalid tunnel secret")
        || lower.contains("token provided is not valid")
        || lower.contains("invalid token")
    {
        tx.send_modify(|report| report.invalid_token = true);
    } else if need_domain && let Some(domain) = probe::quick_domain(&line) {
        tx.send_modify(|report| report.domain = Some(domain));
    }
}

async fn monitor(mut pipe: impl AsyncRead + Unpin, tx: &watch::Sender<Report>) {
    let mut buf = [0; 4096];
    let mut line = Vec::new();
    while let Ok(n) = pipe.read(&mut buf).await {
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            if byte == b'\n' {
                if line.len() < 8192 {
                    parse(&line, tx);
                }
                line.clear();
            } else if line.len() < 8192 {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() && line.len() < 8192 {
        parse(&line, tx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn quick_address_alone_does_not_signal_registration() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = watch::channel(Report::default());
        monitor(&b"| https://demo.trycloudflare.com |\n"[..], &tx).await;
        let mut ready = std::pin::pin!(registered(dir.path(), "33", None, rx));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut ready)
                .await
                .is_err()
        );
        std::fs::write(dir.path().join("pid"), "33").unwrap();
        assert_eq!(ready.await.unwrap(), "demo.trycloudflare.com");
    }

    #[cfg(unix)]
    fn fake(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-connector");
        std::fs::write(
            &path,
            r#"#!/bin/sh
case "$*" in *fixture-secret*) exit 4;; esac
if [ "$TUNNEL_TOKEN" = invalid ]; then echo 'Unauthorized: Invalid tunnel secret' >&2; exit 1; fi
if [ "$TUNNEL_TOKEN" != fixture-secret ]; then echo '| https://test.trycloudflare.com |'; fi
echo $$ > pid
exec sleep 10
"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_start_cancel_and_failed_origin_keep_the_workbench_listener() {
        use super::super::{Remote, Start};
        let dir = tempfile::tempdir().unwrap();
        let path = fake(dir.path());
        let (listener, _) = crate::listen(0, false).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let remote = Remote::new(dir.path().to_owned(), addr, dir.path().to_owned());
        assert_eq!(remote.snapshot().await.origin_url, format!("http://{addr}"));
        let request = || Start::Standard {
            domain: "moc.example.org".into(),
            token: Some("fixture-secret".into()),
            auto_start: true,
        };
        let launch = || remote.launch(request(), Some(path.clone()), |_| std::future::pending());
        let (first, second) = tokio::join!(launch(), launch());
        assert!(matches!(
            (&first, &second),
            (Ok(_), Err(Error::Busy)) | (Err(Error::Busy), Ok(_))
        ));
        let id = first.or(second).unwrap();
        assert!(remote.pair(id).await.is_err());
        remote.stop(id).await.unwrap();
        assert!(remote.store.load().unwrap().standard.is_some());
        let mut changes = remote.changes.subscribe();
        let next = remote
            .launch(request(), Some(path.clone()), |_| async {
                Err(Error::Origin)
            })
            .await
            .unwrap();
        assert_ne!(id, next);
        assert_eq!(remote.stop(id).await, Err(Error::Busy));
        tokio::time::timeout(Duration::from_secs(3), async {
            while remote.snapshot().await.id.is_some() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(remote.snapshot().await.error, Some(Error::Origin));
        assert!(remote.store.load().unwrap().auto_start.is_none());
        let quick = remote
            .launch(Start::Quick, Some(path), |_| async { Ok(()) })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while remote.snapshot().await.url.is_none() {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(remote.pair(quick).await.is_ok());
        remote.stop(quick).await.unwrap();
        assert!(remote.snapshot().await.url.is_none());
        assert_eq!(listener.local_addr().unwrap(), addr);
        remote.forget().await.unwrap();
        assert!(remote.store.load().unwrap().standard.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auto_connect_follows_the_selected_directory_and_explicit_stop_disables_it() {
        use super::super::{Remote, Start};
        let dir = tempfile::tempdir().unwrap();
        let path = fake(dir.path());
        let home = dir.path().to_owned();
        let instance =
            |port| Remote::new(home.clone(), ([127, 0, 0, 1], port).into(), home.clone());
        let start = async |remote: &Remote, request| {
            let mut changes = remote.changes.subscribe();
            let id = remote
                .launch(request, Some(path.clone()), |_| async { Ok(()) })
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while remote.snapshot().await.url.is_none() {
                    changes.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
            id
        };
        let first = instance(8080);
        start(
            &first,
            Start::Standard {
                domain: "moc.example.org".into(),
                token: Some("fixture-secret".into()),
                auto_start: true,
            },
        )
        .await;
        let ticket = first.snapshot().await.ticket.unwrap();
        assert_eq!(first.store.load().unwrap().auto_start, Some(home.clone()));
        first.close().await;
        let other = Remote::new(home.clone(), first.addr, home.join("other"));
        other.resume().await;
        assert!(other.snapshot().await.id.is_none());
        assert!(other.snapshot().await.error.is_none());
        let restarted = instance(8081);
        let id = start(&restarted, Start::Resume).await;
        assert_eq!(
            restarted.snapshot().await.ticket.as_deref(),
            Some(ticket.as_str())
        );
        restarted.stop(id).await.unwrap();
        assert!(restarted.store.load().unwrap().auto_start.is_none());
        let stopped = instance(8080);
        stopped.resume().await;
        assert!(stopped.snapshot().await.id.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_connector_uses_environment_and_is_reaped_on_stop_and_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = fake(dir.path());
        for token in [None, Some("fixture-secret"), Some("invalid")] {
            let stop = CancellationToken::new();
            let connector = Connector {
                path: path.clone(),
                origin_url: "http://127.0.0.1:38001".into(),
                standard: token.map(|t| super::super::storage::Standard {
                    token: t.to_owned(),
                    domain: "test.example.org".into(),
                }),
            };
            let command = connector.command(dir.path());
            let args = command.as_std().get_args().collect::<Vec<_>>();
            assert_eq!(
                args.contains(&std::ffi::OsStr::new("--url")),
                token.is_none()
            );
            assert_eq!(
                args.contains(&std::ffi::OsStr::new(&connector.origin_url)),
                token.is_none()
            );
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                connector.run(stop.clone(), async |domain| {
                    assert_eq!(
                        domain,
                        if token.is_none() {
                            "test.trycloudflare.com"
                        } else {
                            "test.example.org"
                        }
                    );
                    stop.cancel();
                    std::future::pending().await
                }),
            )
            .await
            .unwrap();
            assert_eq!(
                result,
                if token == Some("invalid") {
                    Err(Error::Token)
                } else {
                    Ok(())
                }
            );
            assert!(stop.is_cancelled());
        }
    }
}
