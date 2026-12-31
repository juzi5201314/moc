//! `moc-bash-guard` 与 `moc-shared` 共用的 Shell 类型和主目录探测。
//! 只用标准库，两个调用方可独立编译。

#![forbid(unsafe_code)]

#[cfg(windows)]
use std::ffi::OsString;
use std::path::PathBuf;

/// 不持有 Core 的平台辅助命令。入口按当前配置为每次启动单独设置环境。
#[derive(Clone, Copy)]
pub enum ChildKind {
    Helper,
    Git,
    Browser,
    Shell,
}

type ConfigureChild = dyn Fn(ChildKind, &mut std::process::Command) + Send + Sync;
static CONFIGURE_CHILD: std::sync::OnceLock<Box<ConfigureChild>> = std::sync::OnceLock::new();
pub mod environment;

impl ChildKind {
    pub fn register(configure: impl Fn(Self, &mut std::process::Command) + Send + Sync + 'static) {
        let _ = CONFIGURE_CHILD.set(Box::new(configure));
    }

    pub fn command(self, program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        environment::configure(&mut command);
        if let Some(configure) = CONFIGURE_CHILD.get() {
            configure(self, &mut command);
        }
        command
    }
}

/// 实际执行命令的 shell 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    Bash,
    Zsh,
    Sh,
    Fish,
    Nushell,
    GitBash,
    PowerShell,
    Cmd,
}

impl ShellKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Sh => "sh",
            Self::Fish => "fish",
            Self::Nushell => "nu",
            Self::GitBash => "git-bash",
            Self::PowerShell => "powershell",
            Self::Cmd => "cmd",
        }
    }
}

/// 返回用户主目录，兼容 Unix、原生 Windows 和 Git Bash。
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(path) = std::env::var_os("USERPROFILE") {
            return Some(PathBuf::from(path));
        }
        if let (Some(drive), Some(path)) =
            (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut home = OsString::from(drive);
            home.push(path);
            return Some(PathBuf::from(home));
        }
    }
    std::env::var_os("HOME").map(PathBuf::from)
}
