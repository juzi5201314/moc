//! 进程级共享浏览器实例管理器：
//! - 单 `moc` 进程懒启动 1 个托管 Chromium 实例（或附加外部 `cdp_url`）；
//! - 按会话隔离标签页 / `BrowserContext`（持久化复用默认 Context，无痕模式独立匿名 Context）；
//! - WSL2→Windows 自动映射 Windows NTFS Profile 路径与 `DevToolsActivePort` 轮询；
//! - 空闲看门狗自动退出、主进程退出强制回收、支持配置热更新与安全重置 Profile。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast};

use crate::cdp::CdpClient;
use crate::discovery::{
    BrowserOrigin, WslMode, detect_wsl_mode, resolve_executable, wsl_to_windows_path,
    wsl_windows_profile_dir,
};
use crate::guard::UrlGuard;
use crate::page_session::{BrowserSession, ScreencastSubscription};
use crate::transport::CdpTransport;
use crate::{BrowserConfig, BrowserError, BrowserStateSnapshot, ManagerEvent, ProfileMode};

/// 托管浏览器的运行句柄。
struct ManagedBrowser {
    cdp: CdpClient,
    child: Option<tokio::process::Child>,
    /// 是否正在驱动 WSL2 下的 Windows 宿主机浏览器（用于上传文件路径转换）。
    is_windows_host: bool,
    /// 启动时冻结的配置指纹（变更时需要重启）。
    launch_fingerprint: LaunchFingerprint,
    #[cfg(windows)]
    _job: Option<WindowsJobObject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchFingerprint {
    executable: String,
    cdp_url: String,
    headless: bool,
    profile_mode: ProfileMode,
    profile_dir: PathBuf,
}

impl LaunchFingerprint {
    fn from_config(cfg: &BrowserConfig) -> Self {
        Self {
            executable: cfg.executable.clone(),
            cdp_url: cfg.cdp_url.clone(),
            headless: cfg.headless,
            profile_mode: cfg.profile_mode,
            profile_dir: cfg.profile_dir.clone(),
        }
    }
}

impl ManagedBrowser {
    async fn stop(mut self) {
        // 附加外部 cdp_url 时不关闭用户的外部浏览器，只断开客户端连接。
        if self.child.is_some() {
            self.cdp.close().await;
            if let Some(mut child) = self.child.take() {
                let waited =
                    tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
                if waited.is_err() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
        }
    }
}

struct RuntimeState {
    browser: Option<ManagedBrowser>,
    sessions: HashMap<String, Arc<BrowserSession>>,
    idle_since: Option<Instant>,
}

/// 进程级共享 `BrowserManager`。
pub struct BrowserManager {
    config: RwLock<BrowserConfig>,
    url_guard: Arc<RwLock<UrlGuard>>,
    state: Mutex<RuntimeState>,
    events: broadcast::Sender<ManagerEvent>,
    watchdog: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BrowserManager {
    pub fn new(config: BrowserConfig) -> Arc<Self> {
        let url_guard = Arc::new(RwLock::new(UrlGuard::new(&config.deny_domains)));
        let (events, _) = broadcast::channel(256);
        let manager = Arc::new(Self {
            config: RwLock::new(config),
            url_guard,
            state: Mutex::new(RuntimeState {
                browser: None,
                sessions: HashMap::new(),
                idle_since: None,
            }),
            events,
            watchdog: parking_lot::Mutex::new(None),
        });
        manager.ensure_watchdog();
        manager
    }

    /// 订阅所有会话的浏览器状态变化与 AI 动作提示。
    pub fn subscribe_events(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> BrowserConfig {
        self.config.read().clone()
    }

    /// 运行时状态摘要（供 `browser/probe` 附带活跃会话数与托管运行态）。
    pub async fn status_counts(&self) -> (bool, usize) {
        let state = self.state.lock().await;
        let running = state
            .browser
            .as_ref()
            .is_some_and(|b| b.cdp.is_alive());
        (running, state.sessions.len())
    }

    /// 热更新配置：动态项（`deny_domains` / `idle_timeout_secs`）立即生效；
    /// 启动参数变更时若无活跃会话则立即回收空闲浏览器，使下次启动应用新配置。
    pub async fn update_config(&self, next: BrowserConfig) {
        let next_fp = LaunchFingerprint::from_config(&next);
        *self.url_guard.write() = UrlGuard::new(&next.deny_domains);
        *self.config.write() = next;

        let to_stop = {
            let mut state = self.state.lock().await;
            let needs_restart = state
                .browser
                .as_ref()
                .is_some_and(|b| b.launch_fingerprint != next_fp);
            if needs_restart && state.sessions.is_empty() {
                state.idle_since = None;
                state.browser.take()
            } else {
                None
            }
        };
        if let Some(browser) = to_stop {
            browser.stop().await;
        }
    }

    /// 获取已存在的会话句柄（不触发懒启动）。
    pub async fn get_session(&self, session_id: &str) -> Option<Arc<BrowserSession>> {
        self.state.lock().await.sessions.get(session_id).cloned()
    }

    /// 返回指定会话的状态快照（不存在时返回 `active: false` 默认值）。
    pub async fn session_state(&self, session_id: &str) -> BrowserStateSnapshot {
        match self.get_session(session_id).await {
            Some(session) => session.state_snapshot(),
            None => {
                let cfg = self.config.read();
                BrowserStateSnapshot {
                    active: false,
                    viewport_width: cfg.viewport_width,
                    viewport_height: cfg.viewport_height,
                    ..Default::default()
                }
            }
        }
    }

    /// 获取或懒创建指定会话的 `BrowserSession`（首次调用时自动拉起托管浏览器）。
    pub async fn ensure_session(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<Arc<BrowserSession>, BrowserError> {
        self.ensure_watchdog();
        let cfg = self.config.read().clone();
        if !cfg.enabled {
            return Err(BrowserError::Disabled);
        }

        let mut state = self.state.lock().await;
        if let Some(existing) = state.sessions.get(session_id).cloned() {
            if existing.state_snapshot().active {
                state.idle_since = None;
                return Ok(existing);
            }
            state.sessions.remove(session_id);
        }

        // 若旧托管浏览器已死，清理后重建。
        if let Some(browser) = &state.browser
            && !browser.cdp.is_alive()
            && let Some(dead) = state.browser.take()
        {
            state.sessions.clear();
            dead.stop().await;
        }

        if state.browser.is_none() {
            let launched = launch_or_attach(&cfg).await?;
            state.browser = Some(launched);
        }

        let browser = state.browser.as_ref().expect("浏览器已启动");
        let browser_context_id = if cfg.profile_mode == ProfileMode::Ephemeral {
            let res = browser
                .cdp
                .call("Target.createBrowserContext", json!({"disposeOnDetach": true}))
                .await?;
            res.get("browserContextId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };

        let session = BrowserSession::create(
            session_id.to_owned(),
            browser.cdp.clone(),
            browser_context_id,
            Arc::clone(&self.url_guard),
            browser.is_windows_host,
            cfg.viewport_width,
            cfg.viewport_height,
            self.events.clone(),
        )
        .await?;

        state.sessions.insert(session_id.to_owned(), Arc::clone(&session));
        state.idle_since = None;
        Ok(session)
    }

    /// 订阅已有会话的 Screencast（若会话尚未激活则返回 `None`）。
    pub async fn subscribe_screencast(
        &self,
        session_id: &str,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> Option<ScreencastSubscription> {
        let session = self.get_session(session_id).await?;
        Some(session.subscribe_screencast(max_width, max_height).await)
    }

    /// 显式关闭指定会话的浏览器标签页/无痕上下文。
    pub async fn close_session(&self, session_id: &str) -> BrowserStateSnapshot {
        let removed = {
            let mut state = self.state.lock().await;
            let removed = state.sessions.remove(session_id);
            if state.sessions.is_empty() && state.browser.is_some() {
                state.idle_since = Some(Instant::now());
            }
            removed
        };
        if let Some(session) = removed {
            session.close_all().await;
        }
        self.session_state(session_id).await
    }

    /// 安全清理持久化 Profile 目录：
    /// - `force == false` 且存在活跃会话时返回 `BrowserError::Busy`；
    /// - `force == true` 时先关闭全部活跃会话与托管浏览器再清理目录。
    pub async fn reset_profile(&self, force: bool) -> Result<PathBuf, BrowserError> {
        let (to_close, to_stop) = {
            let mut state = self.state.lock().await;
            if !state.sessions.is_empty() && !force {
                return Err(BrowserError::Busy(format!(
                    "{} active browser session(s) are running; close them or force reset",
                    state.sessions.len()
                )));
            }
            let sessions: Vec<Arc<BrowserSession>> =
                state.sessions.drain().map(|(_, s)| s).collect();
            let browser = state.browser.take();
            state.idle_since = None;
            (sessions, browser)
        };
        for session in to_close {
            session.close_all().await;
        }
        if let Some(browser) = to_stop {
            browser.stop().await;
        }

        let cfg = self.config.read().clone();
        let target_dir = resolve_profile_dir_on_host(&cfg);
        if target_dir.exists() {
            tokio::fs::remove_dir_all(&target_dir).await?;
        }
        Ok(target_dir)
    }

    /// 进程退出时强制回收全部会话与托管浏览器子进程。
    pub async fn shutdown(&self) {
        if let Some(task) = self.watchdog.lock().take() {
            task.abort();
        }
        let (sessions, browser) = {
            let mut state = self.state.lock().await;
            let sessions: Vec<Arc<BrowserSession>> =
                state.sessions.drain().map(|(_, s)| s).collect();
            let browser = state.browser.take();
            state.idle_since = None;
            (sessions, browser)
        };
        for session in sessions {
            session.close_all().await;
        }
        if let Some(browser) = browser {
            browser.stop().await;
        }
    }

    fn ensure_watchdog(self: &Arc<Self>) {
        let mut slot = self.watchdog.lock();
        if slot.is_some() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let task = handle.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(manager) = weak.upgrade() else {
                    break;
                };
                let timeout = Duration::from_secs(manager.config.read().idle_timeout_secs.max(10));
                let expired = {
                    let mut state = manager.state.lock().await;
                    let has_screencast = state
                        .sessions
                        .values()
                        .any(|s| s.screencast_subscriber_count() > 0);
                    if state.sessions.is_empty() && !has_screencast && state.browser.is_some() {
                        let since = *state.idle_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= timeout {
                            state.idle_since = None;
                            state.browser.take()
                        } else {
                            None
                        }
                    } else {
                        state.idle_since = None;
                        None
                    }
                };
                if let Some(browser) = expired {
                    tracing::info!("托管浏览器达到空闲超时，自动关闭回收");
                    browser.stop().await;
                }
            }
        });
        *slot = Some(task);
    }
}

/// 解析本机文件系统上对应的 Profile 目录（WSL2 Mirrored 驱动 Windows 浏览器时指向 Windows NTFS）。
fn resolve_profile_dir_on_host(cfg: &BrowserConfig) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        if detect_wsl_mode() == WslMode::Mirrored
            && let Ok(cand) = resolve_executable(&cfg.executable)
            && cand.origin == BrowserOrigin::WindowsHost
            && let Some((linux_ntfs, _)) = wsl_windows_profile_dir("default")
        {
            return linux_ntfs;
        }
    }
    cfg.profile_dir.clone()
}

/// 启动托管浏览器或附加外部 `cdp_url`。
async fn launch_or_attach(cfg: &BrowserConfig) -> Result<ManagedBrowser, BrowserError> {
    let fp = LaunchFingerprint::from_config(cfg);

    // 1. 优先处理显式外部 cdp_url 附加
    let cdp_url = cfg.cdp_url.trim();
    if !cdp_url.is_empty() {
        let ws_url = resolve_cdp_ws_url(cdp_url).await?;
        let transport = CdpTransport::connect_websocket(&ws_url).await?;
        let cdp = CdpClient::new(transport);
        let _ = cdp.call("Target.setDiscoverTargets", json!({"discover": true})).await;
        return Ok(ManagedBrowser {
            cdp,
            child: None,
            is_windows_host: false,
            launch_fingerprint: fp,
            #[cfg(windows)]
            _job: None,
        });
    }

    // 2. 解析浏览器可执行文件
    let candidate = resolve_executable(&cfg.executable).map_err(BrowserError::NoBrowser)?;
    let is_windows_host = candidate.origin == BrowserOrigin::WindowsHost;

    // 3. 决定 Profile 目录（WSL2→Windows 强制落 Windows NTFS 避免 9p SQLite 锁死）
    let (host_profile_dir, browser_profile_arg) = if is_windows_host {
        let (linux_ntfs, win_path) = wsl_windows_profile_dir("default").ok_or_else(|| {
            BrowserError::Launch(
                "cannot resolve Windows %LOCALAPPDATA% path under /mnt/c/Users for browser profile"
                    .into(),
            )
        })?;
        std::fs::create_dir_all(&linux_ntfs)?;
        (linux_ntfs, win_path)
    } else {
        let dir = if cfg.profile_mode == ProfileMode::Ephemeral {
            cfg.profile_dir.join("ephemeral-host")
        } else {
            cfg.profile_dir.clone()
        };
        std::fs::create_dir_all(&dir)?;
        let arg = wsl_to_windows_path(&dir)
            .filter(|_| is_windows_host)
            .unwrap_or_else(|| dir.to_string_lossy().into_owned());
        (dir, arg)
    };

    let mut args = vec![
        format!("--user-data-dir={browser_profile_arg}"),
        format!("--window-size={},{}", cfg.viewport_width, cfg.viewport_height),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-background-timer-throttling".into(),
        "--disable-backgrounding-occluded-windows".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-features=CalculateNativeWinOcclusion,Translate".into(),
        "--disable-blink-features=AutomationControlled".into(),
        "--disable-popup-blocking".into(),
        "--metrics-recording-only".into(),
    ];
    if cfg.headless {
        args.push("--headless=new".into());
    }

    // 4. Unix 本机优先使用 `--remote-debugging-pipe`（零 TCP 端口），Windows/WSL2→Windows 走 WS
    #[cfg(unix)]
    if !is_windows_host {
        args.push("--remote-debugging-pipe".into());
        args.push("about:blank".into());
        let (child, transport) =
            crate::transport::spawn_chromium_pipe(Path::new(&candidate.path), &args)?;
        let cdp = CdpClient::new(transport);
        // 握手验证浏览器已就绪
        cdp.call("Browser.getVersion", json!({})).await.map_err(|err| {
            BrowserError::Launch(format!("browser started but CDP pipe handshake failed: {err}"))
        })?;
        let _ = cdp
            .call("Target.setDiscoverTargets", json!({"discover": true}))
            .await;
        return Ok(ManagedBrowser {
            cdp,
            child: Some(child),
            is_windows_host: false,
            launch_fingerprint: fp,
        });
    }

    // 5. WebSocket 模式（Windows 本机 / WSL2→Windows）：--remote-debugging-port=0 + DevToolsActivePort
    let active_port_file = host_profile_dir.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&active_port_file);

    args.push("--remote-debugging-port=0".into());
    args.push("about:blank".into());

    let mut command = tokio::process::Command::new(&candidate.path);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|err| {
        BrowserError::Launch(format!("failed to spawn `{}`: {err}", candidate.path))
    })?;

    #[cfg(windows)]
    let job = child.id().and_then(WindowsJobObject::attach_pid);

    let ws_url = match wait_devtools_active_port(&active_port_file, &mut child).await {
        Ok(url) => url,
        Err(err) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }
    };

    let transport = match CdpTransport::connect_websocket(&ws_url).await {
        Ok(t) => t,
        Err(err) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let hint = if is_windows_host {
                " (WSL2 requires `networkingMode=mirrored` in C:\\Users\\<you>\\.wslconfig to reach Windows 127.0.0.1)"
            } else {
                ""
            };
            return Err(BrowserError::Launch(format!(
                "failed to connect to browser CDP endpoint `{ws_url}`{hint}: {err}"
            )));
        }
    };

    let cdp = CdpClient::new(transport);
    let _ = cdp
        .call("Target.setDiscoverTargets", json!({"discover": true}))
        .await;
    Ok(ManagedBrowser {
        cdp,
        child: Some(child),
        is_windows_host,
        launch_fingerprint: fp,
        #[cfg(windows)]
        _job: job,
    })
}

async fn resolve_cdp_ws_url(raw: &str) -> Result<String, BrowserError> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        return Ok(raw.to_owned());
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let endpoint = format!("{}/json/version", raw.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
            .map_err(|err| BrowserError::Transport(err.to_string()))?;
        let json: Value = client
            .get(&endpoint)
            .send()
            .await
            .map_err(|err| {
                BrowserError::Transport(format!("failed to query `{endpoint}`: {err}"))
            })?
            .error_for_status()
            .map_err(|err| BrowserError::Transport(format!("`{endpoint}` returned error: {err}")))?
            .json()
            .await
            .map_err(|err| BrowserError::Transport(format!("invalid JSON from `{endpoint}`: {err}")))?;
        return json
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserError::Transport(
                    "CDP /json/version response missing `webSocketDebuggerUrl`".into(),
                )
            });
    }
    Err(BrowserError::InvalidArgument(
        "cdp_url must start with http://, https://, ws://, or wss://".into(),
    ))
}

async fn wait_devtools_active_port(
    file: &Path,
    child: &mut tokio::process::Child,
) -> Result<String, BrowserError> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(text) = tokio::fs::read_to_string(file).await {
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            if let (Some(port_str), Some(path)) = (lines.next(), lines.next())
                && let Ok(port) = port_str.parse::<u16>()
                && path.starts_with('/')
            {
                return Ok(format!("ws://127.0.0.1:{port}{path}"));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(BrowserError::Launch(format!(
                "browser exited prematurely ({status}) before writing DevToolsActivePort"
            )));
        }
        if Instant::now() >= deadline {
            return Err(BrowserError::Timeout(
                "timed out waiting for DevToolsActivePort from launched browser".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

/// Windows 平台 Job Object：确保主进程退出或崩溃时自动终止托管浏览器子进程树。
#[cfg(windows)]
struct WindowsJobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WindowsJobObject {}
#[cfg(windows)]
unsafe impl Sync for WindowsJobObject {}

#[cfg(windows)]
impl WindowsJobObject {
    fn attach_pid(pid: u32) -> Option<Self> {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if !proc_handle.is_null() {
                let _ = AssignProcessToJobObject(job, proc_handle);
                CloseHandle(proc_handle);
            }
            Some(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
