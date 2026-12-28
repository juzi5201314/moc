//! 前端空闲时展示的一句话提示；随 `initialize` 下发，前端负责随机挑选与轮换。
//!
//! 文案约定：一句话、不提具体按键（各前端键位不同），只讲命令、配置与概念；
//! 反引号包住的片段由前端按代码样式渲染。

use std::path::Path;

use crate::shell::{self, ShellKind};
use moc_protocol::{StartupTip, StartupTipAction};

const TIP_KEYS: &[&str] = &[
    "core.tips.tip_01",
    "core.tips.tip_02",
    "core.tips.tip_03",
    "core.tips.tip_04",
    "core.tips.tip_05",
    "core.tips.tip_06",
    "core.tips.tip_07",
    "core.tips.tip_08",
    "core.tips.tip_09",
    "core.tips.tip_10",
    "core.tips.tip_11",
    "core.tips.tip_12",
    "core.tips.tip_13",
    "core.tips.tip_14",
    "core.tips.tip_15",
    "core.tips.tip_16",
    "core.tips.tip_17",
    "core.tips.tip_18",
    "core.tips.tip_19",
];

pub fn tips() -> Vec<String> {
    TIP_KEYS
        .iter()
        .map(|key| moc_i18n::t!(*key).into_owned())
        .collect()
}

/// 只有交互前端申请建议；非 Windows、脚本与 CI 均不触碰首次启动标记。
pub(crate) async fn startup(
    requested: bool,
    config: &crate::config::ResolvedConfig,
) -> Option<StartupTip> {
    if !requested || !cfg!(windows) || std::env::var_os("CI").is_some() {
        return None;
    }
    let home = config.home.clone();
    let configured = config.tools.bash.shell.clone();
    moc_shared::task::spawn_blocking(move || {
        first_windows_tip(
            &home,
            &configured,
            || shell::detect().map(|choice| choice.kind),
            || {
                shell::available()
                    .iter()
                    .any(|s| s.kind == ShellKind::GitBash)
            },
        )
    })
    .await
    .ok()?
}

fn first_windows_tip(
    home: &Path,
    configured: &str,
    detect: impl FnOnce() -> Option<ShellKind>,
    git_available: impl FnOnce() -> bool,
) -> Option<StartupTip> {
    // 原子创建让不同进程和浏览器标签页共享一次机会。首次不符合条件，以后也不补弹。
    std::fs::create_dir_all(home).ok()?;
    std::fs::File::create_new(home.join(".windows-shell-tip")).ok()?;
    if !shell::is_auto(configured) || detect() != Some(ShellKind::PowerShell) {
        return None;
    }
    Some(if git_available() {
        StartupTip {
            message: moc_i18n::t!("core.shell.switch_git_bash").into_owned(),
            action: StartupTipAction::OpenShellSettings,
        }
    } else {
        StartupTip {
            message: moc_i18n::t!("core.shell.install_git_bash").into_owned(),
            action: StartupTipAction::InstallGitBash,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_shell_tip_belongs_to_the_first_interactive_launch() {
        let root = tempfile::tempdir().unwrap();
        let powershell = || Some(ShellKind::PowerShell);
        let home = root.path().join("shared");
        std::thread::scope(|scope| {
            let claim = || first_windows_tip(&home, "auto", powershell, || false);
            let other = scope.spawn(claim);
            let tips = [claim(), other.join().unwrap()];
            let mut claimed = tips.into_iter().flatten();
            assert_eq!(
                claimed.next().unwrap().action,
                StartupTipAction::InstallGitBash
            );
            assert!(claimed.next().is_none());
        });
        let installed = root.path().join("installed");
        let tip = first_windows_tip(&installed, "", powershell, || true).unwrap();
        assert_eq!(tip.action, StartupTipAction::OpenShellSettings);
        for (value, active) in [("pwsh", ShellKind::PowerShell), ("auto", ShellKind::Bash)] {
            let home = root.path().join(value);
            assert!(first_windows_tip(&home, value, || Some(active), || false).is_none());
            assert!(first_windows_tip(&home, "auto", powershell, || false).is_none());
        }
    }
}
