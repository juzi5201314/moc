//! 优先沿用进程显式环境；没有代理变量时才读取当前用户的系统设置。
//! 只访问已知的系统配置接口，不执行 PAC、不扫描端口，也不猜测 WSL 网关。

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Endpoints, LOOPBACK, append_bypass, endpoint};

fn variable(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var(name.to_ascii_lowercase())
                .ok()
                .filter(|s| !s.is_empty())
        })
}

pub(super) fn bypass() -> String {
    let mut list = LOOPBACK.to_owned();
    if let Some(raw) = variable("NO_PROXY") {
        append_bypass(&mut list, &raw);
    }
    list
}

pub(super) fn detect() -> Endpoints {
    let mut result = if std::env::var_os("REQUEST_METHOD").is_some() {
        // 和 reqwest 一致，不把 CGI 请求头当成可信代理配置。
        Endpoints::default()
    } else {
        detect_with(variable, desktop)
    };
    result.system = true;
    append_bypass(&mut result.bypass, &bypass());
    result
}

fn detect_with(
    get: impl Fn(&str) -> Option<String>,
    desktop: impl FnOnce() -> Endpoints,
) -> Endpoints {
    let http = get("HTTP_PROXY");
    let https = get("HTTPS_PROXY");
    let all = get("ALL_PROXY");
    if http.is_none() && https.is_none() && all.is_none() {
        return desktop();
    }
    let all = all.and_then(|raw| endpoint(&raw, true));
    Endpoints {
        http: http
            .and_then(|raw| endpoint(&raw, true))
            .or_else(|| all.clone()),
        https: https
            .and_then(|raw| endpoint(&raw, true))
            .or_else(|| all.clone()),
        all,
        ..Default::default()
    }
}

fn desktop() -> Endpoints {
    #[cfg(target_os = "linux")]
    {
        let wsl = std::env::var_os("WSL_INTEROP").is_some()
            || std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"));
        if wsl && let Some(proxy) = windows("/mnt/c/Windows/System32/reg.exe") {
            tracing::info!("WSL 使用 Windows 用户代理");
            return proxy;
        }
        if let Some(path) = ["/usr/bin/gsettings", "/usr/sbin/gsettings"]
            .into_iter()
            .find(|path| std::path::Path::new(path).is_file())
            && let Some(text) = output(path, &["list-recursively", "org.gnome.system.proxy"])
            && let Some(proxy) = gnome(&text)
        {
            return proxy;
        }
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot")
        && let Some(proxy) = windows(std::path::PathBuf::from(root).join("System32/reg.exe"))
    {
        return proxy;
    }
    #[cfg(target_os = "macos")]
    if let Some(text) = output("/usr/sbin/scutil", &["--proxy"]) {
        return macos(&text);
    }
    Endpoints::default()
}

/// 系统命令可能等待桌面总线或 WSL 互操作服务。限制等待时间，同时排空管道，避免长排除列表堵住写端。
fn output(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Option<String> {
    use std::io::Read;
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if stdout.take(256 * 1024).read_to_end(&mut bytes).is_ok() {
            let _ = send.send(bytes);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let bytes = receive
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()?;
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn windows(reg: impl AsRef<std::ffi::OsStr>) -> Option<Endpoints> {
    let text = output(
        reg,
        &[
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            "/f",
            "Proxy*",
            "/v",
        ],
    )?;
    registry(&text)
}

#[cfg(any(windows, target_os = "linux", test))]
fn registry(text: &str) -> Option<Endpoints> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, rest) = line.trim().split_once(char::is_whitespace)?;
            let (_, value) = rest.trim().split_once(char::is_whitespace)?;
            name.eq_ignore_ascii_case(key).then(|| value.trim())
        })
    };
    if !matches!(value("ProxyEnable")?, "0x1" | "1") {
        return None;
    }
    let server = value("ProxyServer")?;
    let mut proxy = Endpoints::default();
    for entry in server.split(';').map(str::trim) {
        match entry.split_once('=') {
            Some((scheme, address)) => match scheme.trim().to_ascii_lowercase().as_str() {
                "http" => proxy.http = endpoint(address.trim(), true),
                "https" => proxy.https = endpoint(address.trim(), true),
                "socks" => proxy.all = endpoint(&format!("socks5://{}", address.trim()), true),
                _ => {}
            },
            None if !entry.is_empty() => proxy.all = endpoint(entry, true),
            _ => {}
        }
    }
    append_bypass(
        &mut proxy.bypass,
        value("ProxyOverride").unwrap_or_default(),
    );
    finish(proxy)
}

fn finish(mut proxy: Endpoints) -> Option<Endpoints> {
    proxy.http = proxy.http.or_else(|| proxy.all.clone());
    proxy.https = proxy.https.or_else(|| proxy.all.clone());
    (proxy.http.is_some() || proxy.https.is_some()).then_some(proxy)
}

#[cfg(any(target_os = "linux", test))]
fn gnome(text: &str) -> Option<Endpoints> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let line = line.strip_prefix("org.gnome.system.proxy")?;
            Some(
                line.strip_prefix(key)?
                    .strip_prefix(' ')?
                    .trim_matches('\''),
            )
        })
    };
    if value(" mode")? != "manual" {
        return None;
    }
    let addr = |kind: &str, scheme: &str| {
        let host = value(&format!(".{kind} host"))?;
        let port = value(&format!(".{kind} port"))?;
        endpoint(&format!("{scheme}://{host}:{port}"), true)
    };
    let http = addr("http", "http");
    let https = if value(" use-same-proxy") == Some("true") && http.is_some() {
        http.clone()
    } else {
        addr("https", "http")
    };
    let mut bypass = String::new();
    if let Some(ignored) = value(" ignore-hosts")
        .and_then(|raw| raw.strip_prefix('['))
        .and_then(|raw| raw.strip_suffix(']'))
    {
        append_bypass(&mut bypass, &ignored.replace('\'', ""));
    }
    finish(Endpoints {
        http,
        https,
        all: addr("socks", "socks5"),
        bypass,
        system: true,
    })
}

#[cfg(any(target_os = "macos", test))]
fn macos(text: &str) -> Endpoints {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.trim().split_once(" : ")?;
            (name == key).then_some(value)
        })
    };
    let addr = |kind: &str, scheme: &str| {
        if value(&format!("{kind}Enable"))? != "1" {
            return None;
        }
        let host = value(&format!("{kind}Proxy"))?;
        let port = value(&format!("{kind}Port"))?;
        endpoint(&format!("{scheme}://{host}:{port}"), true)
    };
    let mut bypass = String::new();
    if let Some((_, entries)) = text.split_once("ExceptionsList : <array> {") {
        for line in entries.lines().take_while(|line| line.trim() != "}") {
            if let Some((_, entry)) = line.split_once(" : ") {
                append_bypass(&mut bypass, entry);
            }
        }
    }
    finish(Endpoints {
        http: addr("HTTP", "http"),
        https: addr("HTTPS", "http"),
        all: addr("SOCKS", "socks5"),
        bypass,
        system: true,
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_environment_precedes_desktop_and_preserves_protocols() {
        let route = detect_with(
            |name| match name {
                "HTTPS_PROXY" => Some("http://secure:8080".into()),
                "ALL_PROXY" => Some("socks5h://local:1080".into()),
                _ => None,
            },
            || panic!("已有环境代理时不应启动桌面探测"),
        );
        assert_eq!(route.http.as_deref(), Some("socks5h://local:1080"));
        assert_eq!(route.https.as_deref(), Some("http://secure:8080"));
    }

    #[test]
    fn desktop_settings_follow_enable_flags_and_per_scheme_servers() {
        let win = "  ProxyEnable   REG_DWORD   0x1\r\n  ProxyServer   REG_SZ   127.0.0.1:7890\r\n  ProxyOverride   REG_SZ   *.example.org;10.*;192.168.*;<local>";
        let route = registry(win).unwrap();
        assert_eq!(route.https.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(route.bypass, ".example.org,10.0.0.0/8,192.168.0.0/16");
        assert!(registry(&win.replace("0x1", "0x0")).is_none());
        let split = registry(&win.replace("127.0.0.1:7890", "http=one:88;https=two:99")).unwrap();
        assert_eq!(split.https.as_deref(), Some("http://two:99"));
        let linux = gnome("org.gnome.system.proxy mode 'manual'\norg.gnome.system.proxy use-same-proxy true\norg.gnome.system.proxy.http host 'localhost'\norg.gnome.system.proxy.http port 8000").unwrap();
        assert_eq!(linux.https.as_deref(), Some("http://localhost:8000"));
        let mac =
            macos("HTTPSEnable : 1\nHTTPSProxy : localhost\nHTTPSPort : 8080\nHTTPEnable : 0");
        assert_eq!(mac.https.as_deref(), Some("http://localhost:8080"));
        assert!(mac.http.is_none());
    }
}
