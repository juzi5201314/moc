//! 失败时只拿程序输出核对首轮启动前已经独立确定的目标，不用日志选目录。
use super::{BashArgs, BashLifecycle, ProcessExit, ToolCtx, ToolError, ToolOutcome, directory};
use crate::config::OnDenied;
use crate::sandbox::denial::{Operation, Reason};
use crate::sandbox::{Decision, Directory, SandboxPolicy, ShellGrant};
use crate::shell::{ShellChoice, ShellKind};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) enum Attempt {
    #[default]
    First,
    Replay,
    Approved(Arc<Snapshot>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub command: String,
    pub shell: ShellChoice,
    pub cwd: Directory,
    pub operation: Operation,
    operand: String,
    pub target: PathBuf,
    pub grant: ShellGrant,
    version: String,
}

/// 仅在本次前台进程退出时生成，区别于未核实的 `Diagnostic`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failure {
    pub snapshot: Arc<Snapshot>,
    pub code: i32,
    pub reason: Reason,
    pub decision: Decision,
}

fn static_operand(command: &str) -> Option<(Operation, String)> {
    if command.len() > 4096
        || command.contains(char::is_control)
        || !matches!(
            command.split_ascii_whitespace().next(),
            Some("mkdir" | "stat" | "ls")
        )
    {
        return None;
    }
    let tokens = moc_bash_guard::rules::simple_command_tokens(command)?;
    let (last, prefix) = tokens.split_last()?;
    let mut words = prefix.iter().map(|t| t.value.as_str());
    let head = words.next()?;
    let op = match head {
        "mkdir" if words.next() == Some("-p") => Operation::Mkdir,
        "stat" => Operation::Stat,
        "ls" => Operation::List,
        _ => return None,
    };
    let operand = &last.value;
    match words.next() {
        Some("--") if words.next().is_none() => (),
        None if !operand.starts_with('-') => (),
        _ => return None,
    }
    // AST 可能归一化引号和命令分隔符；原文也必须是同一静态语法的严格子集。
    let mut rest = command.trim_matches(' ');
    for token in prefix {
        rest = rest
            .strip_prefix(&token.value)?
            .strip_prefix(' ')?
            .trim_start_matches(' ');
    }
    let quoted = |q: char| rest.strip_prefix(q).and_then(|s| s.strip_suffix(q)) == Some(operand);
    if operand.is_empty()
        || operand == "-"
        || operand.trim() != operand
        || operand.contains("//")
        || operand.ends_with("/.")
        || !operand
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '/' | '_' | '-' | ' '))
        || !(rest == operand || quoted('\'') || quoted('"'))
    {
        return None;
    }
    Some((op, operand.clone()))
}

/// 拒绝自定义 Shell、PATH 覆盖与导出的同名函数；程序名本身不证明可执行文件身份。
#[cfg(unix)]
fn known_program(shell: &ShellChoice, command: &str) -> bool {
    let name = match shell.kind {
        ShellKind::Bash => "bash",
        ShellKind::Zsh => "zsh",
        ShellKind::Sh => "sh",
        _ => return false,
    };
    // 部分系统把 /usr/sbin 与 /bin 都链接到 /usr/bin。只认可系统搜索目录下
    // 同名入口的真实落点，不接受项目目录中同名的程序或链接。
    let system = |path: &Path, name: &str| {
        path.file_name().is_some_and(|file| file == name)
            && path.parent().is_some_and(|dir| {
                ["/bin", "/usr/bin", "/sbin", "/usr/sbin"]
                    .iter()
                    .any(|base| dir == Path::new(base))
            })
            && path
                .canonicalize()
                .is_ok_and(|p| p.starts_with("/bin") || p.starts_with("/usr/bin"))
    };
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).all(|p| p.is_absolute())
        && system(&shell.program, name)
        && std::env::var_os(format!("BASH_FUNC_{command}%%")).is_none()
        && crate::shell::find_in_path(command, Some(&path))
            .is_some_and(|path| system(&path, command))
}

#[cfg(not(unix))]
fn known_program(_: &ShellChoice, _: &str) -> bool {
    false
}

/// 只折叠开头的 `..`，不能跳过可能是链接、尚不存在或会被 mkdir 创建的组件。
fn literal_path(base: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = base.to_owned();
    let mut leading = true;
    for component in path.components() {
        match component {
            Component::RootDir => {
                out = PathBuf::from("/");
                leading = false;
            }
            Component::CurDir => (),
            Component::ParentDir if leading && out.pop() => (),
            Component::Normal(part) => {
                leading = false;
                out.push(part);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn mapped(policy: &SandboxPolicy, path: &Path) -> bool {
    if let Some(scratch) = &policy.scratch
        && [&scratch.home, &scratch.tmp, &scratch.var_tmp]
            .iter()
            .any(|p| path.starts_with(p))
    {
        return true;
    }
    if cfg!(target_os = "linux")
        && (path.starts_with("/var/tmp") || (policy.host.tmp.is_none() && path.starts_with("/tmp")))
    {
        return true;
    }
    policy.overlay_home
        && policy.mode == moc_protocol::SessionPermission::Workspace
        && std::env::var_os("HOME")
            .and_then(|p| PathBuf::from(p).canonicalize().ok())
            .is_some_and(|home| path.starts_with(home))
}

impl Snapshot {
    fn capture(
        ctx: &ToolCtx,
        args: &BashArgs,
        cwd: &Path,
        shell: &ShellChoice,
        policy: &SandboxPolicy,
    ) -> Option<Self> {
        if matches!(ctx.bash_attempt, Attempt::Replay)
            || ctx.resume_wait.is_some()
            || !ctx.user_initiated
            || ctx.subagent
            || ctx.nested
            || ctx.read_only()
            || ctx.boost_foreground()
            || ctx.catalog.evidence_reviewer()
            || ctx.catalog.review_revision()
            || ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX)
            || ctx.permission.is_unsandboxed()
            || policy.on_denied != OnDenied::Ask
            || args.asynchronous
            || args.pty == Some(true)
            || matches!(args.lifecycle, Some(BashLifecycle::Persistent))
            || args.env.is_some()
            || args.stdin.is_some()
            || args.sandbox_permissions.is_some()
            || args.additional_directory.is_some()
            || args.additional_directories.is_some()
            || args.justification.is_some()
        {
            return None;
        }
        let (operation, operand) = static_operand(&args.command)?;
        if !known_program(shell, operation.program())
            || literal_path(&ctx.cwd, Path::new(args.cwd.as_deref().unwrap_or(".")))? != cwd
            || cwd.to_str()?.contains(char::is_control)
            || mapped(policy, cwd)
        {
            return None;
        }
        let cwd = Directory::capture(cwd)?;
        if cwd.resolved != cwd.path {
            return None;
        }
        let target = literal_path(&cwd.resolved, Path::new(&operand))?;
        let directory = match operation {
            Operation::Mkdir => {
                if std::fs::symlink_metadata(&target).err()?.kind() != std::io::ErrorKind::NotFound
                {
                    return None;
                }
                target.parent()?
            }
            Operation::Stat | Operation::List => target.as_path(),
        };
        let grant = directory::safe_grant(directory, operation.access()).ok()?;
        if grant.directory.resolved != directory
            || mapped(policy, directory)
            || mapped(policy, &target)
        {
            return None;
        }
        Some(Self {
            command: args.command.clone(),
            shell: shell.clone(),
            cwd,
            operation,
            operand,
            target,
            grant,
            version: ctx.launch_policy()?.version(),
        })
    }

    fn decisions(&self, policy: &SandboxPolicy) -> (Decision, Decision) {
        let check = |path| policy.path_decision(path, self.grant.access, true);
        (check(&self.target), check(&self.grant.directory.resolved))
    }

    pub(crate) fn revalidate(
        &self,
        ctx: &ToolCtx,
        args: &serde_json::Value,
    ) -> Result<(), &'static str> {
        if ctx.cancel.is_cancelled() {
            return Err("Cancelled; command not rerun.");
        }
        if ctx.permission_epoch.changed.is_cancelled() {
            return Err("Permissions changed; command not rerun.");
        }
        if !ctx.launch_policy().is_some_and(|policy| {
            policy.version() == self.version && policy.validate(ctx.permission).is_ok()
        }) {
            return Err("Sandbox launch policy changed; command not rerun.");
        }
        if args["command"].as_str() != Some(self.command.as_str())
            || ctx.command_shell().as_ref().ok() != Some(&self.shell)
            || !known_program(&self.shell, self.operation.program())
        {
            return Err("Command or shell changed; command not rerun.");
        }
        if !self.cwd.active()
            || super::resolve_cwd(&ctx.cwd, args["cwd"].as_str())
                .as_ref()
                .ok()
                != Some(&self.cwd.resolved)
        {
            return Err("Working directory changed; command not rerun.");
        }
        if !self.grant.directory.active()
            || (self.operation == Operation::Mkdir
                && !std::fs::symlink_metadata(&self.target)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
        {
            return Err("Target or directory identity changed; command not rerun.");
        }
        if self.decisions(&ctx.sandbox_policy()) != (Decision::Ask, Decision::Ask) {
            return Err("Directory policy changed; command not rerun.");
        }
        Ok(())
    }
}

pub(super) fn before_launch(
    ctx: &ToolCtx,
    args: &BashArgs,
    cwd: &Path,
    shell: &ShellChoice,
    policy: &SandboxPolicy,
) -> Result<Option<(Snapshot, Decision)>, ToolError> {
    let snapshot = Snapshot::capture(ctx, args, cwd, shell, policy);
    if let Attempt::Approved(expected) = &ctx.bash_attempt {
        if snapshot.as_ref() != Some(expected)
            || !policy.shell.contains(&expected.grant)
            || expected.decisions(policy) != (Decision::Allow, Decision::Allow)
        {
            return Err(ToolError::permission_changed());
        }
        return Ok(None);
    }
    Ok(snapshot.map(|snapshot| {
        let decision = match snapshot.decisions(policy) {
            (Decision::Deny, _) | (_, Decision::Deny) => Decision::Deny,
            (Decision::Ask, Decision::Ask) => Decision::Ask,
            _ => Decision::Allow,
        };
        (snapshot, decision)
    }))
}

pub(super) fn foreground_exit(
    ctx: &ToolCtx,
    snapshot: Option<(Snapshot, Decision)>,
    path: PathBuf,
    mut exit: ProcessExit,
    timeout: u64,
) -> ToolOutcome {
    let failure = snapshot.and_then(|(snapshot, decision)| {
        let diagnostic = exit.denial.as_ref()?;
        let code = exit.code()?;
        if exit.killed
            || !matches!(code, 1 | 2)
            || !diagnostic.matches(snapshot.operation, &snapshot.operand)
        {
            return None;
        }
        Some(Box::new(Failure {
            code,
            reason: diagnostic.reason()?,
            decision,
            snapshot: Arc::new(snapshot),
        }))
    });
    // 核验过的失败由调度器在审批结算后给出最终提示，不能先建议再申请。
    if failure.is_some()
        || (matches!(ctx.bash_attempt, Attempt::Approved(_))
            && exit.denial.as_ref().is_some_and(|d| {
                matches!(
                    d.kind,
                    crate::sandbox::Denial::Path | crate::sandbox::Denial::Unknown
                )
            }))
    {
        exit.denial = None;
    }
    let mut outcome = super::exit_outcome(
        path,
        exit,
        timeout,
        ctx.permission,
        ctx.config.sandbox.on_denied,
        ctx.config.sandbox.allow_unsandboxed,
        ctx.read_only_sandbox(),
    );
    outcome.bash_failure = failure;
    outcome
}

#[cfg(all(test, unix))]
pub(crate) fn test_exit(
    ctx: &ToolCtx,
    args: serde_json::Value,
    n: usize,
    code: i32,
    tail: &str,
) -> Result<ToolOutcome, ToolError> {
    use std::os::unix::process::ExitStatusExt;
    let args: BashArgs = serde_json::from_value(args).unwrap();
    let cwd = super::resolve_cwd(&ctx.cwd, args.cwd.as_deref())?;
    let snapshot = before_launch(
        ctx,
        &args,
        &cwd,
        &ctx.command_shell()?,
        &ctx.sandbox_policy(),
    )?;
    let path = ctx.paths.jobs().join(format!("test-{n}.log"));
    std::fs::create_dir_all(ctx.paths.jobs()).unwrap();
    std::fs::write(&path, tail).unwrap();
    let exit = ProcessExit::pipe(
        std::process::ExitStatus::from_raw(code << 8),
        false,
        tail,
        true,
        false,
    );
    Ok(foreground_exit(ctx, snapshot, path, exit, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn static_commands_require_one_literal_directory_operand() {
        for command in [
            "mkdir -p ../sdk/cache",
            "mkdir -p -- ../sdk/cache",
            "stat '../sdk folder'",
            "ls -- ../sdk",
        ] {
            assert!(static_operand(command).is_some(), "{command}");
        }
        for command in [
            "mkdir ../sdk",
            "mkdir -pv ../sdk",
            "/tmp/ls ../sdk",
            "ls -la ../sdk",
            "ls x y",
            "ls $HOME",
            "ls '../sdk' > x",
            "ls ../sdk;",
            "command ls ../sdk",
            "echo 'Permission denied'",
            "stat $(pwd)",
            "ls ../*",
            "ls . && stat .",
            "ls . # comment",
            "stat . &",
            "ls ../{a,b}",
            "stat ~/sdk",
            "env ls ../sdk",
        ] {
            assert!(static_operand(command).is_none(), "{command}");
        }
    }
}
