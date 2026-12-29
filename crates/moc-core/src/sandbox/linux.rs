//! Linux 命名空间与文件写保护。
mod handshake;
mod launch;
mod mounts;
mod probe;
mod rules;

pub(crate) use launch::Launch;
pub use launch::register_launcher;
pub(super) use mounts::Tree;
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
pub(in crate::sandbox) fn test_output(
    policy: &SandboxPolicy,
    argv: Vec<OsString>,
) -> Result<Vec<u8>, String> {
    let cwd = &policy.workspace;
    let wrapped = wrap_argv(argv, cwd, policy).map_err(|e| e.to_string())?;
    let (cmd, launch) = Launch::prepare(wrapped, cwd, policy, None, &Default::default(), None)
        .map_err(|e| e.to_string())?;
    probe::output(cmd, Some((launch, policy)))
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
    SandboxPolicy, SandboxRunner, SandboxScratch, SandboxSupport, WrappedCommand,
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
        external_network: true,
        on_denied: OnDenied::Ask,
        allow_unsandboxed: true,
        overlay_home: false,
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
    policy.prepare_paths()?;
    if policy.mode == SessionPermission::Landlock {
        if !policy.network.external()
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
        return Ok(WrappedCommand {
            program,
            args: tail.collect(),
            target: Vec::new(),
            tree: Tree::new(policy),
            envs: scratch.target_env(policy),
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
            "--cap-drop",
            "ALL",
        ],
    );
    // 普通工作区允许开发工具再建沙盒；严格工作区禁止创建子用户命名空间。
    if policy.mode == SessionPermission::WorkspaceOnly {
        args.push("--disable-userns".into());
    }
    if !policy.network.external() {
        args.push("--unshare-net".into());
    }

    let envs = scratch.target_env(policy);
    let tree = mounts::Tree::new(policy);
    let overlay_work = tree.append_args(policy, &mut args)?;
    push_deny_masks(&mut args, policy, &tree)?;
    args.push("--chdir".into());
    args.push(cwd.as_os_str().to_owned());

    Ok(WrappedCommand {
        program: OsString::from("bwrap"),
        args,
        target: tail,
        tree,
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

fn push_deny_masks(
    args: &mut Vec<OsString>,
    policy: &SandboxPolicy,
    tree: &mounts::Tree,
) -> Result<(), ToolError> {
    let scratch = policy.scratch()?;
    for mask in tree.masks(policy).map_err(unavailable)? {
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
    fn read_only_agent_with_sharing_off_mounts_only_private_scratch_for_writes() {
        let mut policy = policy(SessionPermission::Workspace);
        policy.read_only = true;
        policy.overlay_home = true;
        let project = tempfile::tempdir().unwrap();
        policy.workspace = project.path().canonicalize().unwrap();
        let cache = policy.workspace.join("cache");
        std::fs::create_dir(&cache).unwrap();
        policy.extra_write.push(cache);
        let wrap = |p: &SandboxPolicy| wrap_argv(vec!["true".into()], &p.workspace, p);
        let wrapped = wrap(&policy).unwrap();
        let scratch = policy.scratch().unwrap();
        assert!(wrapped.overlay_work.is_none());
        assert!(
            wrapped
                .args
                .windows(3)
                .any(|w| w[0] == "--ro-bind" && Path::new(&w[2]) == policy.workspace)
        );
        for bind in wrapped.args.windows(3).filter(|w| w[0] == "--bind") {
            assert!(Path::new(&bind[1]).starts_with(scratch.root()));
        }
        policy.scratch = None;
        assert!(wrap(&policy).is_err());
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
        assert!(args.iter().any(|arg| arg == "--die-with-parent"));
        assert!(args.iter().any(|arg| arg == "--unshare-user"));
        assert!(!args.iter().any(|arg| arg == "--disable-userns"));
        assert!(args.windows(2).any(|w| w == ["--cap-drop", "ALL"]));
        assert!(
            wrapped
                .envs
                .iter()
                .any(|(key, value)| key == "XDG_RUNTIME_DIR" && value == "/tmp/runtime")
        );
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
        assert!(args.iter().any(|arg| arg == "--disable-userns"));
        let scratch = wrapped.scratch.as_ref().unwrap();
        assert!(
            args.windows(3)
                .any(|w| w[0] == "--bind" && Path::new(&w[2]) == scratch.home)
        );
        assert!(
            wrapped
                .envs
                .iter()
                .any(|(key, value)| key == "HOME" && Path::new(value) == scratch.home)
        );
        assert!(!args.iter().any(|arg| arg == "/tmp/home"));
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
        assert!(!wrapped.args.iter().any(|arg| arg == "--disable-userns"));
        let mut local = policy;
        local.network = crate::sandbox::ShellNetwork::Loopback;
        let wrapped = wrap_argv(vec!["/bin/true".into()], Path::new("/work"), &local).unwrap();
        assert!(wrapped.args.iter().any(|arg| arg == "--unshare-net"));
        assert!(
            wrapped
                .envs
                .iter()
                .any(|(k, v)| k == "NO_PROXY" && v == "*")
        );
    }

    #[test]
    #[ignore = "需要宿主支持独立网络命名空间和同工作区的 MOC_TEST_BIN"]
    fn kernel_loopback_is_private() {
        use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
        use std::time::Duration;
        let bind = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        if let Ok(port) = std::env::var("MOC_TEST_LOOPBACK_PORT") {
            let host = (Ipv4Addr::LOCALHOST, port.parse::<u16>().unwrap()).into();
            assert!(TcpStream::connect_timeout(&host, Duration::from_secs(1)).is_err());
            let local = bind();
            TcpStream::connect(local.local_addr().unwrap()).unwrap();
            // UDP connect 只查询路由，不发包。文档保留网段在独立命名空间中不可达。
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
            assert!(socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).is_err());
            std::fs::write("loopback-ok", "ok").unwrap();
            return;
        }
        let support = kernel_test_support().expect("需设置 MOC_TEST_BIN");
        let mode = SessionPermission::Workspace;
        assert!(support.loopback_modes.contains(&mode), "{support:?}");
        let host = bind();
        let work = tempfile::tempdir().unwrap();
        let mut run = policy(mode);
        run.workspace = work.path().into();
        run.network = crate::sandbox::ShellNetwork::Loopback;
        if support.profile(mode, false) != Default::default() {
            run.landlock_abi = support.landlock_abi;
        }
        test_output(
            &run,
            vec![
                "/usr/bin/env".into(),
                format!(
                    "MOC_TEST_LOOPBACK_PORT={}",
                    host.local_addr().unwrap().port()
                )
                .into(),
                std::env::current_exe().unwrap().into_os_string(),
                "--ignored".into(),
                "kernel_loopback_is_private".into(),
            ],
        )
        .unwrap();
        assert!(work.path().join("loopback-ok").is_file());
    }

    #[test]
    #[ignore = "需要宿主允许嵌套用户命名空间和同工作区的 MOC_TEST_BIN"]
    fn kernel_launch_nested_workspace() {
        let mode = SessionPermission::Workspace;
        let support = kernel_test_support().expect("需设置 MOC_TEST_BIN");
        assert!(support.supports(mode), "{support:?}");
        if std::env::var_os("MOC_TEST_INNER_WORKSPACE").is_none() {
            assert_eq!(support.nested_workspace, Some(Ok(())), "{support:?}");
            assert!(
                support
                    .pty_modes
                    .contains(&(mode, crate::sandbox::ShellNetwork::Open)),
                "{support:?}"
            );
        }
        let mut run = policy(mode);
        if support.profile(mode, true) != Default::default() {
            run.landlock_abi = support.landlock_abi;
        }
        // 在外层工作区重新探测并启动 moc 沙盒，覆盖内层私有状态目录的创建。
        if std::env::var_os("MOC_TEST_INNER_WORKSPACE").is_some() {
            run.workspace = std::env::current_dir().unwrap();
            let script =
                "test -f secret && test ! -s secret && ! ( : >> secret ) && printf ok > marker";
            test_output(&run, vec!["/bin/sh".into(), "-c".into(), script.into()]).unwrap();
            return;
        }

        let work = tempfile::tempdir().unwrap();
        let secret = work.path().join("secret");
        std::fs::write(&secret, "private").unwrap();
        run.workspace = work.path().to_owned();
        run.deny_read.push(secret.clone());
        let argv = vec![
            "/usr/bin/env".into(),
            "MOC_TEST_INNER_WORKSPACE=1".into(),
            std::env::current_exe().unwrap().into_os_string(),
            "--ignored".into(),
            "kernel_launch_nested_workspace".into(),
        ];
        test_output(&run, argv).unwrap();
        let marker = work.path().join("marker");
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "ok");
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "private");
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
