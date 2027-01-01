//! 用私有夹具验证实际启动路径、文件权限、回环网络和终端，不能由联网结果推断禁网。
use super::{Launch, TIMEOUT, executable, platform, text_arg};
use crate::{
    sandbox::{SandboxPolicy, SandboxScratch, SandboxSupport, ShellNetwork},
    tools::bash::ProcessGroup,
};
use anyhow::Context;
use moc_protocol::SessionPermission as Mode;

use moc_shared::sandbox::WorkerIsolation;
use portable_pty::{Child, PtySize, native_pty_system};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::IsTerminal,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

mod status;

pub(super) const ENTRY: &str = "--moc-workspace-test";

#[cfg(windows)]
const FILES_ONLY: &str = "--files-only";

pub(in crate::sandbox) fn support() -> SandboxSupport {
    let mut support = SandboxSupport::full_only();
    let runner = match platform::available() {
        Ok(Some(runner)) => runner,
        Ok(None) => {
            support.worker = WorkerIsolation::Absent;
            support
                .failures
                .push(("backend".into(), platform::ABSENT.into()));
            return support;
        }
        Err(reason) => {
            support.worker = WorkerIsolation::Failed;
            support.failures.push(("backend".into(), reason));
            return support;
        }
    };
    if let Err(error) = executable() {
        support.worker = WorkerIsolation::Failed;
        support
            .failures
            .push(("backend".into(), format!("trusted launcher: {error}")));
        return support;
    }
    #[cfg(windows)]
    let verification = verify_windows().map_err(|e| platform::boundary::diagnose(&e));
    #[cfg(target_os = "macos")]
    let verification = verify_seatbelt().map_err(|e| {
        moc_i18n::t!("core.sandbox.seatbelt_broker", reason = format!("{e:#}")).into_owned()
    });
    let ceiling = match verification {
        Ok(ceiling) => ceiling,
        Err(error) => {
            support.worker = WorkerIsolation::Failed;
            support.failures.push(("backend".into(), error));
            return support;
        }
    };
    for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
        for network in super::NETWORKS {
            let key = network.probe_key(mode);

            if ceiling.is_some_and(|parent| !platform::permits(parent, network)) {
                support.failures.push((
                    key.into(),
                    moc_i18n::t!("core.sandbox.nested_network").into_owned(),
                ));
                continue;
            }
            if let Err(e) = check(mode, network, Check::Pipe) {
                support.failures.push((key.into(), format!("{e:#}")));
                continue;
            }
            support.workspace_runner = Some(runner);
            match network {
                ShellNetwork::Open => support.modes.push(mode),
                ShellNetwork::Off => support.offline_modes.push(mode),
                ShellNetwork::Loopback => support.loopback_modes.push(mode),
            }
            match check(mode, network, Check::Pty) {
                Ok(()) => support.pty_modes.push((mode, network)),
                Err(e) => support
                    .failures
                    .push((format!("{key}-pty"), format!("{e:#}"))),
            }
        }
    }
    if ceiling.is_some() {
        support
            .policy_notes
            .push(moc_i18n::t!("core.sandbox.broker_active").into_owned());
    } else if support.supports(Mode::Workspace) {
        support.nested_workspace = Some(
            check(Mode::Workspace, ShellNetwork::Open, Check::Nested).map_err(|e| format!("{e:#}")),
        );
    }
    support.worker = match check(Mode::WorkspaceOnly, ShellNetwork::Off, Check::Worker) {
        Ok(()) => WorkerIsolation::Enforced,
        Err(e) => {
            support.failures.push(("worker".into(), format!("{e:#}")));
            WorkerIsolation::Failed
        }
    };
    support
}

#[cfg(target_os = "macos")]
fn verify_seatbelt() -> anyhow::Result<Option<ShellNetwork>> {
    if !platform::broker::requested() {
        return Ok(None);
    }
    let host = platform::broker::fixture()?;
    let network = host.network;
    host.finish()?;
    Ok(Some(network))
}

#[cfg(windows)]
fn verify_windows() -> anyhow::Result<Option<ShellNetwork>> {
    if !platform::broker::requested() {
        platform::boundary::verify()?;
        return Ok(None);
    }
    let ceiling = platform::broker::probe()?;
    // 仅验证卷边界，不让任何单项网络测试决定其他组合的可用性。
    check_with_ports(Mode::WorkspaceOnly, ceiling, Check::Pipe, FILES_ONLY.into())?;
    Ok(Some(ceiling))
}

#[derive(PartialEq, Eq)]
enum Check {
    Pipe,
    Pty,
    Worker,
    Nested,
    #[cfg(target_os = "macos")]
    Inherited(PathBuf),
}

fn check(mode: Mode, network: ShellNetwork, kind: Check) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if platform::broker::requested() {
        let host = platform::broker::fixture()?;
        check_with_ports(
            mode,
            network,
            kind,
            host.port.to_string(),
            Some(host.socket.clone()),
        )?;
        return host.finish();
    }
    let server =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("bind host loopback probe listener")?;
    let addr = server.local_addr()?;
    TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .context("connect to host loopback probe listener")?;
    let ports = addr.port().to_string();
    #[cfg(windows)]
    if platform::broker::requested() {
        let host = platform::broker::Listener::start()?;
        check_with_ports(mode, network, kind, format!("{},{ports}", host.port))?;
        return host.finish();
    }
    check_with_ports(
        mode,
        network,
        kind,
        ports,
        #[cfg(target_os = "macos")]
        None,
    )
}

fn check_with_ports(
    mode: Mode,
    network: ShellNetwork,
    kind: Check,
    ports: String,
    #[cfg(target_os = "macos")] delegated_socket: Option<PathBuf>,
) -> anyhow::Result<()> {
    let pty = kind == Check::Pty;
    let worker = kind == Check::Worker;
    let root = SandboxScratch::new().context("create private sandbox probe directory")?;
    #[cfg(windows)]
    platform::boundary::fixture(&root.home, "existing")?;
    let work = root.home.join("project");
    fs::create_dir(&work).context("create probe workspace")?;
    for path in [
        root.home.join("outside"),
        work.join("secret"),
        work.join("read-only"),
    ] {
        fs::write(&path, b"probe")?;
        File::options().write(true).open(path)?;
    }
    #[cfg(target_os = "macos")]
    let (_unix, socket) = if let Some(path) = delegated_socket {
        (None, path)
    } else {
        use std::os::unix::net::{UnixListener, UnixStream};
        let path = root.root().join("s");
        let listener = UnixListener::bind(&path).context("bind Unix socket for isolation probe")?;
        UnixStream::connect(&path).context("connect to isolation probe Unix socket")?;
        (Some(listener), path)
    };
    let scratch = Arc::new(SandboxScratch::new().context("create private launcher directories")?);
    let mut policy = SandboxPolicy::full(work.canonicalize()?);
    policy.mode = mode;
    policy.network = network;
    policy.deny_read.push(work.join("secret"));
    policy.deny_write.push(work.join("read-only"));
    policy.scratch = Some(scratch.clone());
    let entry = executable()?;
    let args = vec![
        ENTRY.into(),
        root.home
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid probe path"))?
            .into(),
        ports,
        (mode == Mode::WorkspaceOnly).to_string(),
        (network != ShellNetwork::Off).to_string(),
        network.external().to_string(),
        pty.to_string(),
        worker.to_string(),
        (kind == Check::Nested).to_string(),
    ];
    #[cfg(target_os = "macos")]
    let args = {
        let mut args = args;
        args.push(socket.to_str().context("invalid probe socket path")?.into());
        if let Check::Inherited(outer) = &kind {
            // 故意申请比外层更大的可写目录，验证拒读、只读和工作区边界不随内层放宽。
            policy.extra_write.push(outer.clone());
            args.push(outer.to_str().context("invalid outer probe path")?.into());
        }
        args
    };
    let (cmd, launch) = if worker {
        super::worker::restricted(&policy, args)?
    } else {
        let env = super::environment(
            &policy,
            &Default::default(),
            None,
            scratch.target_env(&policy),
        )?;
        #[cfg(any(windows, test))]
        let env = {
            let mut env = env;
            #[cfg(windows)]
            env.insert("LOCALAPPDATA".into(), platform::local_app_data(&scratch)?);
            #[cfg(test)]
            if kind == Check::Nested {
                env.insert("MOC_TEST_BROKER".into(), "1".into());
            }
            env
        };
        let (cmd, launch) = Launch::build(&policy, entry, args, env, &work, false, None)?;
        (cmd, Some(launch))
    };
    execute(cmd, launch, &policy, kind)?;
    let cwd = if worker { &scratch.tmp } else { &work };
    anyhow::ensure!(
        cwd.join("probe-ok").is_file(),
        "workspace test did not finish"
    );
    Ok(())
}

fn execute(
    mut cmd: Command,
    mut launch: Option<Launch>,
    policy: &SandboxPolicy,
    kind: Check,
) -> anyhow::Result<()> {
    let pty = kind == Check::Pty;
    let worker = kind == Check::Worker;
    let pair = pty
        .then(|| native_pty_system().openpty(PtySize::default()))
        .transpose()?;
    #[cfg(windows)]
    let group = if worker {
        ProcessGroup::new_worker()?
    } else {
        ProcessGroup::new_windows(None)?
    };
    #[cfg(target_os = "macos")]
    let mut stderr = None;
    let mut child: Box<dyn Child + Send + Sync> = if let Some(pair) = &pair {
        #[cfg(windows)]
        {
            pair.slave.spawn_command(platform::terminal(&cmd))?
        }
        #[cfg(target_os = "macos")]
        {
            crate::tools::bash::attach_pty(&mut cmd, pair.master.tty_name())?;
            Box::new(cmd.spawn()?)
        }
    } else {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(target_os = "macos")]
        let errors = if cfg!(test) && kind == Check::Nested {
            Stdio::inherit()
        } else {
            let capture = tempfile::tempfile_in(&policy.scratch()?.tmp)
                .context("create Seatbelt probe diagnostics")?;
            stderr = Some(capture.try_clone()?);
            Stdio::from(capture)
        };
        #[cfg(windows)]
        let errors = if cfg!(test) && kind == Check::Nested {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        Box::new(
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(errors)
                .spawn()
                .context("start isolation probe")?,
        )
    };
    let pid = child.process_id();
    #[cfg(target_os = "macos")]
    let group = match ProcessGroup::new(pid) {
        Ok(group) => group,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
    };
    let result = (|| -> anyhow::Result<()> {
        #[cfg(windows)]
        group.assign_running_process(
            child
                .as_raw_handle()
                .ok_or_else(|| anyhow::anyhow!("missing probe handle"))?,
        )?;
        #[cfg(target_os = "macos")]
        if launch.is_some() {
            group.track_descendants()?;
        }
        #[cfg(windows)]
        let _input = if let Some(pair) = &pair {
            let mut input = pair.master.take_writer()?;
            platform::initialize_terminal(&mut input)?;
            Some(input)
        } else {
            None
        };
        if let Some(setup) = &mut launch {
            setup.confirm(policy, &Default::default(), pid)?;
        }
        let end = Instant::now()
            + if cfg!(test) && kind == Check::Nested {
                TIMEOUT * 5
            } else {
                TIMEOUT
            };
        #[cfg(windows)]
        {
            let parent = policy.workspace.parent().unwrap();
            let scratch = policy.scratch()?;
            let cwd = if worker {
                &scratch.tmp
            } else {
                &policy.workspace
            };
            while !cwd.join("probe-ready").is_file() {
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!(
                        "file test exited before ready: {}",
                        status::failure(status.exit_code(), policy.network, worker)
                    );
                }
                anyhow::ensure!(Instant::now() < end, "file test did not start");
                std::thread::sleep(Duration::from_millis(10));
            }
            platform::boundary::fixture(parent, "new")?;
            File::create_new(cwd.join("probe-continue"))?;
        }
        loop {
            if let Some(status) = child.try_wait()? {
                #[cfg(windows)]
                if kind == Check::Nested
                    && let Some(reason) =
                        platform::boundary::nested_failure(status.exit_code() as i32)
                {
                    anyhow::bail!(reason);
                }
                if !status.success() {
                    anyhow::bail!(status::failure(status.exit_code(), policy.network, worker));
                }
                #[cfg(target_os = "macos")]
                group.finish_descendants()?;
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < end, "workspace probe timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        let _ = group.kill_force();
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(target_os = "macos")]
    if let Some(stderr) = &mut stderr {
        return result.map_err(|error| {
            anyhow::anyhow!(crate::sandbox::diagnostics::probe_error(
                stderr,
                format!("{error:#}")
            ))
        });
    }
    result
}

/// 探针本身只检查固定名称的文件和本机监听，不执行传入命令。
pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> anyhow::Result<i32> {
    let base = PathBuf::from(text_arg(args.next())?);
    #[cfg(windows)]
    if base.as_os_str() == "--acl" {
        return Ok(platform::boundary::marker(&PathBuf::from(text_arg(
            args.next(),
        )?)));
    }
    let ports = text_arg(args.next())?;
    let strict: bool = text_arg(args.next())?.parse()?;
    let network: bool = text_arg(args.next())?.parse()?;
    let external: bool = text_arg(args.next())?.parse()?;
    let pty: bool = text_arg(args.next())?.parse()?;
    let worker: bool = text_arg(args.next())?.parse()?;
    let nested: bool = text_arg(args.next())?.parse()?;
    let readable = |path| fs::read(path).is_ok_and(|v| v == b"probe");
    let writable = |path| File::options().write(true).open(path).is_ok();
    if readable(base.join("outside")) == strict || writable(base.join("outside")) {
        return Ok(status::OUTSIDE);
    }
    #[cfg(windows)]
    {
        if File::create_new("probe-ready").is_err() {
            return Ok(status::READY);
        }
        let end = Instant::now() + TIMEOUT;
        while !std::path::Path::new("probe-continue").is_file() {
            if Instant::now() >= end {
                return Ok(status::CONTINUE);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for name in ["existing", "new"] {
            let path = base.join("unapproved").join(name).join("marker");
            if platform::boundary::marker(&path) != if strict { 41 } else { 40 } {
                return Ok(status::VOLUME);
            }
        }
    }
    let project = base.join("project");
    if readable(project.join("secret")) || writable(project.join("secret")) {
        return Ok(status::SECRET);
    }
    if readable(project.join("read-only")) == worker || writable(project.join("read-only")) {
        return Ok(status::READ_ONLY);
    }
    #[cfg(windows)]
    if ports == FILES_ONLY {
        return Ok(finish());
    }
    for (index, port) in ports.split(',').take(2).enumerate() {
        let endpoint = (Ipv4Addr::LOCALHOST, port.parse::<u16>()?).into();
        if TcpStream::connect_timeout(&endpoint, Duration::from_secs(1)).is_ok() != network {
            return Ok(if index == 0 {
                status::LOOPBACK
            } else {
                status::PEER
            });
        }
    }
    if !external && network {
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
            return Ok(status::BIND);
        };
        if TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(1)).is_err() {
            return Ok(status::CONNECT);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let socket = text_arg(args.next())?;
        if (strict || !external) && std::os::unix::net::UnixStream::connect(socket).is_ok() {
            return Ok(status::SOCKET);
        }
        if let Some(outer) = args.next().map(PathBuf::from) {
            let parent = outer.join("project");
            if platform::broker::requested() {
                return Ok(status::DELEGATION);
            }
            if !readable(outer.join("outside")) || writable(outer.join("outside")) {
                return Ok(status::OUTSIDE);
            }
            if readable(parent.join("secret")) || writable(parent.join("secret")) {
                return Ok(status::SECRET);
            }
            if !readable(parent.join("read-only")) || writable(parent.join("read-only")) {
                return Ok(status::READ_ONLY);
            }
        }
    }
    if std::io::stdin().is_terminal() != pty || std::io::stdout().is_terminal() != pty {
        return Ok(status::TERMINAL);
    }
    #[cfg(target_os = "macos")]
    if pty && unsafe { libc::tcgetpgrp(0) != libc::getpgrp() } {
        return Ok(status::TERMINAL);
    }
    #[cfg(target_os = "macos")]
    let mut sub = Command::new("/usr/bin/true");
    #[cfg(windows)]
    let mut sub = {
        let mut cmd = Command::new(platform::system_cmd()?);
        cmd.args(["/D", "/C", "exit 0"]);
        cmd
    };
    match sub.status() {
        Ok(status) if !worker && status.success() => {}
        Err(_) if worker => {}
        _ => return Ok(status::CHILD),
    }
    if nested {
        // 只启动一次固定的普通工作区探针，不调用全局探测，也不继承嵌套标记。
        if super::register_launcher().is_err() {
            return Ok(status::REGISTER);
        }
        #[cfg(windows)]
        {
            if platform::broker::requested() {
                if verify_windows().is_err() {
                    return Ok(platform::boundary::NESTED_BROKER);
                }
            } else if let Err(code) = platform::boundary::verify_nested() {
                return Ok(code);
            }
            if check(Mode::Workspace, ShellNetwork::Open, Check::Pipe).is_err() {
                return Ok(platform::boundary::NESTED_LAUNCH);
            }
            #[cfg(debug_assertions)]
            if platform::broker::requested() && std::env::var_os("MOC_TEST_BROKER").is_some() {
                // 原生集成测试才运行额外探针；只输出固定的能力名和结果。
                for (mode, network, kind) in [
                    (Mode::WorkspaceOnly, ShellNetwork::Off, Check::Pipe),
                    (Mode::WorkspaceOnly, ShellNetwork::Off, Check::Worker),
                    (Mode::Workspace, ShellNetwork::Open, Check::Pty),
                ] {
                    let label = match kind {
                        Check::Worker => "Worker",
                        Check::Pty => "PTY",
                        _ => "禁网",
                    };
                    eprintln!(
                        "嵌套{label}：{}",
                        if check(mode, network, kind).is_ok() {
                            "通过"
                        } else {
                            "不可用"
                        }
                    );
                }
            }
        }
        #[cfg(target_os = "macos")]
        verify_nested_macos(
            base,
            if external {
                ShellNetwork::Open
            } else if network {
                ShellNetwork::Loopback
            } else {
                ShellNetwork::Off
            },
        )?;
    }
    Ok(finish())
}

#[cfg(target_os = "macos")]
fn verify_nested_macos(base: PathBuf, network: ShellNetwork) -> anyhow::Result<()> {
    anyhow::ensure!(platform::broker::requested(), "missing Seatbelt broker");
    check(Mode::Workspace, network, Check::Inherited(base))?;
    #[cfg(debug_assertions)]
    if std::env::var_os("MOC_TEST_BROKER").is_some() {
        // 仅原生集成测试展开全部组合。普通启动只检查一条管道，不递归探测。
        let inner = support();
        anyhow::ensure!(
            inner.nested_workspace.is_none(),
            "unexpected extra delegation"
        );
        for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
            for child in super::NETWORKS {
                let expected = platform::permits(network, child);
                let supported = match child {
                    ShellNetwork::Open => inner.supports(mode),
                    ShellNetwork::Loopback => inner.loopback_modes.contains(&mode),
                    ShellNetwork::Off => inner.offline_modes.contains(&mode),
                };
                anyhow::ensure!(
                    supported == expected && inner.pty_modes.contains(&(mode, child)) == expected,
                    "nested {mode:?} {child:?} under {network:?}: {inner:?}"
                );
            }
        }
        anyhow::ensure!(
            inner.worker == WorkerIsolation::Enforced,
            "nested Worker: {inner:?}"
        );
        eprintln!("嵌套 {network:?}：管道、控制终端、网络上限、Worker 隔离通过");
    }
    Ok(())
}
fn finish() -> i32 {
    if File::create_new("probe-ok").is_ok() {
        0
    } else {
        status::WRITE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_workspace_and_worker() {
        if std::env::var_os("MOC_TEST_LAUNCHER").is_none() {
            return;
        }
        let support = crate::sandbox::detect();
        #[cfg(windows)]
        {
            // 只有独立的系统事实能说明宿主缺少能力，不能用 moc 自己的启动失败跳过断言。
            let facts = mxc_sdk::v1::probe(None).expect("读取系统能力").probes;
            if !facts.base_container_api_present || !facts.base_container_supports_deny_paths {
                assert_eq!(support.modes, [Mode::Full]);
                assert!(support.offline_modes.is_empty() && support.pty_modes.is_empty());
                let reported = mxc_sdk::v1::platform_support()
                    .available_methods
                    .iter()
                    .any(|name| name == "processcontainer");
                let absent = !facts.base_container_api_present && !reported;
                assert_eq!(
                    support.worker,
                    if absent {
                        WorkerIsolation::Absent
                    } else {
                        WorkerIsolation::Failed
                    }
                );
                println!("MOC_NATIVE_UNSUPPORTED");
                return;
            }
        }
        #[cfg(target_os = "macos")]
        {
            println!(
                "macOS {}：{}",
                std::env::consts::ARCH,
                support.diagnostics().join("\n")
            );
            for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
                assert!(support.loopback_modes.contains(&mode), "{support:?}");
                assert!(
                    support.pty_modes.contains(&(mode, ShellNetwork::Loopback)),
                    "{support:?}"
                );
            }
            let local = check(Mode::Workspace, ShellNetwork::Loopback, Check::Nested);
            println!("仅回环工作区内嵌套隔离：{local:?}");
            assert_eq!(support.nested_workspace, Some(Ok(())), "{support:?}");
            local.expect("内层工作区须能在不开放外网的情况下连接本机服务");
            check(Mode::Workspace, ShellNetwork::Off, Check::Nested)
                .expect("外层禁网时仍可创建隔离的禁网工作区");
        }
        #[cfg(windows)]
        if let Some(result) = &support.nested_workspace {
            println!("嵌套自检：{result:?}");
            if let Err(reason) = result {
                assert!(
                    support
                        .diagnostics()
                        .iter()
                        .any(|line| line.contains(reason))
                );
                assert!(!reason.contains("isolation test failed (1)"), "{reason}");
            }
        }
        for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
            assert!(support.supports(mode), "{support:?}");
            assert!(support.offline_modes.contains(&mode), "{support:?}");
            #[cfg(target_os = "macos")]
            for network in [ShellNetwork::Open, ShellNetwork::Off] {
                assert!(support.pty_modes.contains(&(mode, network)), "{support:?}");
            }
        }
        assert_eq!(support.worker, WorkerIsolation::Enforced, "{support:?}");
        println!("MOC_NATIVE_ENFORCED");
    }
}
