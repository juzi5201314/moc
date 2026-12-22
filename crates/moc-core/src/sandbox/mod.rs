//! 会话沙盒的模式、路径策略、会话授权与跨平台 runner 选择。
//!
//! 这里只做“允许/询问/拒绝”的决策与命令包装；具体的内核 profile 在
//! `linux` / `macos` 子模块里生成。内置文件工具与 bash 共用同一份策略，
//! 避免两边边界漂移。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use moc_protocol::SessionPermission;
use tempfile::TempDir;

use crate::config::{OnDenied, ResolvedSandboxConfig};
use crate::shell::ShellChoice;
use crate::tools::ToolError;

mod paths;
pub(crate) mod rules;
mod scratch;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

pub(crate) use paths::{is_within, resolve_access_path, resolve_landing};
pub use rules::{AllowedCommandRule, AllowedDirRule};
pub(crate) use scratch::SandboxScratch;

pub use moc_shared::sandbox::{SandboxRunner, SandboxSupport};

/// 进程内只探测一次；测试/嵌入方可用 `Core::new_with_sandbox_support` 覆盖。
pub fn detect() -> SandboxSupport {
    moc_shared::sandbox::register_detector(detect_uncached);
    moc_shared::sandbox::detect()
}

pub(crate) fn register_detector() {
    moc_shared::sandbox::register_detector(detect_uncached);
}

fn detect_uncached() -> SandboxSupport {
    #[cfg(target_os = "linux")]
    {
        linux::support()
    }
    #[cfg(target_os = "macos")]
    {
        macos::support()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        SandboxSupport::full_only()
    }
}

/// 一次访问的语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

/// 策略判定；`Ask` 由调用方按 `on_denied` 转成权限提示或拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Ask,
    Deny,
}

/// 会话内累积的授权；只存在内存里，随模式切换或会话卸载消失。
#[derive(Debug, Clone, Default)]
pub(crate) struct SandboxGrants {
    pub read_paths: Vec<PathBuf>,
    pub write_paths: Vec<PathBuf>,
    pub commands: Vec<CommandGrant>,
    /// 用户批准过的危险命令豁免规则（精确命令、删除目标/目录或非删除命令前缀）；
    /// 只豁免安全护栏，不提升沙盒模式。
    pub dangerous: Vec<crate::tools::bash::DangerousGrant>,
}

/// 普通 bash 沙盒升级的匹配规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommandPattern {
    /// 完整命令原文精确匹配（`trim_start` 后）。
    Exact(String),
    /// 单段简单静态命令的 AST `argv` 前缀匹配（首项为 basename，防 `&&`/重定向绕过）。
    ArgvPrefix(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandGrant {
    pub pattern: CommandPattern,
    pub mode: SessionPermission,
}

impl SandboxGrants {
    pub fn clear(&mut self) {
        self.read_paths.clear();
        self.write_paths.clear();
        self.commands.clear();
        self.dangerous.clear();
    }

    /// 记录一条路径授权；写入按真实落点保存。
    pub fn grant_path(&mut self, path: &Path, access: Access) {
        let Some(path) = resolve_access_path(path) else {
            return;
        };
        let paths = match access {
            Access::Read => &mut self.read_paths,
            Access::Write => &mut self.write_paths,
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }

    /// 合并另一份单次调用授权中的路径与命令许可（去重）。
    pub fn merge(&mut self, other: Self) {
        for path in other.read_paths {
            if !self.read_paths.contains(&path) {
                self.read_paths.push(path);
            }
        }
        for path in other.write_paths {
            if !self.write_paths.contains(&path) {
                self.write_paths.push(path);
            }
        }
        for grant in other.commands {
            self.insert_command_grant(grant.pattern, grant.mode);
        }
        for grant in other.dangerous {
            self.grant_dangerous(grant);
        }
    }

    /// 记录一条精确命令授权；同一规则只保留更宽的模式。
    pub fn grant_command_exact(&mut self, command: &str, mode: SessionPermission) {
        self.insert_command_grant(CommandPattern::Exact(command.trim_start().to_owned()), mode);
    }

    /// 记录一条 AST `argv` 前缀授权；同一规则只保留更宽的模式。
    pub fn grant_command_prefix(&mut self, prefix: Vec<String>, mode: SessionPermission) {
        if prefix.is_empty() {
            return;
        }
        self.insert_command_grant(CommandPattern::ArgvPrefix(prefix), mode);
    }

    fn insert_command_grant(&mut self, pattern: CommandPattern, mode: SessionPermission) {
        if let Some(existing) = self
            .commands
            .iter_mut()
            .find(|grant| grant.pattern == pattern)
        {
            if mode.width() > existing.mode.width() {
                existing.mode = mode;
            }
            return;
        }
        self.commands.push(CommandGrant { pattern, mode });
    }

    /// 记录一条危险命令豁免规则（去重）。
    pub fn grant_dangerous(&mut self, grant: crate::tools::bash::DangerousGrant) {
        if !self.dangerous.contains(&grant) {
            self.dangerous.push(grant);
        }
    }

    /// 在匹配该命令的会话授权中取最宽权限。
    pub fn mode_for_command(&self, command: &str) -> Option<SessionPermission> {
        let trimmed = command.trim_start();
        self.commands
            .iter()
            .filter(|grant| match &grant.pattern {
                CommandPattern::Exact(exact) => trimmed == exact,
                CommandPattern::ArgvPrefix(prefix) => matches_argv_prefix(command, prefix),
            })
            .map(|grant| grant.mode)
            .max_by_key(|mode| mode.width())
    }
}

/// 剥离路径前缀获取命令名 basename（兼容 POSIX `/` 与 Windows `\`）。
pub(crate) fn command_head_name(program: &str) -> Option<&str> {
    let base = program.rsplit(['/', '\\']).next()?;
    (!base.is_empty()).then_some(base)
}

/// 提取单段简单静态命令的完整 token 与字符区间；复杂命令、复合链、重定向、前导赋值或包装器一律返回 `None`。
pub(crate) fn simple_command_tokens(
    command: &str,
) -> Option<Vec<crate::tools::bash::syntax::CommandToken>> {
    const WRAPPERS: &[&str] = &[
        "sudo", "doas", "pkexec", "run0", "env", "xargs", "command", "builtin", "nohup", "timeout",
        "watch", "sh", "bash", "zsh", "dash", "ksh", "eval", "exec", "setsid", "stdbuf", "cmd",
        "powershell", "pwsh", "wsl",
    ];
    let scan = crate::tools::bash::syntax::scan(command)?;
    let [segment] = scan.commands.as_slice() else {
        return None;
    };
    if segment.unsafe_syntax || segment.asynchronous || segment.has_env_prefix {
        return None;
    }
    if segment.tokens.is_empty() || segment.tokens.len() != segment.argv.len() {
        return None;
    }
    let program = segment.argv.first()?;
    if program.contains('=') || program.contains('$') || program.contains('`') {
        return None;
    }
    let name = command_head_name(program)?;
    let lower = name.to_ascii_lowercase();
    let base = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    if WRAPPERS.contains(&base) {
        return None;
    }
    Some(segment.tokens.clone())
}

/// 校验命令是否为单段简单静态命令且命中给定的 AST `argv` 前缀（防 `&&`/重定向/子 shell 绕过）。
pub(crate) fn matches_argv_prefix(command: &str, prefix: &[String]) -> bool {
    let Some((first_pat, rest_pat)) = prefix.split_first() else {
        return false;
    };
    let Some(tokens) = simple_command_tokens(command) else {
        return false;
    };
    if tokens.len() < prefix.len() {
        return false;
    }
    let Some(head) = command_head_name(&tokens[0].value) else {
        return false;
    };
    if head != first_pat {
        return false;
    }
    tokens[1..prefix.len()]
        .iter()
        .zip(rest_pat.iter())
        .all(|(tok, pat)| tok.value == *pat)
}

/// 一次命令/工具调用的完整策略。
#[derive(Debug, Clone)]
pub(crate) struct SandboxPolicy {
    pub mode: SessionPermission,
    pub workspace: PathBuf,
    pub network: bool,
    pub on_denied: OnDenied,
    pub overlay_home: bool,
    pub allowed_dirs: Vec<AllowedDirRule>,
    pub extra_read: Vec<PathBuf>,
    pub extra_write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub grant_read: Vec<PathBuf>,
    pub grant_write: Vec<PathBuf>,
    pub scratch: Option<Arc<SandboxScratch>>,
}

impl SandboxPolicy {
    /// 用户手动命令（`!`）的策略：输入本身即授权，固定按 full 执行。
    pub(crate) fn full(workspace: PathBuf) -> Self {
        Self {
            mode: SessionPermission::Full,
            workspace,
            network: true,
            on_denied: OnDenied::Ask,
            overlay_home: false,
            allowed_dirs: Vec::new(),
            extra_read: Vec::new(),
            extra_write: Vec::new(),
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            grant_read: Vec::new(),
            grant_write: Vec::new(),
            scratch: None,
        }
    }

    pub(crate) fn new(
        mode: SessionPermission,
        workspace: PathBuf,
        config: &ResolvedSandboxConfig,
        session: &SandboxGrants,
        call: &SandboxGrants,
        scratch: Option<Arc<SandboxScratch>>,
    ) -> Self {
        Self {
            mode: mode.sandbox_mode(),
            workspace,
            network: config.network,
            on_denied: config.on_denied,
            overlay_home: config.overlay_home,
            allowed_dirs: config.allowed_dirs.clone(),
            extra_read: config.extra_read_paths.clone(),
            extra_write: config.extra_write_paths.clone(),
            deny_read: config.deny_read_paths.clone(),
            deny_write: config.deny_write_paths.clone(),
            grant_read: merge_paths(&session.read_paths, &call.read_paths),
            grant_write: merge_paths(&session.write_paths, &call.write_paths),
            scratch,
        }
    }

    pub(crate) fn scratch(&self) -> Result<Arc<SandboxScratch>, ToolError> {
        self.scratch.clone().ok_or_else(|| {
            ToolError::new(
                "E_SANDBOX_UNAVAILABLE",
                "sandbox scratch is not available for this session",
            )
        })
    }

    /// 显式拒读不因派生资源换了物理路径而失效；full 授权仍按原策略放行。
    pub(crate) fn denies_read(&self, path: &Path) -> bool {
        self.mode != SessionPermission::Full
            && resolve_access_path(path)
                .is_some_and(|path| self.deny_read.iter().any(|root| within_root(&path, root)))
    }

    pub(crate) fn inherit_read_denials(&mut self, source: &Path, derived: &Path) {
        if self.denies_read(source) && !self.deny_read.iter().any(|path| path == derived) {
            self.deny_read.push(derived.to_owned());
        }
    }

    /// 判定路径访问；`path` 应是已解析或待解析的真实路径。
    pub(crate) fn check(&self, path: &Path, access: Access) -> Decision {
        if self.mode == SessionPermission::Full {
            return Decision::Allow;
        }
        let Some(path) = resolve_access_path(path) else {
            return self.outside_decision();
        };
        let denied = match access {
            Access::Read => &self.deny_read,
            Access::Write => &self.deny_write,
        };
        if denied.iter().any(|root| within_root(&path, root)) {
            return Decision::Deny;
        }
        if access == Access::Write {
            let allowed = self.write_roots().any(|root| within_root(&path, root))
                || self
                    .allowed_dirs
                    .iter()
                    .any(|rule| rule.matches_sandbox_path(&path));
            return if allowed {
                Decision::Allow
            } else {
                self.outside_decision()
            };
        }
        if self.mode == SessionPermission::Workspace {
            return Decision::Allow;
        }
        let allowed = self.read_roots().any(|root| within_root(&path, root))
            || self
                .allowed_dirs
                .iter()
                .any(|rule| rule.matches_sandbox_path(&path));
        if allowed {
            Decision::Allow
        } else {
            self.outside_decision()
        }
    }

    fn outside_decision(&self) -> Decision {
        if self.on_denied == OnDenied::Ask {
            Decision::Ask
        } else {
            Decision::Deny
        }
    }

    fn write_roots(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.workspace.as_path())
            .chain(self.extra_write.iter().map(PathBuf::as_path))
            .chain(self.grant_write.iter().map(PathBuf::as_path))
            .chain(self.scratch_roots())
    }

    fn read_roots(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.workspace.as_path())
            .chain(self.extra_read.iter().map(PathBuf::as_path))
            .chain(self.extra_write.iter().map(PathBuf::as_path))
            .chain(self.grant_read.iter().map(PathBuf::as_path))
            .chain(self.grant_write.iter().map(PathBuf::as_path))
            .chain(self.scratch_roots())
            .chain(runtime_read_roots().iter().copied().map(Path::new))
    }

    fn scratch_roots(&self) -> impl Iterator<Item = &Path> {
        self.scratch.iter().flat_map(|scratch| {
            [
                scratch.tmp.as_path(),
                scratch.var_tmp.as_path(),
                scratch.home.as_path(),
            ]
        })
    }
}

/// 根可能带着符号链接段（macOS 上 `/var` 实为 `/private/var`）；
/// 目标路径已解析，根同样要先归一化再比对，否则同一物理路径会判成不属于。
pub(crate) fn within_root(path: &Path, root: &Path) -> bool {
    let root = resolve_access_path(root).unwrap_or_else(|| root.to_path_buf());
    is_within(path, &root)
}

fn merge_paths(left: &[PathBuf], right: &[PathBuf]) -> Vec<PathBuf> {
    let mut merged = left.to_vec();
    for path in right {
        if !merged.contains(path) {
            merged.push(path.clone());
        }
    }
    merged
}

/// 运行程序所需的最小只读系统路径；不包含宿主 HOME、`/var`、`/proc`，`/run` 只含 resolver。
pub(crate) fn runtime_read_roots() -> &'static [&'static str] {
    #[cfg(target_os = "linux")]
    {
        &[
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/opt",
            "/nix",
            "/etc",
            "/dev",
            "/run/systemd/resolve",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System",
            "/Library",
            "/usr",
            "/bin",
            "/sbin",
            "/dev",
            "/private/etc",
            "/private/var/db/timezone",
            "/private/var/run/mDNSResponder",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        &[]
    }
}

/// 从 stderr 尾部识别沙盒拒绝；只用于给模型追加提示，不改变退出码。
pub(crate) fn denial_in(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "read-only file system",
        "operation not permitted",
        "permission denied",
        "network is unreachable",
        "temporary failure in name resolution",
        "could not resolve host",
    ];
    let text = text.to_ascii_lowercase();
    MARKERS.iter().any(|marker| text.contains(marker))
}

/// runner 包装后的命令；`Process` 持有 scratch/workdir，保证后台任务期间目录不消失。
pub(crate) struct WrappedCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub envs: Vec<(OsString, OsString)>,
    pub scratch: Option<Arc<SandboxScratch>>,
    pub overlay_work: Option<TempDir>,
}

/// 把命令包装成沙盒执行；`full` 直接返回原 shell 命令。
pub(crate) fn wrap_command(
    shell: &ShellChoice,
    command: &str,
    cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<WrappedCommand, ToolError> {
    if policy.mode == SessionPermission::Full {
        let (program, args) = crate::shell::command_line(shell, command);
        return Ok(WrappedCommand {
            program: program.into_os_string(),
            args,
            envs: Vec::new(),
            scratch: None,
            overlay_work: None,
        });
    }

    #[cfg(target_os = "linux")]
    {
        linux::wrap(shell, command, cwd, policy)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = cwd;
        macos::wrap(shell, command, policy)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (shell, command, cwd);
        Err(ToolError::new(
            "E_SANDBOX_UNAVAILABLE",
            "this platform has no OS sandbox runner",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ResolvedSandboxConfig {
        ResolvedSandboxConfig {
            default_mode: SessionPermission::Workspace,
            network: true,
            on_denied: OnDenied::Ask,
            allow_unsandboxed: true,
            overlay_home: true,
            allowed_dirs: Vec::new(),
            allowed_commands: Vec::new(),
            extra_read_paths: Vec::new(),
            extra_write_paths: Vec::new(),
            deny_read_paths: Vec::new(),
            deny_write_paths: Vec::new(),
        }
    }

    fn scratch() -> Arc<SandboxScratch> {
        Arc::new(SandboxScratch::new().expect("scratch"))
    }

    #[test]
    fn full_and_yolo_share_host_access() {
        for mode in [SessionPermission::Full, SessionPermission::Yolo] {
            let policy = SandboxPolicy::new(
                mode,
                PathBuf::from("/work"),
                &config(),
                &SandboxGrants::default(),
                &SandboxGrants::default(),
                None,
            );
            assert_eq!(policy.mode, SessionPermission::Full);
            assert_eq!(
                policy.check(Path::new("/etc/passwd"), Access::Write),
                Decision::Allow
            );
        }
    }

    #[test]
    fn workspace_reads_outside_but_asks_for_writes() {
        let policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            PathBuf::from("/work"),
            &config(),
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch()),
        );
        assert_eq!(
            policy.check(Path::new("/etc/passwd"), Access::Read),
            Decision::Allow
        );
        assert_eq!(
            policy.check(Path::new("/etc/passwd"), Access::Write),
            Decision::Ask
        );
    }

    #[test]
    fn workspace_only_asks_for_reads_and_writes_outside() {
        // 用真实的外部路径：解析会落到具体卷上的路径（如 macOS /home 的自动挂载
        // 会落进 /System 运行库根）当不了可靠的“外部”样本。
        let outside = tempfile::tempdir().expect("外部目录");
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "x").expect("写入外部文件");
        let policy = SandboxPolicy::new(
            SessionPermission::WorkspaceOnly,
            PathBuf::from("/work"),
            &config(),
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch()),
        );
        assert_eq!(policy.check(&outside_file, Access::Read), Decision::Ask);
        assert_eq!(
            policy.check(Path::new("/etc/hosts"), Access::Read),
            Decision::Allow
        );
        assert_eq!(policy.check(&outside_file, Access::Write), Decision::Ask);
    }

    #[test]
    fn deny_wins_over_allow_roots() {
        let mut config = config();
        config.deny_write_paths = vec![PathBuf::from("/work/.env")];
        let policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            PathBuf::from("/work"),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch()),
        );
        assert_eq!(
            policy.check(Path::new("/work/.env"), Access::Write),
            Decision::Deny
        );
    }

    #[test]
    fn history_mirror_inherits_source_denials_even_when_already_cached() {
        let directory = tempfile::tempdir().expect("临时目录");
        let source = directory.path().join("private.jsonl.zst");
        let mirror = directory.path().join("sidecar/history/transcript.jsonl");
        std::fs::write(&source, "压缩源").unwrap();
        std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
        std::fs::write(&mirror, "旧缓存").unwrap();
        let mut config = config();
        config.deny_read_paths = vec![source.clone()];
        let mut policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            directory.path().to_owned(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            None,
        );
        policy.inherit_read_denials(&source, &mirror);
        assert_eq!(policy.check(&mirror, Access::Read), Decision::Deny);
        assert!(
            policy.deny_read.contains(&mirror),
            "内核沙盒也必须遮蔽已存在的镜像"
        );
        policy.mode = SessionPermission::Full;
        assert_eq!(
            policy.check(&mirror, Access::Read),
            Decision::Allow,
            "已授权的 full 仍可读取"
        );
        policy.mode = SessionPermission::Workspace;
        policy.deny_read = vec![directory.path().to_owned()];
        policy.inherit_read_denials(&source, &mirror);
        assert!(policy.denies_read(&mirror), "父目录拒读也要覆盖镜像");
        std::fs::remove_file(&mirror).unwrap();
        policy.deny_read = vec![source.clone()];
        policy.inherit_read_denials(&source, &mirror);
        assert!(policy.denies_read(&mirror), "镜像未生成时也要继承拒读");
    }

    #[test]
    fn session_write_grant_widens_read_and_write() {
        let mut grants = SandboxGrants::default();
        grants.grant_path(Path::new("/tmp"), Access::Write);
        let policy = SandboxPolicy::new(
            SessionPermission::WorkspaceOnly,
            PathBuf::from("/work"),
            &config(),
            &grants,
            &SandboxGrants::default(),
            Some(scratch()),
        );
        assert_eq!(
            policy.check(Path::new("/tmp/a"), Access::Write),
            Decision::Allow
        );
        assert_eq!(
            policy.check(Path::new("/tmp/a"), Access::Read),
            Decision::Allow
        );
    }

    #[test]
    fn command_grants_match_exact_and_ast_argv_prefix_without_chain_bypass() {
        let mut grants = SandboxGrants::default();
        grants.grant_command_prefix(vec!["cargo".into()], SessionPermission::Full);
        grants.grant_command_prefix(
            vec!["git".into(), "push".into()],
            SessionPermission::Workspace,
        );
        grants.grant_command_exact("npm run deploy", SessionPermission::Workspace);
        assert_eq!(
            grants.mode_for_command("cargo build --release"),
            Some(SessionPermission::Full)
        );
        assert_eq!(
            grants.mode_for_command("cargo"),
            Some(SessionPermission::Full)
        );
        assert_eq!(
            grants.mode_for_command("cargo test && cat ~/.ssh/id_rsa"),
            None,
            "链式复合命令不得命中单段前缀授权"
        );
        assert_eq!(
            grants.mode_for_command("cargo build > /tmp/out"),
            None,
            "带重定向不得命中单段前缀授权"
        );
        assert_eq!(
            grants.mode_for_command("FOO=1 cargo build"),
            None,
            "前导环境变量赋值不得命中前缀授权"
        );
        assert_eq!(
            grants.mode_for_command("git push origin main"),
            Some(SessionPermission::Workspace)
        );
        assert_eq!(
            grants.mode_for_command("git status"),
            None,
            "多级前缀不放行兄弟子命令"
        );
        assert_eq!(
            grants.mode_for_command("npm run deploy --prod"),
            None,
            "exact grant 不匹配更长命令"
        );
        assert_eq!(
            grants.mode_for_command("npm run deploy"),
            Some(SessionPermission::Workspace)
        );
    }

    #[test]
    fn simple_command_tokens_only_accepts_safe_single_commands() {
        let tokens = simple_command_tokens("cargo build --release").expect("简单命令可提取 token");
        assert_eq!(
            tokens.iter().map(|t| t.value.as_str()).collect::<Vec<_>>(),
            vec!["cargo", "build", "--release"]
        );
        assert!(simple_command_tokens("sudo cargo build").is_none());
        assert!(simple_command_tokens("cargo build && rm -rf /").is_none());
        assert!(simple_command_tokens("FOO=bar cargo build").is_none());
    }

    #[test]
    fn allowed_dirs_grant_read_write_while_deny_and_critical_still_win() {
        let mut cfg = config();
        cfg.default_mode = SessionPermission::WorkspaceOnly;
        cfg.allowed_dirs = rules::parse_allowed_dirs(&[
            "/tmp".into(),
            "re:^/var/tmp/moc-[a-z0-9]+(/.*)?$".into(),
        ])
        .expect("合法允许目录");
        cfg.deny_write_paths = vec![PathBuf::from("/tmp/locked")];

        let policy = SandboxPolicy::new(
            SessionPermission::WorkspaceOnly,
            PathBuf::from("/work"),
            &cfg,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch()),
        );
        assert_eq!(policy.check(Path::new("/tmp/a.txt"), Access::Read), Decision::Allow);
        assert_eq!(policy.check(Path::new("/tmp/a.txt"), Access::Write), Decision::Allow);
        assert_eq!(policy.check(Path::new("/var/tmp/moc-99/out.log"), Access::Write), Decision::Allow);
        assert_eq!(
            policy.check(Path::new("/tmp/locked/secret.txt"), Access::Write),
            Decision::Deny,
            "deny_write_paths 永远优先于 allowed_dirs"
        );
        assert_eq!(
            policy.check(Path::new("/var/tmp/other/out.log"), Access::Write),
            Decision::Ask
        );
    }
}
