//! 设置控件按需发现宿主机程序；配置读写、搜索和字段重建不触发扫描。

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use moc_i18n::t;
use moc_protocol::{BrowserProbeResult, ChoiceOption, ExecutableKind};
use parking_lot::Mutex;

use crate::shell::{self, ShellChoice};

type Scan<T> = Shared<BoxFuture<'static, Result<T, String>>>;

// 已完成的任务本身就是进程级快照。只在取任务时加锁，刷新也复用正在扫描的任务。
struct Discovery<T>(Mutex<Option<Scan<T>>>);

impl<T: Clone + Send + Sync + 'static> Discovery<T> {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn get(&self, refresh: bool, scan: impl FnOnce() -> T + Send + 'static) -> Scan<T> {
        let mut slot = self.0.lock();
        if let Some(task) = slot.as_ref()
            && match task.peek() {
                None => true,
                Some(result) => !refresh && result.is_ok(),
            }
        {
            return task.clone();
        }
        let task = async move {
            moc_shared::task::spawn_blocking(scan)
                .await
                .map_err(|err| err.to_string())
        }
        .boxed()
        .shared();
        *slot = Some(task.clone());
        task
    }
}

static BROWSERS: Discovery<BrowserProbeResult> = Discovery::new();
static SHELLS: Discovery<(Option<&'static ShellChoice>, Vec<ShellChoice>)> = Discovery::new();

pub(super) async fn browsers(refresh: bool) -> Result<BrowserProbeResult, String> {
    // 安装路径可以缓存，运行中的 CDP 端点则每次打开选择器都重新确认。
    // 自动启动只使用可执行文件的 resolved，绝不自动附加外部实例。
    let (installed, endpoints) = tokio::join!(
        BROWSERS.get(refresh, super::browser_api::probe_report),
        moc_browser::discovery::probe_local_cdp(),
    );
    let mut report = installed?;
    report
        .candidates
        .extend(
            endpoints
                .into_iter()
                .map(|endpoint| moc_protocol::BrowserCandidateInfo {
                    name: endpoint.name,
                    version: Some(endpoint.version),
                    origin: moc_protocol::BrowserOrigin::Cdp,
                    path: endpoint.url,
                    usable: true,
                    note: None,
                }),
        );
    Ok(report)
}

pub(super) async fn choices(
    kind: ExecutableKind,
    refresh: bool,
) -> Result<Vec<ChoiceOption>, String> {
    // 只缓存探测结果，避免切换语言后仍显示旧的自动选择说明。
    match kind {
        ExecutableKind::Shell => {
            let (default, available) = SHELLS
                .get(refresh, || (shell::detect(), shell::available()))
                .await?;
            let auto = match default {
                Some(shell) => t!("core.shell.auto_detected", shell = shell.display_summary()),
                None => t!("core.shell.auto_unavailable"),
            };
            let mut choices = vec![ChoiceOption::new("auto", &auto)];
            choices.extend(available.into_iter().map(|shell| ChoiceOption {
                label: shell.display_summary(),
                value: shell.program.to_string_lossy().into_owned(),
            }));
            Ok(choices)
        }
        ExecutableKind::Browser => {
            let report = browsers(refresh).await?;
            let name = |browser: &moc_protocol::BrowserCandidateInfo| match &browser.version {
                Some(version) => format!("{} {version}", browser.name),
                None => browser.name.clone(),
            };
            let auto = match &report.resolved {
                Some(browser) => t!("core.browser.auto_detected", browser = name(browser)),
                None => t!("core.browser.auto_unavailable"),
            };
            let mut choices = vec![ChoiceOption::new("auto", &auto)];
            for browser in report.candidates.into_iter().filter(|item| item.usable) {
                let prefix = if browser.origin == moc_protocol::BrowserOrigin::Cdp {
                    "CDP · "
                } else {
                    ""
                };
                choices.push(ChoiceOption {
                    label: format!("{prefix}{} ({})", name(&browser), browser.path),
                    value: browser.path,
                });
            }
            Ok(choices)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn readers_share_cold_scan_and_concurrent_refresh() {
        let cache = Discovery::new();
        let first = cache.get(false, || 1);
        let concurrent = cache.get(false, || 2);
        assert_eq!(tokio::join!(first, concurrent), (Ok(1), Ok(1)));
        assert_eq!(cache.get(false, || 3).await, Ok(1));
        let refresh = cache.get(true, || 4);
        let other = cache.get(true, || 5);
        assert_eq!(tokio::join!(refresh, other), (Ok(4), Ok(4)));
        assert_eq!(cache.get(false, || 6).await, Ok(4));
    }
}
