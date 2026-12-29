//! 跨平台在系统文件管理器中定位并显示本地图片或目录。

use std::path::Path;
use std::process::Stdio;

use moc_i18n::t;
use tokio::process::Command;

/// 在系统文件管理器中打开并高亮选中目标文件（若为目录则直接打开目录）。
pub async fn reveal_in_file_manager(path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        anyhow::bail!(
            "{}",
            t!("web.playground.reveal_file_missing", path = path.display())
        );
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    reveal_impl(&canonical).await
}

#[cfg(target_os = "macos")]
async fn reveal_impl(path: &Path) -> anyhow::Result<()> {
    let mut cmd = Command::from(moc_shared::shell::ChildKind::Helper.command("open"));
    if path.is_file() {
        cmd.arg("-R");
    }
    cmd.arg(path);
    spawn_detached(cmd)
}

#[cfg(windows)]
async fn reveal_impl(path: &Path) -> anyhow::Result<()> {
    let display_path = strip_windows_verbatim_prefix(&path.to_string_lossy());
    let mut cmd = Command::from(moc_shared::shell::ChildKind::Helper.command("explorer.exe"));
    if path.is_file() {
        cmd.arg(format!("/select,{display_path}"));
    } else {
        cmd.arg(display_path);
    }
    spawn_detached(cmd)
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = raw.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        raw.to_owned()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn reveal_impl(path: &Path) -> anyhow::Result<()> {
    let graphical = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()));
    if !graphical {
        anyhow::bail!("{}", t!("web.playground.reveal_no_gui"));
    }
    // 优先通过 freedesktop FileManager1 DBus 接口高亮选中目标文件。
    if path.is_file() {
        let uri = file_uri(path);
        let dbus_ok = Command::from(moc_shared::shell::ChildKind::Helper.command("dbus-send"))
            .args([
                "--session",
                "--dest=org.freedesktop.FileManager1",
                "--type=method_call",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("array:string:{uri}"),
                "string:",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success());
        if dbus_ok {
            return Ok(());
        }
    }
    let target = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let mut cmd = Command::from(moc_shared::shell::ChildKind::Helper.command("xdg-open"));
    cmd.arg(target);
    spawn_detached(cmd)
}

#[cfg(not(any(unix, windows)))]
async fn reveal_impl(_path: &Path) -> anyhow::Result<()> {
    anyhow::bail!("{}", t!("web.playground.reveal_unsupported"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn spawn_detached(mut cmd: Command) -> anyhow::Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    moc_shared::task::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::strip_windows_verbatim_prefix;

    #[test]
    fn strip_windows_verbatim_prefix_handles_local_and_unc_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\moc\img.png"),
            r"C:\Users\moc\img.png"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\img.png"),
            r"\\server\share\img.png"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"C:\Users\moc\img.png"),
            r"C:\Users\moc\img.png"
        );
    }
}
