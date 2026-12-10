//! 跨平台浏览器探测、WSL2 Mirrored/NAT 检测、版本/CDP 连通性测试与环境自适应指引。

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 识别到的 Chromium 内核浏览器渠道。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserChannel {
    Chrome,
    ChromeBeta,
    ChromeCanary,
    Edge,
    EdgeBeta,
    Brave,
    Chromium,
    Vivaldi,
    Custom,
}

impl BrowserChannel {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::ChromeBeta => "Google Chrome Beta",
            Self::ChromeCanary => "Google Chrome Canary",
            Self::Edge => "Microsoft Edge",
            Self::EdgeBeta => "Microsoft Edge Beta",
            Self::Brave => "Brave",
            Self::Chromium => "Chromium",
            Self::Vivaldi => "Vivaldi",
            Self::Custom => "Chromium",
        }
    }

    /// 自动探测排序优先级（越小越优先）。
    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::Chrome => 0,
            Self::Edge => 1,
            Self::Brave => 2,
            Self::Chromium => 3,
            Self::Vivaldi => 4,
            Self::ChromeBeta => 5,
            Self::EdgeBeta => 6,
            Self::ChromeCanary => 7,
            Self::Custom => 8,
        }
    }
}

/// 浏览器来源（本机 vs WSL2 探测到的 Windows 宿主机）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserOrigin {
    Local,
    WindowsHost,
}

/// WSL2 网络运行模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WslMode {
    #[default]
    NotWsl,
    Mirrored,
    Nat,
}

/// 探测到的浏览器候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserCandidate {
    pub id: String,
    pub name: String,
    pub channel: BrowserChannel,
    pub path: String,
    pub version: Option<String>,
    pub origin: BrowserOrigin,
    pub usable: bool,
    pub unavailable_reason: Option<String>,
}

/// 环境探测汇总报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    pub os: String,
    pub arch: String,
    pub wsl_mode: WslMode,
    pub candidates: Vec<BrowserCandidate>,
    pub recommended: Option<BrowserCandidate>,
    pub guidance: Vec<String>,
}

/// 单路径或 `cdp_url` 连通性测试结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTestReport {
    pub ok: bool,
    pub kind: String,
    pub target: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub message: String,
}

/// 检测当前宿主环境的 WSL 模式（非 Linux 恒为 `WslMode::NotWsl`）。
pub fn detect_wsl_mode() -> WslMode {
    #[cfg(target_os = "linux")]
    {
        let proc_version = std::fs::read_to_string("/proc/version").ok();
        let has_interop = std::env::var_os("WSL_INTEROP").is_some()
            || std::env::var_os("WSL_DISTRO_NAME").is_some();
        let resolv = std::fs::read_to_string("/etc/resolv.conf").ok();
        let wslconfig = find_windows_user_dirs()
            .into_iter()
            .find_map(|dir| std::fs::read_to_string(dir.join(".wslconfig")).ok());
        detect_wsl_mode_from(
            proc_version.as_deref(),
            has_interop,
            wslconfig.as_deref(),
            resolv.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        WslMode::NotWsl
    }
}

/// 纯函数 WSL 模式判定，便于单测无副作用覆盖各种组合。
pub fn detect_wsl_mode_from(
    proc_version: Option<&str>,
    has_wsl_interop: bool,
    wslconfig_content: Option<&str>,
    resolv_conf: Option<&str>,
) -> WslMode {
    let is_wsl = has_wsl_interop
        || proc_version.is_some_and(|v| {
            let lower = v.to_ascii_lowercase();
            lower.contains("microsoft") || lower.contains("wsl")
        });
    if !is_wsl {
        return WslMode::NotWsl;
    }
    if let Some(cfg) = wslconfig_content
        && wslconfig_has_mirrored(cfg)
    {
        return WslMode::Mirrored;
    }
    // WSL2 Mirrored 模式 DNS 隧道代理默认使用 10.255.255.254。
    if let Some(resolv) = resolv_conf
        && resolv
            .lines()
            .any(|line| line.trim().starts_with("nameserver") && line.contains("10.255.255.254"))
    {
        return WslMode::Mirrored;
    }
    WslMode::Nat
}

fn wslconfig_has_mirrored(content: &str) -> bool {
    let mut in_wsl2 = false;
    for raw_line in content.lines() {
        let line = raw_line.split(['#', ';']).next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_wsl2 = line[1..line.len() - 1].trim().eq_ignore_ascii_case("wsl2");
            continue;
        }
        if in_wsl2
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("networkingMode")
            && value.trim().eq_ignore_ascii_case("mirrored")
        {
            return true;
        }
    }
    false
}

/// 进程级浏览器探测缓存：供配置字段目录复用，避免每次读取/保存设置反复起子进程跑 `--version`。
/// 显式调用 [`probe`]（如 `/doctor` 或设置页重新扫描）会刷新此缓存。
static PROBE_CACHE: RwLock<Option<ProbeReport>> = RwLock::new(None);
/// 串行化冷启动首次探测，避免并发读取 global/project 设置时重复触发整轮扫描。
static PROBE_LOCK: Mutex<()> = Mutex::new(());

/// 返回缓存的浏览器探测结果；首次调用时执行一次探测并缓存。
pub fn probe_cached() -> ProbeReport {
    if let Some(report) = PROBE_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return report.clone();
    }
    let _guard = PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(report) = PROBE_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return report.clone();
    }
    let report = probe_live();
    *PROBE_CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some(report.clone());
    report
}

/// 扫描当前环境全部 Chromium 浏览器候选项并生成诊断与指引，同时刷新进程级缓存。
pub fn probe() -> ProbeReport {
    let report = probe_live();
    *PROBE_CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some(report.clone());
    report
}

fn probe_live() -> ProbeReport {
    let wsl_mode = detect_wsl_mode();
    let mut candidates = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    #[cfg(target_os = "linux")]
    {
        scan_linux_local(&mut candidates, &mut seen);
        if wsl_mode != WslMode::NotWsl {
            scan_wsl_windows_hosts(wsl_mode, &mut candidates, &mut seen);
        }
    }

    #[cfg(target_os = "macos")]
    {
        scan_macos_local(&mut candidates, &mut seen);
    }

    #[cfg(target_os = "windows")]
    {
        scan_windows_local(&mut candidates, &mut seen);
    }

    sort_candidates(wsl_mode, &mut candidates);
    let recommended = candidates.iter().find(|c| c.usable).cloned();
    let guidance = build_guidance(
        std::env::consts::OS,
        wsl_mode,
        &candidates,
        recommended.is_some(),
    );

    ProbeReport {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        wsl_mode,
        candidates,
        recommended,
        guidance,
    }
}

/// 按运行环境对候选浏览器排序：
/// - WSL2 Mirrored：优先 Windows 宿主机稳定版（解决 Linux 中文字体与 GPU 渲染差异），其次本机 Linux；
/// - WSL2 NAT：可用本机 Linux 浏览器排前，不可直连的 Windows 宿主机项置后并保留原因；
/// - 原生系统：按渠道优先级 Chrome > Edge > Brave > Chromium > Vivaldi > Beta。
pub fn sort_candidates(wsl_mode: WslMode, candidates: &mut [BrowserCandidate]) {
    candidates.sort_by(|left, right| {
        let origin_rank = |c: &BrowserCandidate| match (wsl_mode, c.origin) {
            (WslMode::Mirrored, BrowserOrigin::WindowsHost) => 0u8,
            (WslMode::Mirrored, BrowserOrigin::Local) => 1u8,
            (_, BrowserOrigin::Local) => 0u8,
            (_, BrowserOrigin::WindowsHost) => 1u8,
        };
        (
            !left.usable,
            origin_rank(left),
            left.channel.rank(),
            left.path.as_str(),
        )
            .cmp(&(
                !right.usable,
                origin_rank(right),
                right.channel.rank(),
                right.path.as_str(),
            ))
    });
}

/// 生成平台/WSL 自适应安装与排障指引（不内置下载器）。
pub fn build_guidance(
    os: &str,
    wsl_mode: WslMode,
    candidates: &[BrowserCandidate],
    has_usable: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    let has_win_nat = wsl_mode == WslMode::Nat
        && candidates
            .iter()
            .any(|c| c.origin == BrowserOrigin::WindowsHost && !c.usable);

    if has_win_nat {
        lines.push(
            "WSL2 NAT mode detected: Windows host browsers cannot be connected over 127.0.0.1 directly. Add `networkingMode=mirrored` under `[wsl2]` in `C:\\Users\\<you>\\.wslconfig`, run `wsl --shutdown`, and reopen WSL."
                .to_owned(),
        );
    }

    if !has_usable {
        match os {
            "linux" => {
                if wsl_mode != WslMode::NotWsl {
                    lines.push(
                        "Option A (Recommended on WSL2): Enable `networkingMode=mirrored` in Windows `%USERPROFILE%\\.wslconfig` to reuse your Windows Chrome/Edge automatically."
                            .to_owned(),
                    );
                    lines.push(
                        "Option B (Linux Chromium inside WSL): Install Chromium via your distro package manager (Ubuntu/Debian: `sudo apt install chromium-browser` or Google Chrome .deb; Arch: `sudo pacman -S chromium`)."
                            .to_owned(),
                    );
                } else {
                    lines.push(
                        "Install a Chromium-based browser: Ubuntu/Debian `sudo apt install chromium` (or Google Chrome .deb), Arch `sudo pacman -S chromium`, Fedora `sudo dnf install chromium`."
                            .to_owned(),
                    );
                }
            }
            "macos" => {
                lines.push(
                    "Install Google Chrome, Microsoft Edge, Brave, or Chromium into `/Applications` (e.g. `brew install --cask google-chrome` or `brew install --cask chromium`)."
                        .to_owned(),
                );
            }
            "windows" => {
                lines.push(
                    "Install Google Chrome, Microsoft Edge, or Brave (e.g. `winget install Google.Chrome` or `winget install Microsoft.Edge`)."
                        .to_owned(),
                );
            }
            _ => {
                lines.push(
                    "Install a Chromium-based browser and configure its path or external `cdp_url`."
                        .to_owned(),
                );
            }
        }
        lines.push(
            "Or attach to an existing browser started with `--remote-debugging-port=9222` by filling `cdp_url` (e.g. `http://127.0.0.1:9222`)."
                .to_owned(),
        );
    }
    lines
}

/// 根据配置的 `executable` 值（`"auto"` 或显式路径）解析出待启动浏览器。
pub fn resolve_executable(configured: &str) -> Result<BrowserCandidate, String> {
    let trimmed = configured.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        let report = probe();
        return report.recommended.ok_or_else(|| {
            if report.guidance.is_empty() {
                "install Google Chrome, Microsoft Edge, Brave, or Chromium, or configure cdp_url"
                    .to_owned()
            } else {
                report.guidance.join(" ")
            }
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err("browser executable path contains control characters".to_owned());
    }
    let path = expand_tilde(trimmed);
    let resolved_path = if path.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        if !is_executable_file(&path) {
            return Err(format!(
                "configured browser executable not found or not executable: {}",
                path.display()
            ));
        }
        path
    } else {
        find_in_path(trimmed, std::env::var_os("PATH").as_deref())
            .ok_or_else(|| format!("configured browser executable not found in PATH: {trimmed}"))?
    };

    let origin = detect_origin(&resolved_path);
    let wsl_mode = detect_wsl_mode();
    let usable = !(origin == BrowserOrigin::WindowsHost && wsl_mode == WslMode::Nat);
    if !usable {
        return Err(
            "WSL2 NAT mode cannot directly reach Windows host Chrome/Edge over 127.0.0.1; enable networkingMode=mirrored in .wslconfig or choose a Linux browser / cdp_url"
                .to_owned(),
        );
    }
    let channel = infer_channel(&resolved_path);
    let version = probe_version_sync(&resolved_path, origin);
    let path_str = resolved_path.to_string_lossy().into_owned();
    Ok(BrowserCandidate {
        id: path_str.clone(),
        name: channel.display_name().to_owned(),
        channel,
        path: path_str,
        version,
        origin,
        usable: true,
        unavailable_reason: None,
    })
}

/// 测试指定可执行路径或 `cdp_url` 的版本与连通性。
pub async fn test_target(executable: Option<&str>, cdp_url: Option<&str>) -> BrowserTestReport {
    if let Some(raw_url) = cdp_url.map(str::trim).filter(|s| !s.is_empty()) {
        return test_cdp_url(raw_url).await;
    }
    let target = executable.map(str::trim).unwrap_or("auto");
    let target_owned = target.to_owned();
    match tokio::task::spawn_blocking(move || resolve_executable(&target_owned)).await {
        Ok(Ok(candidate)) => {
            let ver = candidate.version.clone();
            let message = format!(
                "{} ({}) — {}",
                candidate.name,
                ver.as_deref().unwrap_or("unknown"),
                candidate.path
            );
            BrowserTestReport {
                ok: true,
                kind: "executable".into(),
                target: candidate.path.clone(),
                name: Some(candidate.name.clone()),
                version: ver,
                message,
            }
        }
        Ok(Err(err)) => BrowserTestReport {
            ok: false,
            kind: "executable".into(),
            target: target.to_owned(),
            name: None,
            version: None,
            message: err,
        },
        Err(err) => BrowserTestReport {
            ok: false,
            kind: "executable".into(),
            target: target.to_owned(),
            name: None,
            version: None,
            message: format!("probe task failed: {err}"),
        },
    }
}

async fn test_cdp_url(raw_url: &str) -> BrowserTestReport {
    let lower = raw_url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let endpoint = format!("{}/json/version", raw_url.trim_end_matches('/'));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .no_proxy()
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                return BrowserTestReport {
                    ok: false,
                    kind: "cdp_url".into(),
                    target: raw_url.to_owned(),
                    name: None,
                    version: None,
                    message: format!("failed to build HTTP client: {err}"),
                };
            }
        };
        match client.get(&endpoint).send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<serde_json::Value>().await {
                    Ok(json) => {
                        let browser = json
                            .get("Browser")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        let ws_ok = json
                            .get("webSocketDebuggerUrl")
                            .and_then(|v| v.as_str())
                            .is_some();
                        if ws_ok {
                            let version = browser.as_deref().and_then(parse_version_from_output);
                            let label = browser.clone().unwrap_or_else(|| "Chromium CDP".into());
                            BrowserTestReport {
                                ok: true,
                                kind: "cdp_url".into(),
                                target: raw_url.to_owned(),
                                name: Some(label.clone()),
                                version,
                                message: format!("Connected to {label}"),
                            }
                        } else {
                            BrowserTestReport {
                                ok: false,
                                kind: "cdp_url".into(),
                                target: raw_url.to_owned(),
                                name: browser,
                                version: None,
                                message: "CDP /json/version response missing webSocketDebuggerUrl"
                                    .into(),
                            }
                        }
                    }
                    Err(err) => BrowserTestReport {
                        ok: false,
                        kind: "cdp_url".into(),
                        target: raw_url.to_owned(),
                        name: None,
                        version: None,
                        message: format!("invalid JSON from {endpoint}: {err}"),
                    },
                }
            }
            Ok(resp) => BrowserTestReport {
                ok: false,
                kind: "cdp_url".into(),
                target: raw_url.to_owned(),
                name: None,
                version: None,
                message: format!("HTTP {} from {endpoint}", resp.status()),
            },
            Err(err) => BrowserTestReport {
                ok: false,
                kind: "cdp_url".into(),
                target: raw_url.to_owned(),
                name: None,
                version: None,
                message: format!("cannot connect to {endpoint}: {err}"),
            },
        }
    } else if lower.starts_with("ws://") || lower.starts_with("wss://") {
        match tokio::time::timeout(
            Duration::from_secs(4),
            tokio_tungstenite::connect_async(raw_url),
        )
        .await
        {
            Ok(Ok((mut ws, _))) => {
                use futures_util::{SinkExt, StreamExt};
                use tokio_tungstenite::tungstenite::Message;
                let _ = ws
                    .send(Message::Text(
                        r#"{"id":1,"method":"Browser.getVersion","params":{}}"#.into(),
                    ))
                    .await;
                let mut version = None;
                let mut product = None;
                if let Ok(Some(Ok(Message::Text(reply)))) =
                    tokio::time::timeout(Duration::from_secs(2), ws.next()).await
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&reply)
                {
                    product = val
                        .pointer("/result/product")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    version = product.as_deref().and_then(parse_version_from_output);
                }
                let _ = ws.close(None).await;
                let label = product.clone().unwrap_or_else(|| "CDP WebSocket".into());
                BrowserTestReport {
                    ok: true,
                    kind: "cdp_url".into(),
                    target: raw_url.to_owned(),
                    name: Some(label.clone()),
                    version,
                    message: format!("Connected to {label}"),
                }
            }
            Ok(Err(err)) => BrowserTestReport {
                ok: false,
                kind: "cdp_url".into(),
                target: raw_url.to_owned(),
                name: None,
                version: None,
                message: format!("WebSocket connection failed: {err}"),
            },
            Err(_) => BrowserTestReport {
                ok: false,
                kind: "cdp_url".into(),
                target: raw_url.to_owned(),
                name: None,
                version: None,
                message: "WebSocket connection timed out".into(),
            },
        }
    } else {
        BrowserTestReport {
            ok: false,
            kind: "cdp_url".into(),
            target: raw_url.to_owned(),
            name: None,
            version: None,
            message: "cdp_url must start with http://, https://, ws://, or wss://".into(),
        }
    }
}

/// 从浏览器 `--version` 输出或 `Browser` 字段中提取版本号（如 `136.0.7103.92`）。
pub fn parse_version_from_output(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace() || c == '/') {
        let cleaned = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        if cleaned.contains('.')
            && cleaned.split('.').count() >= 2
            && cleaned.chars().all(|c| c.is_ascii_digit() || c == '.')
            && cleaned.starts_with(|c: char| c.is_ascii_digit())
        {
            return Some(cleaned.to_owned());
        }
    }
    None
}

/// WSL2 下把 `/mnt/<drive>/...` 转为 Windows `C:\...` 路径。
pub fn wsl_to_windows_path(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    let rest = text.strip_prefix("/mnt/")?;
    let mut chars = rest.chars();
    let drive = chars.next()?.to_ascii_uppercase();
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let tail = chars.as_str();
    if tail.is_empty() {
        return Some(format!("{drive}:\\"));
    }
    let tail = tail.strip_prefix('/')?;
    Some(format!("{drive}:\\{}", tail.replace('/', "\\")))
}

/// 查找 WSL2 下默认的 Windows 宿主机 Profile 目录（返回 Linux 挂载路径与 Windows 路径）。
/// 非 Linux 平台恒返回 `None`。
pub fn wsl_windows_profile_dir(profile_name: &str) -> Option<(PathBuf, String)> {
    #[cfg(target_os = "linux")]
    {
        let win_user_dir = find_windows_user_dirs().into_iter().next()?;
        let linux_dir = win_user_dir
            .join("AppData")
            .join("Local")
            .join("moc")
            .join("browser-profiles")
            .join(profile_name);
        let win_str = wsl_to_windows_path(&linux_dir)?;
        Some((linux_dir, win_str))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile_name;
        None
    }
}

#[cfg(target_os = "linux")]
fn find_windows_user_dirs() -> Vec<PathBuf> {
    let users_root = Path::new("/mnt/c/Users");
    let Ok(entries) = std::fs::read_dir(users_root) else {
        return Vec::new();
    };
    let linux_user = std::env::var("USER")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "public" | "default" | "default user" | "all users" | "defaultapppool"
        ) {
            continue;
        }
        if !path.join("AppData").join("Local").is_dir() {
            continue;
        }
        dirs.push((name == linux_user, path));
    }
    // 同名用户优先
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    dirs.into_iter().map(|(_, p)| p).collect()
}

#[cfg(target_os = "linux")]
fn scan_linux_local(out: &mut Vec<BrowserCandidate>, seen: &mut HashSet<PathBuf>) {
    let path_names: &[(&str, BrowserChannel)] = &[
        ("google-chrome-stable", BrowserChannel::Chrome),
        ("google-chrome", BrowserChannel::Chrome),
        ("google-chrome-beta", BrowserChannel::ChromeBeta),
        ("microsoft-edge-stable", BrowserChannel::Edge),
        ("microsoft-edge", BrowserChannel::Edge),
        ("microsoft-edge-beta", BrowserChannel::EdgeBeta),
        ("brave-browser", BrowserChannel::Brave),
        ("brave", BrowserChannel::Brave),
        ("chromium", BrowserChannel::Chromium),
        ("chromium-browser", BrowserChannel::Chromium),
        ("vivaldi-stable", BrowserChannel::Vivaldi),
        ("vivaldi", BrowserChannel::Vivaldi),
    ];
    let path_env = std::env::var_os("PATH");
    for (bin, channel) in path_names {
        if let Some(found) = find_in_path(bin, path_env.as_deref()) {
            push_candidate(out, seen, found, *channel, BrowserOrigin::Local, true, None);
        }
    }
    let static_paths: &[(&str, BrowserChannel)] = &[
        ("/usr/bin/google-chrome-stable", BrowserChannel::Chrome),
        ("/usr/bin/google-chrome", BrowserChannel::Chrome),
        ("/opt/google/chrome/chrome", BrowserChannel::Chrome),
        ("/opt/google/chrome-beta/chrome", BrowserChannel::ChromeBeta),
        ("/usr/bin/microsoft-edge-stable", BrowserChannel::Edge),
        ("/opt/microsoft/msedge/msedge", BrowserChannel::Edge),
        ("/usr/bin/brave-browser", BrowserChannel::Brave),
        ("/opt/brave.com/brave/brave", BrowserChannel::Brave),
        ("/usr/bin/chromium", BrowserChannel::Chromium),
        ("/usr/bin/chromium-browser", BrowserChannel::Chromium),
        ("/snap/bin/chromium", BrowserChannel::Chromium),
        (
            "/var/lib/flatpak/exports/bin/com.google.Chrome",
            BrowserChannel::Chrome,
        ),
        (
            "/var/lib/flatpak/exports/bin/org.chromium.Chromium",
            BrowserChannel::Chromium,
        ),
        ("/usr/bin/vivaldi-stable", BrowserChannel::Vivaldi),
        ("/opt/vivaldi/vivaldi", BrowserChannel::Vivaldi),
    ];
    for (p, channel) in static_paths {
        let path = PathBuf::from(p);
        if is_executable_file(&path) {
            push_candidate(out, seen, path, *channel, BrowserOrigin::Local, true, None);
        }
    }
}

#[cfg(target_os = "linux")]
fn scan_wsl_windows_hosts(
    wsl_mode: WslMode,
    out: &mut Vec<BrowserCandidate>,
    seen: &mut HashSet<PathBuf>,
) {
    let usable = wsl_mode == WslMode::Mirrored;
    let reason = (!usable).then(|| {
        "Requires WSL2 Mirrored networking (`networkingMode=mirrored` in .wslconfig)".to_owned()
    });
    let mut roots = vec![
        PathBuf::from("/mnt/c/Program Files"),
        PathBuf::from("/mnt/c/Program Files (x86)"),
    ];
    for user_dir in find_windows_user_dirs() {
        roots.push(user_dir.join("AppData").join("Local"));
    }
    let rels: &[(&str, BrowserChannel)] = &[
        (
            "Google/Chrome/Application/chrome.exe",
            BrowserChannel::Chrome,
        ),
        (
            "Google/Chrome Beta/Application/chrome.exe",
            BrowserChannel::ChromeBeta,
        ),
        (
            "Google/Chrome SxS/Application/chrome.exe",
            BrowserChannel::ChromeCanary,
        ),
        (
            "Microsoft/Edge/Application/msedge.exe",
            BrowserChannel::Edge,
        ),
        (
            "Microsoft/Edge Beta/Application/msedge.exe",
            BrowserChannel::EdgeBeta,
        ),
        (
            "BraveSoftware/Brave-Browser/Application/brave.exe",
            BrowserChannel::Brave,
        ),
        ("Chromium/Application/chrome.exe", BrowserChannel::Chromium),
        ("Vivaldi/Application/vivaldi.exe", BrowserChannel::Vivaldi),
    ];
    for root in roots {
        for (rel, channel) in rels {
            let path = root.join(rel);
            if path.is_file() {
                push_candidate(
                    out,
                    seen,
                    path,
                    *channel,
                    BrowserOrigin::WindowsHost,
                    usable,
                    reason.clone(),
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn scan_macos_local(out: &mut Vec<BrowserCandidate>, seen: &mut HashSet<PathBuf>) {
    let apps: &[(&str, BrowserChannel)] = &[
        (
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            BrowserChannel::Chrome,
        ),
        (
            "Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta",
            BrowserChannel::ChromeBeta,
        ),
        (
            "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            BrowserChannel::ChromeCanary,
        ),
        (
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            BrowserChannel::Edge,
        ),
        (
            "Microsoft Edge Beta.app/Contents/MacOS/Microsoft Edge Beta",
            BrowserChannel::EdgeBeta,
        ),
        (
            "Brave Browser.app/Contents/MacOS/Brave Browser",
            BrowserChannel::Brave,
        ),
        (
            "Chromium.app/Contents/MacOS/Chromium",
            BrowserChannel::Chromium,
        ),
        (
            "Vivaldi.app/Contents/MacOS/Vivaldi",
            BrowserChannel::Vivaldi,
        ),
    ];
    let mut bases = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME") {
        bases.push(PathBuf::from(home).join("Applications"));
    }
    for base in bases {
        for (rel, channel) in apps {
            let path = base.join(rel);
            if is_executable_file(&path) {
                push_candidate(out, seen, path, *channel, BrowserOrigin::Local, true, None);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn scan_windows_local(out: &mut Vec<BrowserCandidate>, seen: &mut HashSet<PathBuf>) {
    let mut roots = Vec::new();
    for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(env_key) {
            roots.push(PathBuf::from(dir));
        }
    }
    let rels: &[(&str, BrowserChannel)] = &[
        (
            r"Google\Chrome\Application\chrome.exe",
            BrowserChannel::Chrome,
        ),
        (
            r"Google\Chrome Beta\Application\chrome.exe",
            BrowserChannel::ChromeBeta,
        ),
        (
            r"Google\Chrome SxS\Application\chrome.exe",
            BrowserChannel::ChromeCanary,
        ),
        (
            r"Microsoft\Edge\Application\msedge.exe",
            BrowserChannel::Edge,
        ),
        (
            r"Microsoft\Edge Beta\Application\msedge.exe",
            BrowserChannel::EdgeBeta,
        ),
        (
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
            BrowserChannel::Brave,
        ),
        (r"Chromium\Application\chrome.exe", BrowserChannel::Chromium),
        (r"Vivaldi\Application\vivaldi.exe", BrowserChannel::Vivaldi),
    ];
    for root in roots {
        for (rel, channel) in rels {
            let path = root.join(rel);
            if path.is_file() {
                push_candidate(out, seen, path, *channel, BrowserOrigin::Local, true, None);
            }
        }
    }
}

fn push_candidate(
    out: &mut Vec<BrowserCandidate>,
    seen: &mut HashSet<PathBuf>,
    path: PathBuf,
    channel: BrowserChannel,
    origin: BrowserOrigin,
    usable: bool,
    unavailable_reason: Option<String>,
) {
    let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if !seen.insert(canonical) {
        return;
    }
    let version = probe_version_sync(&path, origin);
    let path_str = path.to_string_lossy().into_owned();
    out.push(BrowserCandidate {
        id: path_str.clone(),
        name: channel.display_name().to_owned(),
        channel,
        path: path_str,
        version,
        origin,
        usable,
        unavailable_reason,
    });
}

fn detect_origin(path: &Path) -> BrowserOrigin {
    #[cfg(target_os = "linux")]
    {
        let s = path.to_string_lossy();
        if s.starts_with("/mnt/") && s.to_ascii_lowercase().ends_with(".exe") {
            return BrowserOrigin::WindowsHost;
        }
    }
    let _ = path;
    BrowserOrigin::Local
}

fn infer_channel(path: &Path) -> BrowserChannel {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("canary") || lower.contains("chrome sxs") {
        BrowserChannel::ChromeCanary
    } else if lower.contains("chrome-beta") || lower.contains("chrome beta") {
        BrowserChannel::ChromeBeta
    } else if lower.contains("msedge") || lower.contains("microsoft-edge") || lower.contains("edge")
    {
        if lower.contains("beta") {
            BrowserChannel::EdgeBeta
        } else {
            BrowserChannel::Edge
        }
    } else if lower.contains("brave") {
        BrowserChannel::Brave
    } else if lower.contains("vivaldi") {
        BrowserChannel::Vivaldi
    } else if lower.contains("chromium") {
        BrowserChannel::Chromium
    } else if lower.contains("chrome") {
        BrowserChannel::Chrome
    } else {
        BrowserChannel::Custom
    }
}

/// 探测版本号：Windows `.exe` 优先读取同级版本号目录（零进程启动、无 GUI 弹窗），
/// Linux/macOS 运行 `--version`（限时 1.5s）。
fn probe_version_sync(path: &Path, origin: BrowserOrigin) -> Option<String> {
    if origin == BrowserOrigin::WindowsHost
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        if let Some(parent) = path.parent()
            && let Some(ver) = read_windows_sibling_version(parent)
        {
            return Some(ver);
        }
        return None;
    }
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child.wait_with_output().ok()?;
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                return parse_version_from_output(&combined);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn read_windows_sibling_version(dir: &Path) -> Option<String> {
    let mut versions: Vec<(Vec<u32>, String)> = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let parts: Option<Vec<u32>> = name.split('.').map(|p| p.parse::<u32>().ok()).collect();
        if let Some(parts) = parts
            && parts.len() >= 3
        {
            versions.push((parts, name));
        }
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().next().map(|(_, s)| s)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_path(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_mode_detection_distinguishes_non_wsl_mirrored_and_nat() {
        assert_eq!(
            detect_wsl_mode_from(Some("Linux 6.8.0-generic"), false, None, None),
            WslMode::NotWsl
        );
        assert_eq!(
            detect_wsl_mode_from(
                Some("Linux 5.15.153-microsoft-standard-WSL2"),
                true,
                Some("[wsl2]\nnetworkingMode = mirrored\n"),
                None,
            ),
            WslMode::Mirrored
        );
        assert_eq!(
            detect_wsl_mode_from(
                Some("Linux 5.15.153-microsoft-standard-WSL2"),
                true,
                Some("[wsl2]\nmemory=8GB\n"),
                Some("nameserver 10.255.255.254\n"),
            ),
            WslMode::Mirrored
        );
        assert_eq!(
            detect_wsl_mode_from(
                Some("Linux 5.15.153-microsoft-standard-WSL2"),
                true,
                Some("[wsl2]\nmemory=8GB\n"),
                Some("nameserver 172.20.0.1\n"),
            ),
            WslMode::Nat
        );
    }

    #[test]
    fn candidate_ranking_prefers_windows_host_in_mirrored_and_skips_in_nat() {
        let win_chrome = BrowserCandidate {
            id: "win-chrome".into(),
            name: "Google Chrome".into(),
            channel: BrowserChannel::Chrome,
            path: "/mnt/c/Program Files/Google/Chrome/Application/chrome.exe".into(),
            version: Some("136.0.7103.92".into()),
            origin: BrowserOrigin::WindowsHost,
            usable: true,
            unavailable_reason: None,
        };
        let linux_chromium = BrowserCandidate {
            id: "linux-chromium".into(),
            name: "Chromium".into(),
            channel: BrowserChannel::Chromium,
            path: "/usr/bin/chromium".into(),
            version: Some("135.0.0.0".into()),
            origin: BrowserOrigin::Local,
            usable: true,
            unavailable_reason: None,
        };
        let mut mirrored = vec![linux_chromium.clone(), win_chrome.clone()];
        sort_candidates(WslMode::Mirrored, &mut mirrored);
        assert_eq!(mirrored[0].origin, BrowserOrigin::WindowsHost);

        let mut win_nat = win_chrome;
        win_nat.usable = false;
        let mut nat = vec![win_nat, linux_chromium];
        sort_candidates(WslMode::Nat, &mut nat);
        assert_eq!(nat[0].origin, BrowserOrigin::Local);
        assert!(nat[0].usable);
    }

    #[test]
    fn parse_version_and_wsl_path_conversion() {
        assert_eq!(
            parse_version_from_output("Google Chrome 136.0.7103.92 "),
            Some("136.0.7103.92".into())
        );
        assert_eq!(
            parse_version_from_output("Chrome/136.0.7103.92"),
            Some("136.0.7103.92".into())
        );
        assert_eq!(
            wsl_to_windows_path(Path::new("/mnt/c/Users/alice/AppData/Local/moc")),
            Some(r"C:\Users\alice\AppData\Local\moc".into())
        );
        assert_eq!(wsl_to_windows_path(Path::new("/home/alice/work")), None);
    }

    #[test]
    fn guidance_adapts_to_wsl_nat_and_missing_browser() {
        let lines = build_guidance("linux", WslMode::Nat, &[], false);
        assert!(lines.iter().any(|l| l.contains("networkingMode=mirrored")));
        assert!(lines.iter().any(|l| l.contains("cdp_url")));
    }
}
