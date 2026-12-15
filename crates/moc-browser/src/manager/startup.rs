//! WebSocket 启动期的端口文件握手与脱敏诊断。

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::BrowserError;

async fn port_url(file: &Path) -> String {
    loop {
        if let Ok(text) = tokio::fs::read_to_string(file).await {
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            if let (Some(port), Some(path)) = (lines.next(), lines.next())
                && let Ok(port) = port.parse::<u16>()
                && path.starts_with('/')
            {
                return format!("ws://127.0.0.1:{port}{path}");
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

// 不按行读：浏览器可能连续写入不含换行的二进制数据。
const TAIL_BYTES: usize = 8192;

async fn collect(stderr: &mut ChildStderr, tail: &mut VecDeque<u8>) {
    let mut chunk = [0; 4096];
    while let Ok(n) = stderr.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        tail.drain(..(tail.len() + n).saturating_sub(TAIL_BYTES));
        tail.extend(&chunk[..n]);
        debug_assert!(tail.len() <= TAIL_BYTES);
    }
}

/// 只返回固定文本。退出码、路径和单独的锁文件名都不足以判断故障原因。
fn diagnosis(tail: &mut VecDeque<u8>) -> &'static str {
    let bytes = tail.make_contiguous();
    bytes.make_ascii_lowercase();
    let text = String::from_utf8_lossy(bytes);
    if text.contains("profile appears to be in use by another")
        || text.contains("user data directory is already in use")
    {
        "profile_in_use: check for another browser using this profile or choose an isolated profile."
    } else if text.contains("missing x server or $display") || text.contains("cannot open display")
    {
        "display_unavailable: check the display session or use headless mode."
    } else if text.contains("error while loading shared libraries")
        || text.contains("failed to load chrome.dll")
    {
        "missing_runtime: check the browser installation and its runtime libraries."
    } else if text.contains("failed to create a processsingleton") {
        "profile_lock_failed: check profile permissions and lock ownership."
    } else {
        "unknown: check the configured browser and launch environment before retrying."
    }
}

pub(super) async fn wait_for_port(
    file: &Path,
    child: &mut Child,
    limit: Duration,
) -> Result<(String, JoinSet<()>), BrowserError> {
    let mut stderr = child.stderr.take().expect("WebSocket 启动已接管标准错误");
    let mut tail = VecDeque::with_capacity(TAIL_BYTES);
    let mut eof = false;
    let ready = timeout(limit, port_url(file));
    tokio::pin!(ready);
    loop {
        tokio::select! {
            result = &mut ready => {
                let url = result.map_err(|_| BrowserError::Timeout(format!(
                    "waiting for DevToolsActivePort; {}", diagnosis(&mut tail)
                )))?;
                // 启动成功后不再保留内容，任务随浏览器一起释放。
                let mut drain = JoinSet::new();
                if !eof {
                    drain.spawn(async move {
                        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
                    });
                }
                return Ok((url, drain));
            }
            status = child.wait() => {
                let status = status.map_err(|_| BrowserError::Launch("could not wait for browser startup".into()))?;
                // 子进程退出与管道就绪可能乱序；孙进程若继承了写端，也不能一直等 EOF。
                if !eof {
                    let _ = timeout(Duration::from_millis(100), collect(&mut stderr, &mut tail)).await;
                }
                return Err(BrowserError::Launch(format!(
                    "browser exited ({status}) before writing DevToolsActivePort; {}", diagnosis(&mut tail)
                )));
            }
            _ = collect(&mut stderr, &mut tail), if !eof => eof = true,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::process::Stdio;
    use tokio::process::Command;

    const MODE: &str = "MOC_TEST_BROWSER_STARTUP";
    const PORT_FILE: &str = "DevToolsActivePort";

    // 子进程只使用测试临时目录。正常启动后，等父进程发信号才大量写入，验证后台排空。
    fn fake_browser(mode: &str) {
        let mut stderr = std::io::stderr().lock();
        if mode == "ready" {
            std::fs::write(PORT_FILE, "9876\n/devtools/browser/test\n").unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
        }
        if mode == "timeout" {
            std::thread::park();
        }
        writeln!(stderr, "Missing X server or $DISPLAY").unwrap();
        stderr.write_all(&vec![b'x'; 512 * 1024]).unwrap();
        if mode == "busy" {
            writeln!(
                stderr,
                "\nThe profile appears to be in use by another Chromium process"
            )
            .unwrap();
        }
        writeln!(stderr, "private-path ws://localhost:1234/?token=secret").unwrap();
        if mode != "ready" {
            std::process::exit(21);
        }
    }

    #[tokio::test]
    async fn websocket_startup_drains_and_redacts_child_stderr() {
        if let Ok(mode) = std::env::var(MODE) {
            fake_browser(&mode);
            return;
        }
        for mode in ["busy", "unknown", "timeout", "ready"] {
            let dir = tempfile::tempdir().unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "manager::startup::tests::websocket_startup_drains_and_redacts_child_stderr",
                    "--nocapture",
                ])
                .env(MODE, mode)
                .current_dir(dir.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            // Child::wait 会先关闭仍由 Child 持有的标准输入。
            let mut signal = child.stdin.take().unwrap();
            let deadline = if mode == "timeout" {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(5)
            };
            let result = wait_for_port(&dir.path().join(PORT_FILE), &mut child, deadline).await;
            if mode == "ready" {
                let (url, _drain) = result.unwrap();
                assert_eq!(url, "ws://127.0.0.1:9876/devtools/browser/test");
                tokio::io::AsyncWriteExt::write_all(&mut signal, &[1])
                    .await
                    .unwrap();
                assert!(
                    tokio::time::timeout(deadline, child.wait())
                        .await
                        .unwrap()
                        .unwrap()
                        .success()
                );
                continue;
            }
            let error = result.unwrap_err();
            if mode == "timeout" {
                assert!(matches!(error, BrowserError::Timeout(_)));
                child.kill().await.unwrap();
                continue;
            }
            let text = error.to_string();
            assert!(
                text.contains("21")
                    && text.contains(if mode == "busy" {
                        "profile_in_use"
                    } else {
                        "unknown"
                    }),
                "{text}"
            );
            for private in [
                "private-path",
                "localhost",
                "secret",
                "DISPLAY",
                "Chromium process",
            ] {
                assert!(!text.contains(private), "{text}");
            }
        }
    }
}
