//! Windows 上的 Bash：自动选择和设置页按同一顺序查找，不运行候选程序。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::{ShellChoice, ShellKind};

#[cfg(windows)]
pub(super) fn candidates(
    path: Option<&OsStr>,
    git_bash: Option<&OsStr>,
) -> impl Iterator<Item = ShellChoice> {
    let mut git_roots: Vec<_> = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join("Git"))
        .collect();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        git_roots.push(PathBuf::from(local).join("Programs").join("Git"));
    }
    let mut drive = std::env::var_os("SystemDrive").unwrap_or_else(|| "C:".into());
    drive.push(r"\");
    search(git_bash, git_roots, Path::new(&drive), path)
}

enum Runtime {
    Msys2,
    Cygwin,
}

fn runtime(program: &Path) -> Option<Runtime> {
    let bin = program.parent()?;
    if bin.join("cygwin1.dll").is_file() {
        Some(Runtime::Cygwin)
    } else if bin.join("msys-2.0.dll").is_file() {
        Some(Runtime::Msys2)
    } else {
        None
    }
}

pub(super) fn display_name(program: &Path) -> &'static str {
    match runtime(program) {
        Some(Runtime::Msys2) => "MSYS2 Bash",
        Some(Runtime::Cygwin) => "Cygwin Bash",
        None => "bash",
    }
}

/// Git 的 bin/bash.exe 是包装器，原始 MSYS2/Cygwin 则直接走 Bash 语义。
pub(super) fn kind(program: &Path) -> ShellKind {
    if runtime(program).is_some() {
        ShellKind::Bash
    } else {
        ShellKind::GitBash
    }
}

fn search(
    git_bash: Option<&OsStr>,
    git_roots: Vec<PathBuf>,
    drive: &Path,
    path: Option<&OsStr>,
) -> impl Iterator<Item = ShellChoice> + use<> {
    let explicit = git_bash.map(PathBuf::from).filter(|program| {
        program.file_name().is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().to_str(),
                Some("bash.exe" | "sh.exe" | "bash" | "sh")
            )
        }) && program.is_file()
    });
    let git = git_roots
        .into_iter()
        .map(|root| root.join("bin").join("bash.exe"));
    let path = path.map(OsStr::to_owned);
    let drive = drive.to_path_buf();
    // 命中显式路径或常规 Git 安装时，自动选择不必访问 PATH 上的其余目录。
    explicit
        .into_iter()
        .chain(git.filter(|program| program.is_file()))
        .map(|program| ShellChoice {
            kind: kind(&program),
            program,
        })
        .chain(std::iter::once_with(move || scan(&drive, path.as_deref())).flatten())
}

/// Git 自带的 usr/bin 也有 msys-2.0.dll，应优先选用同一安装下的 Git 包装器。
fn git_wrapper(dir: &Path) -> Option<PathBuf> {
    let parent = dir.parent()?;
    let root = if dir.ends_with("usr/bin") {
        let root = parent.parent()?;
        root.join("cmd").join("git.exe").is_file().then_some(root)?
    } else if dir.join("git.exe").is_file() || dir.join("git.cmd").is_file() {
        parent
    } else {
        return None;
    };
    // MSYS2 和 Cygwin 自身也可以安装 git.exe。
    let program = root.join("bin").join("bash.exe");
    (program.is_file() && runtime(&program).is_none()).then_some(program)
}

fn scan(drive: &Path, path: Option<&OsStr>) -> Vec<ShellChoice> {
    let mut git = Vec::new();
    let mut msys = Vec::new();
    let mut cygwin = Vec::new();
    let standard = [
        drive.join("msys64").join("usr").join("bin"),
        drive.join("msys32").join("usr").join("bin"),
        drive.join("cygwin64").join("bin"),
        drive.join("cygwin").join("bin"),
    ];
    let dirs = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute());
    for dir in standard.into_iter().chain(dirs) {
        if let Some(program) = git_wrapper(&dir) {
            git.push(ShellChoice {
                kind: ShellKind::GitBash,
                program,
            });
            continue;
        }
        let program = dir.join("bash.exe");
        if !program.is_file() {
            continue;
        }
        // 单独的 bash.exe 可能只是 System32 下的 WSL 启动器，不能据此自动选择。
        let bucket = match runtime(&program) {
            Some(Runtime::Msys2) => &mut msys,
            Some(Runtime::Cygwin) => &mut cygwin,
            None => continue,
        };
        bucket.push(ShellChoice {
            kind: ShellKind::Bash,
            program,
        });
    }
    git.extend(msys);
    git.extend(cygwin);
    git
}

/// 不加载 profile 时也要能找到 ls、grep 等同发行版工具。只改子进程的 PATH。
pub(super) fn tool_path(program: &Path, path: Option<&OsStr>) -> Option<OsString> {
    let bin = program.parent().filter(|dir| dir.is_absolute())?;
    let inherited = path.into_iter().flat_map(std::env::split_paths);
    std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(inherited.filter(|p| p != bin)))
        .ok()
}

#[cfg(test)]
mod tests;
