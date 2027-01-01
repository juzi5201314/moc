//! 会话沙盒的模式、路径策略、会话授权与跨平台 runner 选择。
//!
//! 这里只做“允许/询问/拒绝”的决策与命令包装；具体的内核 profile 在
//! 各平台子模块里生成。内置文件工具与 bash 共用同一份策略，
//! 避免两边边界漂移。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use moc_protocol::SessionPermission;
use tempfile::TempDir;

use crate::config::{OnDenied, ResolvedSandboxConfig};
use crate::shell::ShellChoice;
use crate::tools::ToolError;

pub(crate) mod denial;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod diagnostics;
pub(crate) use denial::Denial;
mod host;
mod paths;
pub(crate) use host::HostPaths;
pub(crate) use paths::{Directory, ShellGrant, Source};
mod options;
pub(crate) mod rules;
mod scratch;
#[cfg(any(windows, test))]
mod shell_probe;
pub(crate) use options::option;

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
pub use linux::{dispatch_launcher, register_launcher, restrict_worker};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows))]
pub(crate) mod native;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(any(target_os = "macos", windows))]
pub use native::{dispatch_launcher, register_launcher};

#[cfg(any(target_os = "macos", windows))]
pub fn worker_ready() -> std::io::Result<()> {
    use std::io::Write;
    let mut output = std::io::stdout().lock();
    output.write_all(&native::worker::READY)?;
    output.flush()
}

pub(crate) use moc_bash_guard::rules::{
    command_head_name, matches_argv_prefix, simple_command_tokens,
};
pub(crate) use moc_bash_guard::sandbox_paths::{
    is_within, resolve_access_path, resolve_landing, within_root,
};
pub use rules::{AllowedCommandRule, AllowedDirRule};
pub(crate) use scratch::SandboxScratch;

pub use moc_shared::sandbox::{SandboxRunner, SandboxSupport, ShellNetwork};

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
    #[cfg(any(target_os = "macos", windows))]
    {
        native::support()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let mut support = SandboxSupport::full_only();
        support.failures.push((
            "backend".into(),
            format!("no workspace backend for {}", std::env::consts::OS),
        ));
        support
    }
}

/// 一次访问的语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[cfg_attr(windows, derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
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
    pub shell: Vec<ShellGrant>,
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
    pub(crate) fn grant_shell(&mut self, grant: ShellGrant) {
        self.shell.retain(|old| {
            old.directory.path != grant.directory.path || old.directory == grant.directory
        });
        if !self.shell.contains(&grant) {
            self.shell.push(grant);
        }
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
        for grant in other.shell {
            self.grant_shell(grant);
        }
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
            if mode.covers(existing.mode) {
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
            .reduce(|a, b| if b.covers(a) { b } else { a })
    }
}

/// 一次命令/工具调用的完整策略。
#[derive(Debug, Clone)]
pub(crate) struct SandboxPolicy {
    pub mode: SessionPermission,
    /// 只收紧宿主写权限，不改变模式提供的读取和网络范围。
    pub read_only: bool,
    /// 只读 Shell 可复用的既有 Cargo 构建目录，启动时复核目录身份。
    pub read_only_target: Option<Directory>,
    pub launch_policy: Option<Arc<crate::service::permissions::LaunchPolicy>>,
    pub landlock: moc_shared::sandbox::LandlockProfile,
    /// 只绑定模型的 Bash；手动命令由用户直接授权，不参加会话权限切换。
    pub launch_epoch: Option<Arc<crate::session::PermissionEpoch>>,
    pub cancel: Option<tokio_util::sync::CancellationToken>,
    pub workspace: PathBuf,
    pub network: ShellNetwork,
    pub on_denied: OnDenied,
    pub overlay_home: bool,
    pub host: Arc<HostPaths>,
    pub remembered: Vec<Directory>,
    pub shell: Vec<ShellGrant>,
    pub allowed_dirs: Vec<AllowedDirRule>,
    pub extra_read: Vec<PathBuf>,
    pub extra_write: Vec<PathBuf>,
    /// 受管/链接工作树自动放行的外部可写挂载（主仓库 `.git`、外部共享缓存目录）。
    pub worktree_write: Vec<PathBuf>,
    pub turbo: bool,
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub grant_read: Vec<PathBuf>,
    pub grant_write: Vec<PathBuf>,
    pub scratch: Option<Arc<SandboxScratch>>,
}

pub(crate) struct LaunchGuard<'a> {
    _config: Option<parking_lot::RwLockReadGuard<'a, u64>>,
    _permission: Option<parking_lot::RwLockReadGuard<'a, ()>>,
}

impl SandboxPolicy {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
    }

    pub(crate) fn begin_launch(&self) -> Result<LaunchGuard<'_>, ToolError> {
        let config = self
            .launch_policy
            .as_ref()
            .map(|policy| policy.begin(self.mode))
            .transpose()?;
        let permission = self
            .launch_epoch
            .as_ref()
            .map(|epoch| {
                epoch
                    .begin_launch()
                    .ok_or_else(ToolError::permission_changed)
            })
            .transpose()?;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if (self.read_only || !cfg!(target_os = "linux"))
            && self
                .scratch
                .as_ref()
                .is_some_and(|scratch| !scratch.active())
        {
            return Err(ToolError::permission_changed());
        }
        if self.cancelled()
            || self
                .read_only_target
                .as_ref()
                .is_some_and(|dir| !dir.active())
            || self.shell.iter().any(|grant| !grant.directory.active())
            || self.remembered.iter().any(|dir| !dir.active())
        {
            return Err(ToolError::permission_changed());
        }
        Ok(LaunchGuard {
            _config: config,
            _permission: permission,
        })
    }

    /// 用户手动命令（`!`）的策略：输入本身即授权，固定按 full 执行。
    pub(crate) fn full(workspace: PathBuf) -> Self {
        Self {
            launch_policy: None,
            landlock: Default::default(),
            mode: SessionPermission::Full,
            read_only: false,
            read_only_target: None,
            launch_epoch: None,
            cancel: None,
            workspace,
            network: ShellNetwork::Open,
            on_denied: OnDenied::Ask,
            overlay_home: false,
            host: Default::default(),
            remembered: Vec::new(),
            shell: Vec::new(),
            allowed_dirs: Vec::new(),
            extra_read: Vec::new(),
            extra_write: Vec::new(),
            worktree_write: Vec::new(),
            turbo: false,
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
            launch_policy: None,
            landlock: Default::default(),
            mode: mode.sandbox_mode(),
            read_only: false,
            read_only_target: None,
            launch_epoch: None,
            cancel: None,
            workspace: resolve_access_path(&workspace).unwrap_or(workspace),
            network: config.shell_network(),
            on_denied: config.on_denied,
            overlay_home: config.overlay_home,
            host: config.host.clone(),
            remembered: config
                .allowed_read_dirs
                .iter()
                .filter(|dir| dir.active())
                .cloned()
                .collect(),
            shell: session
                .shell
                .iter()
                .chain(&call.shell)
                .filter(|g| g.directory.active())
                .cloned()
                .collect(),
            allowed_dirs: config.allowed_dirs.clone(),
            extra_read: config.extra_read_paths.clone(),
            extra_write: config.extra_write_paths.clone(),
            worktree_write: Vec::new(),
            turbo: false,
            deny_read: config.deny_read_paths.clone(),
            deny_write: config.deny_write_paths.clone(),
            grant_read: merge_paths(&session.read_paths, &call.read_paths),
            grant_write: merge_paths(&session.write_paths, &call.write_paths),
            scratch,
        }
    }

    /// 自动追加 linked worktree 所需的外部可写挂载（主仓库 `.git` 与共享编译缓存目录）。
    pub(crate) fn add_worktree_write(&mut self, path: PathBuf) {
        if !self.worktree_write.contains(&path) {
            self.worktree_write.push(path);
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

    fn outside_decision(&self, access: Access) -> Decision {
        if self.on_denied == OnDenied::Ask && !(self.read_only && access == Access::Write) {
            Decision::Ask
        } else {
            Decision::Deny
        }
    }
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

/// runner 包装后的命令；`Process` 持有 scratch/workdir，保证后台任务期间目录不消失。
pub(crate) struct WrappedCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// 仅 Linux 工作区将 Shell 参数与挂载选项分开，二者绝不拼接后再解析。
    #[cfg(target_os = "linux")]
    pub target: Vec<OsString>,
    #[cfg(target_os = "linux")]
    tree: linux::Tree,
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
            #[cfg(target_os = "linux")]
            target: Vec::new(),
            #[cfg(target_os = "linux")]
            tree: Default::default(),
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
        macos::wrap(shell, command, cwd, policy)
    }
    #[cfg(windows)]
    {
        windows::wrap(shell, command, cwd, policy)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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

    pub(super) fn config() -> ResolvedSandboxConfig {
        ResolvedSandboxConfig {
            default_mode: SessionPermission::Workspace,
            network: true,
            external_network: true,
            on_denied: OnDenied::Ask,
            allow_unsandboxed: true,
            overlay_home: true,
            host: Default::default(),
            allowed_read_dirs: Vec::new(),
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
    fn read_only_agent_caps_workspace_and_overlapping_grants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        let git = root.join(".git");
        let secret = work.join("secret");
        for path in [&work, &git, &secret] {
            std::fs::create_dir(path).unwrap();
        }
        let mut cfg = config();
        cfg.deny_read_paths.push(secret.clone());
        cfg.extra_write_paths.push(root.clone());
        let mut grants = SandboxGrants::default();
        grants.grant_path(&root, Access::Write);
        grants.grant_shell(ShellGrant {
            directory: Directory::capture(&root).unwrap(),
            access: Access::Write,
        });
        let mut policy = SandboxPolicy::new(
            SessionPermission::WorkspaceOnly,
            work.clone(),
            &cfg,
            &grants,
            &Default::default(),
            Some(scratch()),
        );
        policy.add_worktree_write(git.clone());
        assert_eq!(policy.check(&work, Access::Write), Decision::Allow);
        policy.read_only = true;
        for shell in [true, false] {
            assert!(
                policy
                    .roots(shell)
                    .iter()
                    .all(|root| root.access == Access::Read)
            );
            for path in [&work, &git, &root] {
                assert_eq!(
                    policy.path_decision(path, Access::Read, shell),
                    Decision::Allow
                );
                assert_eq!(
                    policy.path_decision(path, Access::Write, shell),
                    Decision::Deny
                );
            }
            assert_eq!(
                policy.path_decision(&secret, Access::Read, shell),
                Decision::Deny
            );
        }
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
        cfg.allowed_dirs =
            rules::parse_allowed_dirs(&["/tmp".into(), "re:^/var/tmp/moc-[a-z0-9]+(/.*)?$".into()])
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
        assert_eq!(
            policy.check(Path::new("/tmp/a.txt"), Access::Read),
            Decision::Allow
        );
        assert_eq!(
            policy.check(Path::new("/tmp/a.txt"), Access::Write),
            Decision::Allow
        );
        assert_eq!(
            policy.check(Path::new("/var/tmp/moc-99/out.log"), Access::Write),
            Decision::Allow
        );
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

    #[test]
    fn worktree_mounts_and_ancestor_deny_punch_through() {
        let dir = tempfile::tempdir().expect("临时目录");
        let moc_home = dir.path().join(".moc");
        let wt_dir = moc_home.join("worktrees/repo/wt_1");
        let pool_dir = moc_home.join("worktrees/_shared_cargo/repo");
        let main_repo = dir.path().join("main-repo");
        let main_git = main_repo.join(".git");
        let main_target = main_repo.join("target");
        for p in [&wt_dir, &pool_dir, &main_git, &main_target] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(moc_home.join("config.toml"), "secret").unwrap();
        std::fs::write(wt_dir.join("lib.rs"), "pub fn f() {}").unwrap();
        std::fs::write(wt_dir.join(".env"), "KEY=1").unwrap();
        std::fs::write(main_repo.join("main.rs"), "fn main() {}").unwrap();

        let mut cfg = config();
        cfg.default_mode = SessionPermission::WorkspaceOnly;
        cfg.deny_read_paths = vec![moc_home.clone(), wt_dir.join(".env")];
        cfg.deny_write_paths = vec![moc_home.clone()];

        let mut policy = SandboxPolicy::new(
            SessionPermission::WorkspaceOnly,
            wt_dir.clone(),
            &cfg,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch()),
        );
        policy.add_worktree_write(main_git.clone());
        policy.add_worktree_write(main_target.clone());
        policy.add_worktree_write(pool_dir.clone());

        // 工作区内部与嵌套的 shared_cargo 穿透 ~/.moc 祖先拒绝
        assert_eq!(
            policy.check(&wt_dir.join("lib.rs"), Access::Read),
            Decision::Allow
        );
        assert_eq!(
            policy.check(&wt_dir.join("lib.rs"), Access::Write),
            Decision::Allow
        );
        assert_eq!(
            policy.check(&pool_dir.join("debug"), Access::Write),
            Decision::Allow
        );
        // ~/.moc 下兄弟文件仍被拒绝
        assert_eq!(
            policy.check(&moc_home.join("config.toml"), Access::Read),
            Decision::Deny
        );
        assert_eq!(
            policy.check(&moc_home.join("config.toml"), Access::Write),
            Decision::Deny
        );
        // 工作区内部的显式拒读仍生效
        assert_eq!(
            policy.check(&wt_dir.join(".env"), Access::Read),
            Decision::Deny
        );
        // 主仓库 .git 与 target 可读写，但主仓库源码目录保持隔离
        assert_eq!(
            policy.check(&main_git.join("HEAD"), Access::Write),
            Decision::Allow
        );
        assert_eq!(
            policy.check(&main_target.join("debug"), Access::Write),
            Decision::Allow
        );
        assert_eq!(
            policy.check(&main_repo.join("main.rs"), Access::Write),
            Decision::Ask
        );
        assert_eq!(
            policy.check(&main_repo.join("main.rs"), Access::Read),
            Decision::Ask
        );
    }
}
