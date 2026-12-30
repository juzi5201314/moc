//! 跨平台沙盒能力描述与探测钩子。
//!
//! 后端探测由 `moc-core` 在启动时注册，
//! 前端与配置目录通过统一接口读取缓存后的探测结果。

use std::sync::OnceLock;

use moc_protocol::SessionPermission;

/// 实际执行约束的平台后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxRunner {
    Bubblewrap,
    Seatbelt,
    ProcessContainer,
}

/// Shell 的实际网络边界。只有 Open 能使用外部网络与宿主代理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ShellNetwork {
    Open,
    Loopback,
    Off,
}

impl ShellNetwork {
    pub fn external(self) -> bool {
        self == Self::Open
    }

    pub fn label(self) -> std::borrow::Cow<'static, str> {
        use moc_i18n::t;
        match self {
            Self::Open => t!("core.sandbox.net_open"),
            Self::Loopback => t!("core.sandbox.net_loopback"),
            Self::Off => t!("core.sandbox.net_off"),
        }
    }
}

/// 旧会话可保留其他平台的权限值，但它们不是本机候选。
pub const HOST_MODES: &[SessionPermission] = &[
    SessionPermission::Full,
    SessionPermission::Yolo,
    SessionPermission::Workspace,
    SessionPermission::WorkspaceOnly,
    #[cfg(target_os = "linux")]
    SessionPermission::Landlock,
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum WorkerIsolation {
    #[default]
    Unchecked,
    Absent,
    Enforced,
    Failed,
}

/// 子进程握手与权限菜单使用同一个能力组合，不能由内核版本推断某个挂载后端成功。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LandlockProfile {
    pub writes: bool,
    pub signals: bool,
    pub abstract_socket: bool,
    pub pathname_socket: bool,
}

impl LandlockProfile {
    pub fn for_mode(mode: SessionPermission, network: bool, abi: u32) -> Self {
        let strict = mode == SessionPermission::WorkspaceOnly;
        let sockets = strict || !network;
        Self {
            writes: abi >= 3 && (strict || mode == SessionPermission::Landlock),
            signals: abi >= 6,
            abstract_socket: abi >= 6 && sockets,
            pathname_socket: abi >= 9 && sockets,
        }
    }
}
/// 当前平台的可用能力；由核心探测一次后缓存。
#[derive(Debug, Clone)]
pub struct SandboxSupport {
    /// 只描述工作区后端。独立写保护、附加层和 Worker 互不推断。
    pub workspace_runner: Option<SandboxRunner>,
    pub offline_modes: Vec<SessionPermission>,
    /// 仅回环必须经过独立的正向探测，不能从支持禁网推断。
    pub loopback_modes: Vec<SessionPermission>,
    /// 按模式、是否联网记录实际通过启动探针的能力。
    pub profiles: Vec<(SessionPermission, bool, LandlockProfile)>,
    pub landlock_abi: u32,
    pub policy_notes: Vec<String>,
    pub worker_abi: u32,
    pub worker: WorkerIsolation,
    pub pty_modes: Vec<(SessionPermission, ShellNetwork)>,
    /// 普通工作区内实际启动另一层隔离。失败仅用于诊断，不影响外层命令。
    pub nested_workspace: Option<Result<(), String>>,
    pub failures: Vec<(&'static str, String)>,
    /// 平台支持的隔离模式，始终包含 `Full`；YOLO 复用 `Full`，不单列。
    pub modes: Vec<SessionPermission>,
    /// Linux 下 bwrap 是否支持 `--overlay` 且探测通过。
    pub home_overlay: bool,
}

impl SandboxSupport {
    pub fn profile(&self, mode: SessionPermission, network: bool) -> LandlockProfile {
        self.profiles
            .iter()
            .find(|(m, n, _)| *m == mode && *n == network)
            .map(|(_, _, p)| *p)
            .unwrap_or_default()
    }

    pub fn record(&mut self, mode: SessionPermission, network: bool, abi: u32) {
        if abi >= 3 {
            self.profiles
                .push((mode, network, LandlockProfile::for_mode(mode, network, abi)));
        }
    }
    pub fn full_only() -> Self {
        Self {
            workspace_runner: None,
            offline_modes: Vec::new(),
            loopback_modes: Vec::new(),
            profiles: Vec::new(),
            landlock_abi: 0,
            policy_notes: Vec::new(),
            worker_abi: 0,
            worker: WorkerIsolation::Unchecked,
            pty_modes: Vec::new(),
            nested_workspace: None,
            failures: Vec::new(),
            modes: vec![SessionPermission::Full],
            home_overlay: false,
        }
    }

    pub fn supports(&self, mode: SessionPermission) -> bool {
        self.modes.contains(&mode.sandbox_mode())
    }

    pub fn failure(&self, capability: &str) -> Option<&str> {
        self.failures
            .iter()
            .find(|(key, _)| *key == capability)
            .map(|(_, reason)| reason.as_str())
    }

    /// 按实际探测到的组合报告；内核支持某项不代表工作区和 Worker 均已启用。
    pub fn diagnostics(&self) -> Vec<String> {
        use moc_i18n::t;
        let list = |modes: &[SessionPermission]| {
            if modes.is_empty() {
                return "—".to_owned();
            }
            modes
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut details = Vec::new();
        if self.workspace_runner.is_some() {
            details.push(
                t!(
                    "core.sandbox.workspace",
                    offline = list(&self.offline_modes),
                    loopback = list(&self.loopback_modes)
                )
                .into_owned(),
            );
            #[cfg(target_os = "linux")]
            details.push(t!("core.sandbox.overlay", overlay = self.home_overlay).into_owned());
        }
        let nested = match &self.nested_workspace {
            None => t!("core.sandbox.unchecked"),
            Some(Ok(())) => t!("core.sandbox.verified"),
            Some(Err(reason)) => t!("core.sandbox.failed", reason = reason),
        };
        details.push(t!("core.sandbox.nested", status = nested).into_owned());
        let pty = self
            .pty_modes
            .iter()
            .map(|(mode, network)| format!("{} ({})", mode.as_str(), network.label()))
            .collect::<Vec<_>>();
        if !pty.is_empty() {
            details.push(t!("core.sandbox.terminal", modes = pty.join(", ")).into_owned());
        } else if self.failure("pty").is_none() {
            details.push(t!("core.sandbox.terminal_unchecked").into_owned());
        }
        details.extend(self.policy_notes.iter().cloned());
        match self.worker {
            WorkerIsolation::Absent => details.push(t!("core.sandbox.worker_legacy").into_owned()),
            WorkerIsolation::Enforced => {
                details.push(t!("core.sandbox.worker_isolated").into_owned())
            }
            WorkerIsolation::Failed => details.push(t!("core.sandbox.worker_failed").into_owned()),
            WorkerIsolation::Unchecked => {}
        }
        if self.landlock_abi > 0 {
            let sockets = |abi| match abi {
                9.. => t!("core.sandbox.both"),
                6.. => t!("core.sandbox.abstract"),
                _ => t!("core.sandbox.none"),
            };
            let modes = |filter: fn(LandlockProfile) -> bool| {
                let mut modes = Vec::new();
                for &(mode, _, profile) in &self.profiles {
                    if filter(profile) && !modes.contains(&mode) {
                        modes.push(mode);
                    }
                }
                list(&modes)
            };
            details.push(
                t!(
                    "core.sandbox.probe",
                    abi = self.landlock_abi,
                    modes = modes(|p| p.writes)
                )
                .into_owned(),
            );
            for (name, enabled) in [
                ("signals", modes(|p| p.signals)),
                ("abstract_socket", modes(|p| p.abstract_socket)),
                ("pathname_socket", modes(|p| p.pathname_socket)),
            ] {
                if enabled != "—" {
                    details.push(format!("Landlock {name}: {enabled}"));
                }
            }
            if self.worker_abi != 0 {
                let mut restrictions = vec!["FS"];
                for (min, name) in [(4, "TCP"), (5, "IOCTL"), (6, "signal"), (10, "UDP")] {
                    if self.worker_abi >= min {
                        restrictions.push(name);
                    }
                }
                details.push(
                    t!(
                        "core.sandbox.worker",
                        abi = self.worker_abi,
                        blocked = restrictions.join(", "),
                        sockets = sockets(self.worker_abi)
                    )
                    .into_owned(),
                );
            }
        }
        details.extend(
            self.failures
                .iter()
                .map(|(key, reason)| format!("{key}: {reason}")),
        );
        details
    }
}

static DETECTOR: OnceLock<fn() -> SandboxSupport> = OnceLock::new();
static SUPPORT: OnceLock<SandboxSupport> = OnceLock::new();

/// 注册当前平台的实际沙盒探测函数（由 `moc-core` 在初始化前调用）。
pub fn register_detector(detector: fn() -> SandboxSupport) {
    let _ = DETECTOR.set(detector);
}

/// 进程内只探测一次；未注册平台探测函数时退回 [`SandboxSupport::full_only`]。
pub fn detect() -> SandboxSupport {
    if let Some(cached) = SUPPORT.get() {
        return cached.clone();
    }
    if let Some(detector) = DETECTOR.get() {
        return SUPPORT.get_or_init(detector).clone();
    }
    SandboxSupport::full_only()
}
