//! 零外部依赖的极薄运行环境基础类型与主目录探测。
//!
//! 由 `moc-bash-guard` 与 `moc-shared` 共同依赖并重导出，避免 `moc-shared` 反向依赖
//! `moc-bash-guard`，同时维持 `moc-bash-guard` 不依赖协议层或异步运行时的早期并行编译约束。

#![forbid(unsafe_code)]

#[cfg(windows)]
use std::ffi::OsString;
use std::path::PathBuf;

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
