//! 平台 shell 的选择、发现、可用性探测、启动参数与 PTY 输入。
//!
//! 目标只有一个：同一段命令只依赖确定的解释器语义。自动探测在 Unix 上优先
//! bash/zsh（其余 shell 回退），Windows 按 Git Bash → PowerShell → cmd 回退；
//! 同时支持通过 `[tools.bash].shell` 显式指定任意可用 shell，并在设置页提供
//! 全部已安装 shell 枚举与即时可用性检测。

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use moc_i18n::t;
use moc_protocol::ShellTestResult;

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

/// 选中的 shell：类型与可执行文件路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellChoice {
    pub kind: ShellKind,
    pub program: PathBuf,
}

impl ShellChoice {
    pub fn label(&self) -> &'static str {
        self.kind.label()
    }

    /// 面向界面展示的简短名称：保留 `dash`、`pwsh`、`ksh` 等真实可执行名，便于区分同族 shell。
    pub fn display_name(&self) -> String {
        let stem = program_stem(&self.program);
        match self.kind {
            ShellKind::PowerShell if stem.starts_with("pwsh") => "pwsh".to_owned(),
            ShellKind::Sh if !stem.is_empty() => stem,
            _ => self.kind.label().to_owned(),
        }
    }

    /// 提示词里展示的 `bash (/bin/bash)` 形式。
    pub fn summary(&self) -> String {
        format!("{} ({})", self.label(), self.program.display())
    }

    /// 设置页下拉项展示的 `zsh (/bin/zsh)` / `dash (/usr/bin/dash)` 形式。
    pub fn display_summary(&self) -> String {
        format!("{} ({})", self.display_name(), self.program.display())
    }
}

/// 解析显式 `[tools.bash].shell` 配置时的失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellResolveError {
    NoPlatformShell,
    InvalidChars,
    NotFound(String),
    NotFile(PathBuf),
    NotExecutable(PathBuf),
}

impl ShellResolveError {
    /// 给模型/工具错误用的精确英文说明。
    pub fn to_tool_message(&self) -> String {
        match self {
            Self::NoPlatformShell => "no supported shell found on this platform".to_owned(),
            Self::InvalidChars => {
                "configured tools.bash.shell contains control characters".to_owned()
            }
            Self::NotFound(value) => format!("configured shell not found: {value}"),
            Self::NotFile(path) => {
                format!("configured shell is not a regular file: {}", path.display())
            }
            Self::NotExecutable(path) => {
                format!("configured shell is not executable: {}", path.display())
            }
        }
    }

    /// 给用户设置页反馈用的本地化说明。
    pub fn to_user_message(&self) -> String {
        match self {
            Self::NoPlatformShell => t!("core.shell.no_platform_shell").into_owned(),
            Self::InvalidChars => t!("core.shell.invalid_chars").into_owned(),
            Self::NotFound(value) => t!("core.shell.not_found", path = value).into_owned(),
            Self::NotFile(path) => {
                t!("core.shell.not_file", path = path.display().to_string()).into_owned()
            }
            Self::NotExecutable(path) => t!(
                "core.shell.not_executable",
                path = path.display().to_string()
            )
            .into_owned(),
        }
    }
}

/// 配置值是否表示自动探测平台默认 shell。
pub fn is_auto(configured: &str) -> bool {
    let trimmed = configured.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto")
}

/// 按 `[tools.bash].shell` 配置解析实际使用的 shell；空或 `"auto"` 回落到平台默认探测。
pub fn resolve_configured(configured: &str) -> Result<ShellChoice, ShellResolveError> {
    if is_auto(configured) {
        return detect().cloned().ok_or(ShellResolveError::NoPlatformShell);
    }
    resolve_explicit(configured.trim(), std::env::var_os("PATH").as_deref())
}

/// 解析显式指定的 shell 路径或命令名（便于单测注入 `PATH`）。
pub fn resolve_explicit(
    raw: &str,
    path_env: Option<&OsStr>,
) -> Result<ShellChoice, ShellResolveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ShellResolveError::NotFound(String::new()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ShellResolveError::InvalidChars);
    }
    let has_separator = trimmed.contains('/') || trimmed.contains('\\') || trimmed.starts_with('~');
    let program = if has_separator {
        let expanded = crate::config::expand_user_path(trimmed);
        validate_shell_file(&expanded)?;
        expanded
    } else {
        find_executable_in_path(trimmed, path_env)
            .ok_or_else(|| ShellResolveError::NotFound(trimmed.to_owned()))?
    };
    Ok(ShellChoice {
        kind: kind_for(&program),
        program,
    })
}

fn validate_shell_file(path: &Path) -> Result<(), ShellResolveError> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ShellResolveError::NotFound(path.display().to_string()));
        }
        Err(_) => {
            return Err(ShellResolveError::NotExecutable(path.to_path_buf()));
        }
    };
    if !metadata.is_file() {
        return Err(ShellResolveError::NotFile(path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(ShellResolveError::NotExecutable(path.to_path_buf()));
        }
    }
    Ok(())
}

fn find_executable_in_path(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        find_in_path(name, path_env)
    }
    #[cfg(windows)]
    {
        find_in_path_windows(name, path_env)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (name, path_env);
        None
    }
}

/// 枚举当前环境中所有可用的 shell（动态扫描、不缓存，便于设置页实时反映新装 shell）。
pub fn available() -> Vec<ShellChoice> {
    #[cfg(unix)]
    {
        let etc_shells = std::fs::read_to_string("/etc/shells").ok();
        available_unix(
            std::env::var_os("SHELL").as_deref(),
            etc_shells.as_deref(),
            std::env::var_os("PATH").as_deref(),
            &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"],
        )
    }
    #[cfg(windows)]
    {
        available_windows(
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("MOC_GIT_BASH_PATH").as_deref(),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// 可用性探测探针：验证 shell 确实能按 moc 的启动参数执行命令并输出预期结果。
const PROBE_TOKEN: &str = "moc_shell_ok";
const PROBE_COMMAND: &str = "echo moc_shell_ok";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 当场检测配置值或自定义路径对应的 shell 是否可用。
pub async fn probe(configured: &str) -> ShellTestResult {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return ShellTestResult {
            ok: false,
            kind: None,
            path: None,
            message: t!("core.shell.empty").into_owned(),
        };
    }
    let choice = match resolve_configured(trimmed) {
        Ok(choice) => choice,
        Err(error) => {
            return ShellTestResult {
                ok: false,
                kind: None,
                path: None,
                message: error.to_user_message(),
            };
        }
    };
    probe_choice(&choice).await
}

/// 实际启动一次非交互子进程校验 shell 可执行且具备基本命令解释能力。
pub async fn probe_choice(choice: &ShellChoice) -> ShellTestResult {
    let kind_name = choice.display_name();
    let path_str = choice.program.display().to_string();

    let mut std_cmd = std::process::Command::new(&choice.program);
    apply_arguments(&mut std_cmd, choice, PROBE_COMMAND);
    std_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("BASH_ENV")
        .env_remove("ENV");

    let mut command = tokio::process::Command::from(std_cmd);
    command.kill_on_drop(true);

    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ShellTestResult {
                ok: false,
                kind: Some(kind_name),
                path: Some(path_str),
                message: t!("core.shell.spawn_failed", error = error.to_string()).into_owned(),
            };
        }
    };

    let output = match tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return ShellTestResult {
                ok: false,
                kind: Some(kind_name),
                path: Some(path_str),
                message: t!("core.shell.spawn_failed", error = error.to_string()).into_owned(),
            };
        }
        Err(_) => {
            return ShellTestResult {
                ok: false,
                kind: Some(kind_name),
                path: Some(path_str),
                message: t!("core.shell.timeout", secs = PROBE_TIMEOUT.as_secs()).into_owned(),
            };
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| {
                let mut text: String = line.chars().take(160).collect();
                if line.chars().count() > 160 {
                    text.push('…');
                }
                text
            });
        let status = output.status.to_string();
        let message = match detail {
            Some(detail) => t!(
                "core.shell.exit_failed_detail",
                status = status,
                detail = detail
            )
            .into_owned(),
            None => t!("core.shell.exit_failed", status = status).into_owned(),
        };
        return ShellTestResult {
            ok: false,
            kind: Some(kind_name),
            path: Some(path_str),
            message,
        };
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let clean = stdout.trim_start_matches('\u{feff}').trim();
    if clean != PROBE_TOKEN {
        return ShellTestResult {
            ok: false,
            kind: Some(kind_name),
            path: Some(path_str),
            message: t!("core.shell.unexpected_output").into_owned(),
        };
    }

    ShellTestResult {
        ok: true,
        kind: Some(kind_name.clone()),
        path: Some(path_str.clone()),
        message: t!("core.shell.probe_ok", kind = kind_name, path = path_str).into_owned(),
    }
}

static DETECTED: OnceLock<Option<ShellChoice>> = OnceLock::new();

/// 进程内第一次调用时探测并缓存；所有调用方看到同一个默认 shell。
pub fn detect() -> Option<&'static ShellChoice> {
    DETECTED
        .get_or_init(|| {
            resolve(
                std::env::var_os("SHELL").as_deref(),
                std::env::var_os("PATH").as_deref(),
                std::env::var_os("MOC_GIT_BASH_PATH").as_deref(),
            )
        })
        .as_ref()
}

/// 纯探测逻辑，文件系统与环境由调用方给出，便于测试。
pub fn resolve(
    shell: Option<&OsStr>,
    path: Option<&OsStr>,
    git_bash: Option<&OsStr>,
) -> Option<ShellChoice> {
    #[cfg(unix)]
    {
        let _ = git_bash;
        resolve_unix(shell, path)
    }
    #[cfg(windows)]
    {
        let _ = shell;
        resolve_windows(path, git_bash)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (shell, path, git_bash);
        None
    }
}

/// 生成非交互执行参数。返回程序路径和除程序名以外的参数。
///
/// cmd 的带引号命令不能直接使用这里的参数，必须走 `apply_arguments` 的 raw_arg 路径。
pub fn command_line(choice: &ShellChoice, command: &str) -> (PathBuf, Vec<OsString>) {
    let mut args = Vec::new();
    match choice.kind {
        ShellKind::Bash | ShellKind::GitBash => {
            args.extend(["--noprofile", "--norc", "-c"].map(OsString::from));
            args.push(command.into());
        }
        ShellKind::Zsh => {
            // zsh 的 -f 等价于 no-rcs，避免用户配置改变非交互行为。
            args.extend(["-f", "-c"].map(OsString::from));
            args.push(command.into());
        }
        ShellKind::Sh => {
            args.extend(["-c"].map(OsString::from));
            args.push(command.into());
        }
        ShellKind::Fish => {
            args.extend(["--no-config", "-c"].map(OsString::from));
            args.push(command.into());
        }
        ShellKind::Nushell => {
            args.extend(["--no-config-file", "-c"].map(OsString::from));
            args.push(command.into());
        }
        ShellKind::PowerShell => {
            args.extend(
                ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"].map(OsString::from),
            );
            args.push(wrap_powershell(command).into());
        }
        ShellKind::Cmd => {
            args.extend(["/D", "/S", "/C"].map(OsString::from));
            args.push(wrap_cmd(command).into());
        }
    }
    (choice.program.clone(), args)
}

/// 把非交互命令写到进程上。cmd 的 `/C` 字符串必须原样交给系统：Rust 对普通参数
/// 的 CRT 转义会把内层引号写成 `\"`，cmd 不认这种转义，带空格的路径会被拆坏。
pub fn apply_arguments(command: &mut std::process::Command, choice: &ShellChoice, text: &str) {
    #[cfg(windows)]
    if choice.kind == ShellKind::Cmd {
        use std::os::windows::process::CommandExt;
        command.args(["/D", "/S", "/C"]);
        command.raw_arg(wrap_cmd(text));
        return;
    }
    let (_, args) = command_line(choice, text);
    command.args(args);
}

/// chcp 让 cmd 的内建命令与重定向使用 UTF-8；括号隔离用户命令里的 &。
fn wrap_cmd(command: &str) -> String {
    format!("chcp 65001>nul & ({command})")
}

/// Windows PTY 先起一个空闲 shell：portable-pty 不能在挂起状态创建进程，
/// 必须先加入 Job Object 再发送命令，否则命令派生的子进程会逃出作业。
#[cfg(windows)]
pub fn pty_idle_command(choice: &ShellChoice) -> (PathBuf, Vec<OsString>) {
    let args = match choice.kind {
        ShellKind::Bash | ShellKind::GitBash => {
            vec![
                OsString::from("--noprofile"),
                OsString::from("--norc"),
                OsString::from("-i"),
            ]
        }
        ShellKind::Zsh => vec![OsString::from("-f"), OsString::from("-i")],
        ShellKind::Sh => vec![OsString::from("-i")],
        ShellKind::Fish => vec![OsString::from("--no-config"), OsString::from("-i")],
        ShellKind::Nushell => vec![OsString::from("--no-config-file")],
        ShellKind::PowerShell => vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NoExit"),
        ],
        ShellKind::Cmd => vec![
            OsString::from("/D"),
            OsString::from("/Q"),
            OsString::from("/K"),
            OsString::from("chcp 65001>nul & prompt $S"),
        ],
    };
    (choice.program.clone(), args)
}

/// 写入空闲 shell 的命令与用户 stdin。Windows 的分隔符与收尾语法按 shell 区分。
#[cfg(windows)]
pub fn pty_input(choice: &ShellChoice, command: &str, stdin: Option<&str>) -> Vec<u8> {
    let command = if command.trim().is_empty() {
        "rem"
    } else {
        command
    };
    let stdin = stdin.unwrap_or_default();
    match choice.kind {
        ShellKind::Cmd => {
            let command = command
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\n', "\r");
            // exit 和用户命令写在同一行，免得没读完的 stdin 被外层 cmd 当成命令执行。
            format!("({command}) 2>&1 & exit\r{stdin}").into_bytes()
        }
        ShellKind::Bash
        | ShellKind::GitBash
        | ShellKind::Zsh
        | ShellKind::Sh
        | ShellKind::Fish
        | ShellKind::Nushell
        | ShellKind::PowerShell => {
            let command = command.replace("\r\n", "\n");
            format!("{command}\nexit\n{stdin}").into_bytes()
        }
    }
}

/// 系统提示与工具描述共用的语法说明。
pub fn dialect(choice: &ShellChoice) -> &'static str {
    match choice.kind {
        ShellKind::Bash | ShellKind::GitBash => "POSIX/bash syntax",
        ShellKind::Zsh => "POSIX/bash-compatible syntax (zsh semantics apply)",
        ShellKind::Sh => "POSIX sh syntax",
        ShellKind::Fish => "fish shell syntax",
        ShellKind::Nushell => "Nushell syntax",
        ShellKind::PowerShell => "PowerShell syntax",
        ShellKind::Cmd => "cmd.exe syntax",
    }
}

/// PowerShell 的 UTF-8 与退出码包装：`$LASTEXITCODE` 优先，cmdlet 失败回退 `$?`。
fn wrap_powershell(command: &str) -> String {
    format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $OutputEncoding=[Text.Encoding]::UTF8;\n\
         {command}\n\
         $moc_ok=$?; $moc_code=$LASTEXITCODE; \
         if ($null -ne $moc_code) {{ exit [int]$moc_code }}; \
         if (-not $moc_ok) {{ exit 1 }}; exit 0"
    )
}

/// 去掉 `.exe` / `.cmd` 等扩展名后的小写可执行名，用于跨平台识别 shell 类型。
fn program_stem(program: &Path) -> String {
    let raw = program
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    raw.strip_suffix(".exe")
        .or_else(|| raw.strip_suffix(".cmd"))
        .or_else(|| raw.strip_suffix(".bat"))
        .unwrap_or(&raw)
        .to_owned()
}

/// 根据可执行文件名推断 shell 类型；未知自定义 shell 回退 POSIX `Sh`（`-c`）。
pub fn kind_for(program: &Path) -> ShellKind {
    let stem = program_stem(program);
    if stem == "zsh" || stem.starts_with("zsh-") || stem.starts_with("zsh.") {
        ShellKind::Zsh
    } else if stem == "bash" || stem.starts_with("bash-") || stem.starts_with("bash.") {
        #[cfg(windows)]
        {
            ShellKind::GitBash
        }
        #[cfg(not(windows))]
        {
            ShellKind::Bash
        }
    } else if stem == "fish" || stem.starts_with("fish-") || stem.starts_with("fish.") {
        ShellKind::Fish
    } else if stem == "nu" || stem == "nushell" {
        ShellKind::Nushell
    } else if stem == "pwsh" || stem.starts_with("pwsh-") || stem == "powershell" {
        ShellKind::PowerShell
    } else if stem == "cmd" {
        ShellKind::Cmd
    } else {
        ShellKind::Sh
    }
}

#[cfg(unix)]
const UNIX_SHELL_NAMES: &[&str] = &[
    "bash", "zsh", "fish", "nu", "pwsh", "sh", "dash", "ash", "ksh", "mksh", "yash",
];

#[cfg(unix)]
fn is_known_unix_shell(program: &Path) -> bool {
    let name = program
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    UNIX_SHELL_NAMES.contains(&name.as_str())
        || matches!(name.as_str(), "ksh93" | "oksh" | "nushell")
        || name.starts_with("bash-")
        || name.starts_with("zsh-")
        || name.starts_with("fish-")
        || name.starts_with("pwsh-")
}

#[cfg(unix)]
fn available_unix(
    shell: Option<&OsStr>,
    etc_shells: Option<&str>,
    path: Option<&OsStr>,
    standard_dirs: &[&str],
) -> Vec<ShellChoice> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    // 1. 当前用户的 $SHELL（须为已知交互/命令 shell，排除 nologin/rbash/git-shell 等）。
    if let Some(shell) = shell {
        let candidate = PathBuf::from(shell);
        if is_known_unix_shell(&candidate) {
            candidates.push(candidate);
        }
    }
    // 2. /etc/shells 注册的合法 shell。
    if let Some(content) = etc_shells {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let candidate = PathBuf::from(trimmed);
            if is_known_unix_shell(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    // 3. 常见系统与 Homebrew 安装目录（优先于 PATH 中的 /usr/sbin 别名）。
    for directory in standard_dirs {
        for name in UNIX_SHELL_NAMES {
            candidates.push(Path::new(directory).join(name));
        }
    }
    // 4. PATH 中的其余已安装 shell。
    if let Some(path) = path {
        for directory in std::env::split_paths(path) {
            for name in UNIX_SHELL_NAMES {
                candidates.push(directory.join(name));
            }
        }
    }

    // 按 (canonical_path, basename) 去重：合并 /bin/bash 与 /usr/bin/bash 等 usr-merge 符号链接，
    // 同时保留指向同一二进制但 argv[0] 语义不同的 /bin/sh 与 /bin/bash，以及不同版本的 Homebrew bash。
    let mut seen: HashSet<(PathBuf, String)> = HashSet::new();
    let mut found: Vec<ShellChoice> = Vec::new();
    for candidate in candidates {
        if !is_executable(&candidate) {
            continue;
        }
        let canonical = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        let name = candidate
            .file_name()
            .map(|value| value.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !seen.insert((canonical, name)) {
            continue;
        }
        let kind = kind_for(&candidate);
        found.push(ShellChoice {
            kind,
            program: candidate,
        });
    }

    let default_key = resolve_unix(shell, path).map(|choice| {
        let canonical =
            std::fs::canonicalize(&choice.program).unwrap_or_else(|_| choice.program.clone());
        let name = choice
            .program
            .file_name()
            .map(|value| value.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        (canonical, name)
    });

    found.sort_by(|left, right| {
        let key_of = |choice: &ShellChoice| {
            let canonical =
                std::fs::canonicalize(&choice.program).unwrap_or_else(|_| choice.program.clone());
            let name = choice
                .program
                .file_name()
                .map(|value| value.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            (canonical, name)
        };
        let rank_of = |choice: &ShellChoice| {
            let is_default = default_key
                .as_ref()
                .is_some_and(|key| *key == key_of(choice));
            let kind_rank = match choice.kind {
                ShellKind::Bash | ShellKind::GitBash => 1u8,
                ShellKind::Zsh => 2,
                ShellKind::Fish => 3,
                ShellKind::Nushell => 4,
                ShellKind::PowerShell => 5,
                ShellKind::Sh => {
                    if program_stem(&choice.program) == "sh" {
                        6
                    } else {
                        7
                    }
                }
                ShellKind::Cmd => 8,
            };
            (
                !is_default,
                kind_rank,
                choice.display_name(),
                choice.program.clone(),
            )
        };
        rank_of(left).cmp(&rank_of(right))
    });
    found
}

#[cfg(unix)]
fn resolve_unix(shell: Option<&OsStr>, path: Option<&OsStr>) -> Option<ShellChoice> {
    let requested = shell
        .map(PathBuf::from)
        .filter(|candidate| is_bash_or_zsh(candidate) && is_executable(candidate));
    let prefer_bash = requested.as_ref().is_some_and(|candidate| {
        candidate
            .file_name()
            .is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().contains("bash"))
    });
    let order = if prefer_bash {
        [("bash", ShellKind::Bash), ("zsh", ShellKind::Zsh)]
    } else {
        [("zsh", ShellKind::Zsh), ("bash", ShellKind::Bash)]
    };

    if let Some(program) = requested {
        let kind = kind_for(&program);
        return Some(ShellChoice { kind, program });
    }
    for (name, kind) in order {
        if let Some(program) = find_in_path(name, path) {
            return Some(ShellChoice { kind, program });
        }
    }
    for (name, kind) in order {
        for directory in ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"] {
            let program = Path::new(directory).join(name);
            if is_executable(&program) {
                return Some(ShellChoice { kind, program });
            }
        }
    }
    // 最后回退 POSIX sh：至少能执行基本命令，避免整个工具不可用。
    let program = PathBuf::from("/bin/sh");
    program.is_file().then_some(ShellChoice {
        kind: ShellKind::Sh,
        program,
    })
}

#[cfg(unix)]
fn is_bash_or_zsh(program: &Path) -> bool {
    program.file_name().is_some_and(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        name.contains("bash") || name.contains("zsh")
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(unix)]
pub(crate) fn find_in_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(windows)]
fn available_windows(path: Option<&OsStr>, git_bash: Option<&OsStr>) -> Vec<ShellChoice> {
    let mut candidates: Vec<(PathBuf, Option<ShellKind>)> = Vec::new();
    if let Some(program) = git_bash.map(PathBuf::from) {
        candidates.push((program, Some(ShellKind::GitBash)));
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(directory) = std::env::var_os(key) {
            candidates.push((
                PathBuf::from(directory)
                    .join("Git")
                    .join("bin")
                    .join("bash.exe"),
                Some(ShellKind::GitBash),
            ));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push((
            PathBuf::from(local)
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe"),
            Some(ShellKind::GitBash),
        ));
    }
    if let Some(git) = find_in_path_windows("git", path)
        && let Some(root) = git.parent().and_then(Path::parent)
    {
        candidates.push((root.join("bin").join("bash.exe"), Some(ShellKind::GitBash)));
    }
    for unix_env in [r"C:\msys64\usr\bin\bash.exe", r"C:\cygwin64\bin\bash.exe"] {
        candidates.push((PathBuf::from(unix_env), Some(ShellKind::GitBash)));
    }
    if let Some(pwsh) = find_in_path_windows("pwsh", path) {
        candidates.push((pwsh, Some(ShellKind::PowerShell)));
    }
    if let Some(directory) = std::env::var_os("ProgramFiles") {
        let base = PathBuf::from(directory).join("PowerShell");
        candidates.push((base.join("7").join("pwsh.exe"), Some(ShellKind::PowerShell)));
        candidates.push((
            base.join("7-preview").join("pwsh.exe"),
            Some(ShellKind::PowerShell),
        ));
    }
    if let Some(ps) = find_in_path_windows("powershell", path) {
        candidates.push((ps, Some(ShellKind::PowerShell)));
    }
    if let Some(sys_root) = std::env::var_os("SystemRoot") {
        let sys_root = PathBuf::from(sys_root);
        candidates.push((
            sys_root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
            Some(ShellKind::PowerShell),
        ));
        if let Some(comspec) = std::env::var_os("COMSPEC") {
            candidates.push((PathBuf::from(comspec), Some(ShellKind::Cmd)));
        }
        candidates.push((
            sys_root.join("System32").join("cmd.exe"),
            Some(ShellKind::Cmd),
        ));
    } else if let Some(comspec) = std::env::var_os("COMSPEC") {
        candidates.push((PathBuf::from(comspec), Some(ShellKind::Cmd)));
    }
    let wsl_stub = std::env::var_os("SystemRoot").map(|root| {
        PathBuf::from(root)
            .join("System32")
            .join("bash.exe")
            .to_string_lossy()
            .to_ascii_lowercase()
    });
    for name in ["nu", "fish", "zsh", "bash"] {
        if let Some(found) = find_in_path_windows(name, path) {
            if name == "bash"
                && wsl_stub
                    .as_ref()
                    .is_some_and(|stub| found.to_string_lossy().to_ascii_lowercase() == *stub)
            {
                continue;
            }
            candidates.push((found, None));
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<ShellChoice> = Vec::new();
    for (program, explicit_kind) in candidates {
        if !program.is_file() {
            continue;
        }
        let canonical = std::fs::canonicalize(&program).unwrap_or_else(|_| program.clone());
        let key = canonical.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let kind = explicit_kind.unwrap_or_else(|| kind_for(&program));
        found.push(ShellChoice { kind, program });
    }
    found
}

#[cfg(windows)]
fn resolve_windows(path: Option<&OsStr>, git_bash: Option<&OsStr>) -> Option<ShellChoice> {
    // 1. 显式指定的 Git Bash（测试与高级用户的逃生口）。
    if let Some(program) = git_bash
        .map(PathBuf::from)
        .filter(|candidate| is_bash_program(candidate) && candidate.is_file())
    {
        return Some(ShellChoice {
            kind: ShellKind::GitBash,
            program,
        });
    }
    // 2. Git for Windows 的默认安装位置。
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(directory) = std::env::var_os(key) {
            let program = PathBuf::from(directory)
                .join("Git")
                .join("bin")
                .join("bash.exe");
            if program.is_file() {
                return Some(ShellChoice {
                    kind: ShellKind::GitBash,
                    program,
                });
            }
        }
    }
    // 3. 从 PATH 里的 git.exe 推导 <root>/bin/bash.exe。
    if let Some(git) = find_in_path_windows("git", path)
        && let Some(root) = git.parent().and_then(Path::parent)
    {
        let program = root.join("bin").join("bash.exe");
        if program.is_file() {
            return Some(ShellChoice {
                kind: ShellKind::GitBash,
                program,
            });
        }
    }
    // 4. PowerShell 7，其次 Windows PowerShell 5.1。
    if let Some(program) = find_in_path_windows("pwsh", path).or_else(|| {
        std::env::var_os("ProgramFiles").map(|directory| {
            PathBuf::from(directory)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe")
        })
    }) && program.is_file()
    {
        return Some(ShellChoice {
            kind: ShellKind::PowerShell,
            program,
        });
    }
    if let Some(program) = find_in_path_windows("powershell", path).or_else(|| {
        std::env::var_os("SystemRoot").map(|directory| {
            PathBuf::from(directory)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
    }) && program.is_file()
    {
        return Some(ShellChoice {
            kind: ShellKind::PowerShell,
            program,
        });
    }
    // 5. cmd.exe 始终存在；COMSPEC 只是优先提供绝对路径。
    let program = std::env::var_os("COMSPEC")
        .map(PathBuf::from)
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("cmd.exe"));
    Some(ShellChoice {
        kind: ShellKind::Cmd,
        program,
    })
}

#[cfg(windows)]
fn is_bash_program(program: &Path) -> bool {
    program.file_name().is_some_and(|name| {
        matches!(
            name.to_string_lossy().to_ascii_lowercase().as_str(),
            "bash.exe" | "sh.exe" | "bash" | "sh"
        )
    })
}

#[cfg(windows)]
fn find_in_path_windows(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    for directory in std::env::split_paths(path) {
        for candidate in [
            directory.join(name),
            directory.join(format!("{name}.exe")),
            directory.join(format!("{name}.cmd")),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn executable(directory: &Path, name: &str) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("写入假 shell");
        let mut permissions = std::fs::metadata(&path).expect("读取权限").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("设置执行位");
        path
    }

    #[test]
    fn fish_user_shell_falls_back_to_bash_on_path() {
        let directory = tempfile::tempdir().expect("临时目录");
        let bash = executable(directory.path(), "bash");
        let choice = resolve(
            Some(OsStr::new("/usr/bin/fish")),
            Some(directory.path().as_os_str()),
            None,
        )
        .expect("探测到 bash");
        assert_eq!(choice.kind, ShellKind::Bash);
        assert_eq!(choice.program, bash);
    }

    #[test]
    fn zsh_user_shell_wins_when_it_exists() {
        let directory = tempfile::tempdir().expect("临时目录");
        let zsh = executable(directory.path(), "zsh");
        let bash = executable(directory.path(), "bash");
        let choice = resolve(
            Some(zsh.as_os_str()),
            Some(directory.path().as_os_str()),
            None,
        )
        .expect("探测到 zsh");
        assert_eq!(choice.kind, ShellKind::Zsh);
        assert_eq!(choice.program, zsh);
        assert_ne!(choice.program, bash);
    }

    #[test]
    fn nonexistent_user_shell_is_ignored() {
        let directory = tempfile::tempdir().expect("临时目录");
        let bash = executable(directory.path(), "bash");
        let choice = resolve(
            Some(OsStr::new("/missing/zsh")),
            Some(directory.path().as_os_str()),
            None,
        )
        .expect("探测到 bash");
        assert_eq!(choice.kind, ShellKind::Bash);
        assert_eq!(choice.program, bash);
    }

    #[test]
    fn bash_arguments_disable_profile_and_rc() {
        let choice = ShellChoice {
            kind: ShellKind::Bash,
            program: "bash".into(),
        };
        let (program, args) = command_line(&choice, "echo hi");
        assert_eq!(program, PathBuf::from("bash"));
        assert_eq!(
            args,
            vec![
                OsString::from("--noprofile"),
                OsString::from("--norc"),
                OsString::from("-c"),
                OsString::from("echo hi"),
            ]
        );
    }

    #[test]
    fn zsh_arguments_skip_rc() {
        let choice = ShellChoice {
            kind: ShellKind::Zsh,
            program: "zsh".into(),
        };
        let (_, args) = command_line(&choice, "echo hi");
        assert_eq!(
            args,
            vec![
                OsString::from("-f"),
                OsString::from("-c"),
                OsString::from("echo hi"),
            ]
        );
    }

    #[test]
    fn powershell_wraps_utf8_and_exit_code() {
        let choice = ShellChoice {
            kind: ShellKind::PowerShell,
            program: "pwsh".into(),
        };
        let (_, args) = command_line(&choice, "Write-Output hi");
        assert_eq!(args[0], OsString::from("-NoLogo"));
        assert_eq!(args[1], OsString::from("-NoProfile"));
        assert_eq!(args[2], OsString::from("-NonInteractive"));
        assert_eq!(args[3], OsString::from("-Command"));
        let script = args[4].to_string_lossy();
        assert!(script.contains("[Console]::OutputEncoding"));
        assert!(script.contains("$LASTEXITCODE"));
        assert!(script.contains("Write-Output hi"));
    }

    #[test]
    fn available_unix_dedups_symlinks_and_skips_non_shells() {
        let root = tempfile::tempdir().expect("临时目录");
        let usr_bin = root.path().join("usr_bin");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&usr_bin).unwrap();
        std::os::unix::fs::symlink(&usr_bin, &bin).unwrap();

        let bash = executable(&usr_bin, "bash");
        let zsh = executable(&usr_bin, "zsh");
        let fish = executable(&usr_bin, "fish");
        let _rbash = executable(&usr_bin, "rbash");
        let _git_shell = executable(&usr_bin, "git-shell");
        // /bin/sh 指向 bash 二进制，但 basename 不同，必须与 bash 分开保留。
        std::os::unix::fs::symlink(&bash, usr_bin.join("sh")).unwrap();

        let etc_shells = format!(
            "# comment\n{}\n{}\n{}\n{}\n{}\n{}\n",
            bin.join("bash").display(),
            usr_bin.join("bash").display(),
            bin.join("sh").display(),
            usr_bin.join("rbash").display(),
            usr_bin.join("git-shell").display(),
            usr_bin.join("zsh").display(),
        );
        let found = available_unix(
            Some(zsh.as_os_str()),
            Some(&etc_shells),
            Some(usr_bin.as_os_str()),
            &[],
        );
        let names: Vec<String> = found.iter().map(ShellChoice::display_name).collect();
        assert_eq!(
            names,
            vec!["zsh", "bash", "fish", "sh"],
            "默认 $SHELL 置顶，去重 usr-merge 链接，排除 rbash/git-shell，同时保留 sh 与 bash"
        );
        assert_eq!(found[0].program, zsh);
        assert_eq!(found[2].program, fish);
    }

    #[tokio::test]
    async fn probe_accepts_real_shell_and_rejects_non_shell_binaries() {
        let dir = tempfile::tempdir().expect("临时目录");
        // 可执行但非 shell：直接 exit 0 不输出探针 token，必须被拒。
        let fake_true = dir.path().join("fake-true");
        std::fs::write(&fake_true, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&fake_true).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_true, perms).unwrap();
        let result = probe(&fake_true.display().to_string()).await;
        assert!(!result.ok, "不执行命令的二进制不应通过探测");

        // 不可执行文件必须被拒。
        let non_exec = dir.path().join("plain-sh");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        let result = probe(&non_exec.display().to_string()).await;
        assert!(!result.ok, "缺少执行权限的文件不应通过探测");

        // 真实系统 shell 必须通过探测。
        let detected = detect().expect("测试环境必须有 shell");
        let ok = probe(&detected.program.display().to_string()).await;
        assert!(ok.ok, "真实 shell 应通过探测：{}", ok.message);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn powershell_arguments_use_no_profile_and_command() {
        let choice = ShellChoice {
            kind: ShellKind::PowerShell,
            program: "pwsh.exe".into(),
        };
        let (_, args) = command_line(&choice, "Get-Date");
        assert_eq!(args[0], OsString::from("-NoLogo"));
        assert_eq!(args[1], OsString::from("-NoProfile"));
        assert_eq!(args[2], OsString::from("-NonInteractive"));
        assert_eq!(args[3], OsString::from("-Command"));
    }

    #[test]
    fn cmd_arguments_keep_utf8_prefix() {
        let choice = ShellChoice {
            kind: ShellKind::Cmd,
            program: "cmd.exe".into(),
        };
        let (_, args) = command_line(&choice, "echo hi");
        assert_eq!(args[0], OsString::from("/D"));
        assert_eq!(args[1], OsString::from("/S"));
        assert_eq!(args[2], OsString::from("/C"));
        assert!(args[3].to_string_lossy().contains("chcp 65001"));
    }
}
