//! Linux 命名空间与文件写保护。
mod handshake;
mod launch;
mod mounts;
mod probe;
mod rules;

pub(crate) use launch::Launch;
pub use launch::register_launcher;
pub(crate) use probe::support;

/// 系统包装器只从宿主绝对搜索路径中解析；不使用项目目录或工具提交的环境。
pub(crate) fn host_program(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    let search =
        std::env::join_paths(std::env::split_paths(&path).filter(|p| p.is_absolute())).ok()?;
    if search.is_empty() {
        return None;
    }
    crate::shell::find_in_path(name, Some(&search))?
        .canonicalize()
        .ok()
}

pub(crate) fn probe_program(command: std::process::Command) -> Result<Vec<u8>, String> {
    probe::output(command, None)
}

#[cfg(test)]
pub(crate) fn kernel_test_support() -> Option<SandboxSupport> {
    std::env::var_os("MOC_TEST_BIN")?;
    Some(super::detect())
}

pub fn dispatch_launcher() -> anyhow::Result<Option<i32>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(handshake::ENTRY)) {
        return Ok(None);
    }
    let fd = args
        .next()
        .and_then(|v| v.to_str()?.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("缺少启动控制描述符"))?;
    handshake::run(fd).map(Some)
}

/// 只对明确注册的内置命令协商就绪帧，保留自定义 Worker 的原协议。
pub(crate) fn worker_command() -> std::io::Result<(std::process::Command, Option<[u8; 6]>)> {
    let support = super::detect();
    if let Some(error) = support.failure("worker") {
        return Err(std::io::Error::other(error.to_owned()));
    }
    worker_with_abi(support.worker_abi)
}

fn worker_with_abi(abi: u32) -> std::io::Result<(std::process::Command, Option<[u8; 6]>)> {
    use std::os::fd::AsRawFd;
    let file = launch::executable()?;
    let mut command = std::process::Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    command.env_clear().arg("--ptc-worker");
    let ready = (abi > 0).then(|| {
        command.arg(format!("--landlock-v1={abi}"));
        worker_ready(abi)
    });
    Ok((command, ready))
}
fn worker_ready(abi: u32) -> [u8; 6] {
    [b'M', b'O', b'C', b'W', 1, abi as u8]
}

pub fn restrict_worker() -> anyhow::Result<()> {
    use std::io::Write;
    let required = std::env::args_os()
        .nth(2)
        .map(|value| {
            value
                .to_str()
                .and_then(|s| s.strip_prefix("--landlock-v1="))
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| anyhow::anyhow!("invalid Worker startup protocol"))
        })
        .transpose()?;
    // 只保留三条标准流；不让 Worker 继续使用已经打开的宿主文件或 Socket。
    if required.is_some() || rules::abi().is_ok() {
        anyhow::ensure!(
            unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } == 0,
            "cannot close inherited Worker descriptors"
        );
    }
    if let Some(abi) = required {
        rules::worker(abi)?;
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&worker_ready(abi))?;
        stdout.flush()?;
    } else if let Ok(abi) = rules::abi() {
        rules::worker(abi)?;
    }
    Ok(())
}

use std::ffi::OsString;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::Arc;

use moc_protocol::SessionPermission;

use super::{
    SandboxPolicy, SandboxRunner, SandboxScratch, SandboxSupport, WrappedCommand, is_within,
    runtime_read_roots,
};
use crate::config::{OnDenied, ResolvedSandboxConfig};
use crate::shell::ShellChoice;
use crate::tools::ToolError;

fn unavailable(detail: impl Into<String>) -> ToolError {
    ToolError::new("E_SANDBOX_UNAVAILABLE", detail.into())
}

pub(super) fn limits_key(mode: SessionPermission) -> &'static str {
    match mode {
        SessionPermission::Landlock => "landlock-limits",
        SessionPermission::Workspace => "workspace-limits",
        SessionPermission::WorkspaceOnly => "workspace-only-limits",
        _ => unreachable!("只有受限模式需要描述符交接"),
    }
}
pub(super) fn validate_mounts(
    mode: SessionPermission,
    workspace: &Path,
    config: &ResolvedSandboxConfig,
    overlay: bool,
) -> Result<(), String> {
    let mut policy = SandboxPolicy::new(
        mode,
        workspace.to_owned(),
        config,
        &Default::default(),
        &Default::default(),
        None,
    );
    policy.overlay_home = overlay;
    mounts::Tree::new(&policy).masks(&policy)?;
    Ok(())
}

fn probe_config(mode: SessionPermission) -> ResolvedSandboxConfig {
    ResolvedSandboxConfig {
        default_mode: mode,
        network: true,
        on_denied: OnDenied::Ask,
        allow_unsandboxed: true,
        overlay_home: false,
        allowed_dirs: Vec::new(),
        allowed_commands: Vec::new(),
        extra_read_paths: Vec::new(),
        extra_write_paths: Vec::new(),
        deny_read_paths: Vec::new(),
        deny_write_paths: Vec::new(),
    }
}

pub(crate) fn wrap(
    shell: &ShellChoice,
    command: &str,
    cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<WrappedCommand, ToolError> {
    let (shell_program, shell_args) = crate::shell::command_line(shell, command);
    let mut tail = vec![shell_program.into_os_string()];
    tail.extend(shell_args);
    wrap_argv(tail, cwd, policy)
}

/// 不经 shell 的 argv 直跑变体：`tail` 原样拼在 bwrap `--` 之后（world.run）。
pub(crate) fn wrap_argv(
    tail: Vec<OsString>,
    cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<WrappedCommand, ToolError> {
    let scratch = policy.scratch()?;
    if policy.mode == SessionPermission::Landlock {
        if !policy.network
            || !policy.deny_read.is_empty()
            || !policy.deny_write.is_empty()
            || policy.landlock_abi < 3
        {
            return Err(unavailable("incompatible Landlock policy"));
        }
        let mut tail = tail.into_iter();
        let program = tail
            .next()
            .ok_or_else(|| unavailable("missing executable"))?;
        let mut envs: Vec<(OsString, OsString)> = ["TMPDIR", "TMP", "TEMP"]
            .into_iter()
            .map(|name| (name.into(), scratch.tmp.as_os_str().to_owned()))
            .collect();
        envs.push((
            "XDG_CACHE_HOME".into(),
            scratch.tmp.join("cache").into_os_string(),
        ));
        return Ok(WrappedCommand {
            program,
            args: tail.collect(),
            target: Vec::new(),
            envs,
            scratch: Some(scratch),
            overlay_work: None,
        });
    }
    let mut args: Vec<OsString> = Vec::new();
    push_args(
        &mut args,
        &[
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--disable-userns",
            "--cap-drop",
            "ALL",
        ],
    );
    if !policy.network {
        args.push("--unshare-net".into());
    }

    let mut envs = vec![
        (OsString::from("TMPDIR"), OsString::from("/tmp")),
        (OsString::from("TMP"), OsString::from("/tmp")),
        (OsString::from("TEMP"), OsString::from("/tmp")),
        (
            OsString::from("XDG_CACHE_HOME"),
            OsString::from("/tmp/cache"),
        ),
    ];
    let mut overlay_work = None;

    match policy.mode {
        SessionPermission::Workspace => {
            push_bind(&mut args, "--ro-bind", Path::new("/"), Path::new("/"));
            push_bind(&mut args, "--bind", &scratch.tmp, Path::new("/tmp"));
            push_bind(&mut args, "--bind", &scratch.var_tmp, Path::new("/var/tmp"));
            if let Some(home) = mounts::overlay_home(policy) {
                let work = scratch
                    .new_overlay_work()
                    .map_err(|e| unavailable(format!("cannot create overlay workdir: {e}")))?;
                args.extend([
                    "--overlay-src".into(),
                    home.clone().into_os_string(),
                    "--overlay".into(),
                    scratch.overlay_upper.clone().into_os_string(),
                    work.path().as_os_str().to_owned(),
                    home.into_os_string(),
                ]);
                overlay_work = Some(work);
            }
        }
        SessionPermission::WorkspaceOnly => {
            for root in runtime_read_roots() {
                let path = Path::new(root);
                let source = match path.canonicalize() {
                    Ok(source) => source,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(unavailable(format!("{}: {e}", path.display()))),
                };
                // 合并 /usr 的系统必须保留别名关系，否则同一文件会从第二个挂载点绕过遮罩。
                if source != path && runtime_read_roots().iter().any(|p| source.starts_with(p)) {
                    args.extend(["--symlink".into(), source.into_os_string(), path.into()]);
                } else {
                    push_bind(&mut args, "--ro-bind", &source, path);
                }
            }
            push_bind(&mut args, "--bind", &scratch.tmp, Path::new("/tmp"));
            push_bind(&mut args, "--bind", &scratch.var_tmp, Path::new("/var/tmp"));
            push_bind(&mut args, "--bind", &scratch.home, Path::new("/tmp/home"));
            envs.push((OsString::from("HOME"), OsString::from("/tmp/home")));
        }
        SessionPermission::Full | SessionPermission::Yolo | SessionPermission::Landlock => {
            unreachable!("无沙盒命令由 wrap_command 直接处理")
        }
    }

    for path in &policy.extra_read {
        if !is_within(path, &policy.workspace) {
            push_bind(&mut args, "--ro-bind", path, path);
        }
    }
    for path in &policy.extra_write {
        if !is_within(path, &policy.workspace) {
            push_bind(&mut args, "--bind", path, path);
        }
    }
    for rule in &policy.allowed_dirs {
        if let Some(path) = rule.existing_mount_path()
            && !is_within(path, &policy.workspace)
        {
            push_bind(&mut args, "--bind", path, path);
        }
    }
    // workspace 最后绑定，保证它不会被祖先目录的 extra 规则降级为只读。
    push_bind(&mut args, "--bind", &policy.workspace, &policy.workspace);
    push_args(&mut args, &["--dev", "/dev", "--proc", "/proc"]);
    push_deny_masks(&mut args, policy)?;
    args.push("--chdir".into());
    args.push(cwd.as_os_str().to_owned());

    Ok(WrappedCommand {
        program: OsString::from("bwrap"),
        args,
        target: tail,
        envs,
        scratch: Some(scratch),
        overlay_work,
    })
}

fn push_args(args: &mut Vec<OsString>, values: &[&str]) {
    args.extend(values.iter().map(OsString::from));
}

fn push_bind(args: &mut Vec<OsString>, flag: &str, source: &Path, destination: &Path) {
    args.push(flag.into());
    args.push(source.as_os_str().to_owned());
    args.push(destination.as_os_str().to_owned());
}

fn push_deny_masks(args: &mut Vec<OsString>, policy: &SandboxPolicy) -> Result<(), ToolError> {
    let scratch = policy.scratch()?;
    for mask in mounts::Tree::new(policy)
        .masks(policy)
        .map_err(unavailable)?
    {
        match mask {
            mounts::Mask::Directory(path) => args.extend([
                "--tmpfs".into(),
                path.into(),
                "--remount-ro".into(),
                path.into(),
            ]),
            mounts::Mask::File(path) => push_bind(args, "--ro-bind", &scratch.deny_file, path),
            mounts::Mask::ReadOnly(path) => push_bind(args, "--ro-bind", path, path),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{Access, Decision, SandboxGrants};

    fn policy(mode: SessionPermission) -> SandboxPolicy {
        SandboxPolicy::new(
            mode,
            PathBuf::from("/work"),
            &probe_config(mode),
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        )
    }

    #[test]
    fn workspace_profile_is_readonly_root_and_writable_workspace() {
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            Path::new("/work"),
            &policy(SessionPermission::Workspace),
        )
        .expect("wrap");
        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
        assert!(args.windows(3).any(|w| w == ["--bind", "/work", "/work"]));
        assert!(!args.iter().any(|arg| arg == "--unshare-net"));
    }

    #[test]
    fn workspace_only_does_not_bind_root() {
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            Path::new("/work"),
            &policy(SessionPermission::WorkspaceOnly),
        )
        .expect("wrap");
        let args: Vec<String> = wrapped
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!args.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
        assert!(
            args.windows(3)
                .any(|w| w[0] == "--bind" && w[2] == "/tmp/home")
        );
        assert!(
            wrapped
                .envs
                .iter()
                .any(|(key, value)| key == "HOME" && value == "/tmp/home")
        );
    }

    #[test]
    fn network_false_adds_unshare_net() {
        let mut config = probe_config(SessionPermission::Workspace);
        config.network = false;
        let policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            PathBuf::from("/work"),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            Path::new("/work"),
            &policy,
        )
        .expect("wrap");
        assert!(wrapped.args.iter().any(|arg| arg == "--unshare-net"));
    }

    #[test]
    fn cached_history_mirror_is_masked_when_source_is_denied() {
        let workspace = tempfile::tempdir().expect("工作区");
        let source = workspace.path().join("private.jsonl.zst");
        let mirror = workspace.path().join("ses_1/history/transcript.jsonl");
        std::fs::write(&source, "源").unwrap();
        std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
        std::fs::write(&mirror, "缓存").unwrap();
        let mut config = probe_config(SessionPermission::Workspace);
        config.deny_read_paths = vec![source.clone()];
        let scratch = Arc::new(SandboxScratch::new().expect("scratch"));
        let deny_file = scratch.deny_file.clone();
        let mut policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            workspace.path().to_owned(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(scratch),
        );
        policy.inherit_read_denials(&source, &mirror);
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            workspace.path(),
            &policy,
        )
        .expect("构造参数");
        assert!(
            wrapped.args.windows(3).any(|args| args[0] == "--ro-bind"
                && args[1] == deny_file.as_os_str()
                && args[2] == mirror.as_os_str()),
            "不能通过已缓存的镜像绕过源拒读"
        );
    }

    #[test]
    fn deny_write_path_inside_workspace_is_read_only() {
        let workspace = tempfile::tempdir().expect("workspace");
        let secret = workspace.path().join("secret");
        std::fs::write(&secret, "x").unwrap();
        let mut config = probe_config(SessionPermission::Workspace);
        config.deny_write_paths = vec![secret.clone()];
        let policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            workspace.path().to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            workspace.path(),
            &policy,
        )
        .expect("wrap");
        assert_eq!(policy.check(&secret, Access::Write), Decision::Deny);
        let resolved = std::fs::canonicalize(&secret).expect("canonical secret");
        assert!(
            wrapped.args.windows(3).any(|w| w[0] == "--ro-bind"
                && w[1].as_os_str() == resolved.as_os_str()
                && w[2].as_os_str() == secret.as_os_str()),
            "deny_write 必须把原路径以只读方式重挂，读内容仍保留"
        );
    }

    #[test]
    fn deny_read_path_is_replaced_with_an_empty_read_only_file() {
        let workspace = tempfile::tempdir().expect("workspace");
        let secret = workspace.path().join("secret");
        std::fs::write(&secret, "secret").unwrap();
        let mut config = probe_config(SessionPermission::Workspace);
        config.deny_read_paths = vec![secret.clone()];
        let policy = SandboxPolicy::new(
            SessionPermission::Workspace,
            workspace.path().to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let wrapped = wrap(
            crate::shell::detect().expect("shell"),
            "true",
            workspace.path(),
            &policy,
        )
        .expect("wrap");
        assert_eq!(policy.check(&secret, Access::Read), Decision::Deny);
        let deny_file = policy.scratch().expect("scratch").deny_file.clone();
        assert!(
            wrapped
                .args
                .windows(3)
                .any(|w| w[0] == "--ro-bind" && w[1].as_os_str() == deny_file.as_os_str()),
            "deny_read 文件必须绑定只读空文件"
        );
    }
}
