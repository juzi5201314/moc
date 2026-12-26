//! 零外部依赖的跨 crate 基础环境类型与用户目录工具。
//!
//! 抽离 `ShellKind` 与 `home_dir` 供 `moc-shared` 与 `moc-bash-guard` 共同重导出，
//! 既解除前端对 `moc-bash-guard` / `brush-parser` 的编译依赖，也避免 `moc-bash-guard`
//! 反向依赖 `moc-shared` 而阻塞工作区早期并行编译。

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
