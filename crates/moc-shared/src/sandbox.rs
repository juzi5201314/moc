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
}

impl SandboxRunner {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bubblewrap => "bubblewrap",
            Self::Seatbelt => "sandbox-exec",
        }
    }
}

/// 当前平台的可用能力；由核心探测一次后缓存。
#[derive(Debug, Clone)]
pub struct SandboxSupport {
    /// 只描述工作区后端。独立写保护、附加层和 Worker 互不推断。
    pub workspace_runner: Option<SandboxRunner>,
    pub offline_modes: Vec<SessionPermission>,
    pub hardened_modes: Vec<SessionPermission>,
    pub landlock_abi: u32,
    pub worker_abi: u32,
    pub failures: Vec<(&'static str, String)>,
    /// 平台支持的隔离模式，始终包含 `Full`；YOLO 复用 `Full`，不单列。
    pub modes: Vec<SessionPermission>,
    /// Linux 下 bwrap 是否支持 `--overlay` 且探测通过。
    pub home_overlay: bool,
}

impl SandboxSupport {
    pub fn full_only() -> Self {
        Self {
            workspace_runner: None,
            offline_modes: Vec::new(),
            hardened_modes: Vec::new(),
            landlock_abi: 0,
            worker_abi: 0,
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
        if let Some(runner) = self.workspace_runner {
            details.push(
                t!(
                    "core.sandbox.workspace",
                    runner = runner.name(),
                    offline = list(&self.offline_modes),
                    overlay = self.home_overlay
                )
                .into_owned(),
            );
        }
        if self.landlock_abi > 0 {
            let sockets = |abi| match abi {
                9.. => t!("core.sandbox.both"),
                6.. => t!("core.sandbox.abstract"),
                _ => t!("core.sandbox.none"),
            };
            details.push(
                t!(
                    "core.sandbox.probe",
                    abi = self.landlock_abi,
                    modes = list(&self.hardened_modes)
                )
                .into_owned(),
            );
            if !self.hardened_modes.is_empty() {
                details.push(
                    t!("core.sandbox.sockets", sockets = sockets(self.landlock_abi)).into_owned(),
                );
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
