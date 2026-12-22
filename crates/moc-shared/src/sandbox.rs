//! 跨平台沙盒能力描述与探测钩子。
//!
//! 实际平台探测（Linux bubblewrap / macOS seatbelt）由 `moc-core` 在启动时注册，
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
    pub runner: Option<SandboxRunner>,
    /// 平台支持的隔离模式，始终包含 `Full`；YOLO 复用 `Full`，不单列。
    pub modes: Vec<SessionPermission>,
    /// Linux 下 bwrap 是否支持 `--overlay` 且探测通过。
    pub home_overlay: bool,
}

impl SandboxSupport {
    pub fn full_only() -> Self {
        Self {
            runner: None,
            modes: vec![SessionPermission::Full],
            home_overlay: false,
        }
    }

    pub fn supports(&self, mode: SessionPermission) -> bool {
        self.modes.contains(&mode.sandbox_mode())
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
