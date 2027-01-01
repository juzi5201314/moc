//! 一次性验证实际命令链；探针不向核心线程施加 Landlock。
use super::{
    SandboxPolicy, SandboxRunner, SandboxScratch, SandboxSupport, SessionPermission as Mode,
    launch::{self, Launch},
    probe_config, rules, wrap_argv,
};
use crate::limits::BashLimits;
use crate::sandbox::ShellNetwork;
use moc_shared::sandbox::{LandlockProfile, WorkerIsolation};
use std::{
    io::{self, Read, Seek},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) fn support() -> SandboxSupport {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("MOC_TEST_BIN") {
        launch::register_test_launcher(std::path::Path::new(&path));
    }
    let mut support = landlock(rules::abi(), worker);
    let abi = support.landlock_abi;
    let runner = match launch::bwrap() {
        Ok(runner) => runner,
        Err(error) => {
            support.failures.push((
                "backend".into(),
                format!("Linux workspace launcher: {error}"),
            ));
            return support;
        }
    };
    let available = if abi < 3 {
        0
    } else if !runner.bind_fd {
        support.failures.push((
            "hardening".into(),
            "launcher lacks --bind-fd or --ro-bind-fd".into(),
        ));
        0
    } else if let Err(error) = launch::executable() {
        support
            .failures
            .push(("hardening".into(), error.to_string()));
        0
    } else {
        abi
    };
    for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
        if let Err(reason) = workspace(&mut support, mode, ShellNetwork::Open, available) {
            support.failures.push((mode.as_str().into(), reason));
            continue;
        }
        support.workspace_runner = Some(SandboxRunner::Bubblewrap);
        support.modes.push(mode);
        for network in [ShellNetwork::Off, ShellNetwork::Loopback] {
            match workspace(&mut support, mode, network, available) {
                Ok(()) if network == ShellNetwork::Off => support.offline_modes.push(mode),
                Ok(()) => support.loopback_modes.push(mode),
                Err(reason) => support
                    .failures
                    .push((network.probe_key(mode).into(), reason)),
            }
        }
        if mode == Mode::Workspace {
            // 兼容性检查不决定普通命令能否执行。
            support.nested_workspace =
                Some(probe(mode, ShellNetwork::Open, Check::Nested, 0, None));
            match probe(mode, ShellNetwork::Open, Check::Pty, 0, None) {
                Ok(()) => support.pty_modes.push((mode, ShellNetwork::Open)),
                Err(reason) => support.failures.push(("pty".into(), reason)),
            }
            match probe(mode, ShellNetwork::Open, Check::Overlay, 0, None) {
                Ok(()) => support.home_overlay = true,
                Err(reason) => support.failures.push(("home_overlay".into(), reason)),
            }
        }
    }
    if crate::limits::support().available {
        let limits = crate::limits::BashLimitsConfig {
            enabled: true,
            ..Default::default()
        }
        .resolve();
        for &mode in support.modes.iter().filter(|mode| !mode.is_unsandboxed()) {
            let applied = support.profile(mode, ShellNetwork::Open).abi;
            if let Err(reason) = probe(mode, ShellNetwork::Open, Check::Shell, applied, limits) {
                if applied != 0 && probe(mode, ShellNetwork::Open, Check::Shell, 0, limits).is_ok()
                {
                    support
                        .profiles
                        .retain(|(m, n, _)| *m != mode || *n != ShellNetwork::Open);
                    support
                        .failures
                        .push(("hardening".into(), format!("systemd-run: {reason}")));
                    continue;
                }
                support.failures.push((
                    super::limits_key(mode).into(),
                    format!("systemd-run: {reason}"),
                ));
            }
        }
    }
    support
}

fn landlock(
    abi: io::Result<u32>,
    check_worker: impl FnOnce(u32) -> Result<(), String>,
) -> SandboxSupport {
    let mut support = SandboxSupport::full_only();
    support.worker = WorkerIsolation::Absent;
    let abi = match abi {
        Ok(abi) if abi > 0 => abi,
        Ok(_) => return support,
        Err(error) => {
            let reason = match error.raw_os_error() {
                Some(libc::ENOSYS) => "Landlock unavailable in kernel",
                Some(libc::EOPNOTSUPP) => "Landlock disabled",
                _ => "Landlock blocked by runtime",
            };
            support
                .failures
                .push(("landlock".into(), format!("{reason}: {error}")));
            return support;
        }
    };
    support.landlock_abi = abi;
    // Worker 与工作区独立探测。失败时明确协商 ABI 0，不能让子进程重试同一份规则。
    match check_worker(abi) {
        Ok(()) => {
            support.worker_abi = abi;
            support.worker = WorkerIsolation::Enforced;
        }
        Err(error) => support.failures.push(("worker".into(), error)),
    }
    support
}
/// 只在无副作用的启动探针中尝试较低能力，不重跑用户命令，也不改变挂载和网络策略。
fn workspace(
    support: &mut SandboxSupport,
    mode: Mode,
    network: ShellNetwork,
    abi: u32,
) -> Result<(), String> {
    select_profile(support, mode, network, abi, |level| {
        probe(mode, network, Check::Shell, level, None)
    })
}

fn select_profile(
    support: &mut SandboxSupport,
    mode: Mode,
    network: ShellNetwork,
    abi: u32,
    verify: impl Fn(u32) -> Result<(), String>,
) -> Result<(), String> {
    let mut level = LandlockProfile::for_mode(mode, network, abi).abi;
    while level != 0 {
        match verify(level) {
            Ok(()) => {
                support.record(mode, network, level);
                return Ok(());
            }
            Err(reason) => {
                support.failures.push((
                    "hardening".into(),
                    format!("{} Landlock ABI {level}: {reason}", network.probe_key(mode)),
                ));
            }
        }
        // 依次去掉路径套接字、域外通信限制；严格模式还能单独使用写保护。
        level = match level {
            9.. => 6,
            6.. if mode == Mode::WorkspaceOnly => 3,
            _ => 0,
        };
    }
    verify(0)
}
#[derive(PartialEq, Eq)]
enum Check {
    Shell,
    Overlay,
    Nested,
    Pty,
}
fn probe(
    mode: Mode,
    network: ShellNetwork,
    check: Check,
    abi: u32,
    limits: Option<BashLimits>,
) -> Result<(), String> {
    let scratch = SandboxScratch::new().map_err(|e| e.to_string())?;
    let workspace = tempfile::tempdir_in(scratch.root()).map_err(|e| e.to_string())?;
    crate::shell::detect().ok_or("no shell")?;
    let mut config = probe_config(mode);
    config.network = network != ShellNetwork::Off;
    config.external_network = network.external();
    config.overlay_home = check == Check::Overlay;
    config.host = Arc::new(crate::sandbox::HostPaths::discover(true, false));
    let mut policy = SandboxPolicy::new(
        mode,
        workspace.path().to_path_buf(),
        &config,
        &Default::default(),
        &Default::default(),
        Some(Arc::new(scratch)),
    );
    policy.landlock = LandlockProfile::for_mode(mode, network, abi);
    if check == Check::Overlay && super::mounts::overlay_home(&policy).is_none() {
        return Err("HOME unavailable".into());
    }
    let script = if network == ShellNetwork::Loopback {
        // 读取当前 PID 命名空间的 procfs；不向外网发包，也不依赖 ip、Python 等可选工具。
        r#"seen=0
        while read -r dev rest; do
            case "$dev" in lo:) seen=1 ;; *:) exit 20 ;; esac
        done < /proc/net/dev
        test "$seen" = 1 || exit 21
        while read -r row; do
            case "$row" in *127.0.0.1) : > ./allow-probe; break ;; esac
        done < /proc/net/fib_trie
        test -f ./allow-probe || exit 22"#
    } else if check == Check::Pty {
        "test -t 0 && test -t 1 || exit 23; : > ./allow-probe"
    } else {
        ": > ./allow-probe"
    };
    let base = workspace.path().join("project");
    std::fs::create_dir(&base).map_err(|e| e.to_string())?;
    policy.workspace.clone_from(&base);
    // 探针使用固定的 POSIX 语法，不让用户选用的 fish、nu 等改变探测结果。
    let argv = if check == Check::Nested {
        let runner = launch::bwrap().map_err(|e| e.to_string())?;
        let mut argv = vec![runner.path.clone().into_os_string()];
        argv.extend(
            [
                "--die-with-parent",
                "--unshare-user",
                "--unshare-pid",
                "--cap-drop",
                "ALL",
                "--ro-bind",
                "/",
                "/",
                "--proc",
                "/proc",
                "--",
                "/bin/true",
            ]
            .map(std::ffi::OsString::from),
        );
        argv
    } else if policy.landlock.abi != 0 {
        // 勘误 5：继承非文件规则后，写入可能成功但跨目录操作返回 EXDEV。
        // ln 与 rename 同样需要 REFER，且不会像 mv 那样退回复制。
        std::fs::create_dir(base.join("stage")).map_err(|e| e.to_string())?;
        vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("{script}\ncommand -p ln ./allow-probe ./stage/linked").into(),
        ]
    } else {
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    };
    let wrapped = wrap_argv(argv, &base, &policy).map_err(|e| e.to_string())?;
    let (command, launch) =
        Launch::prepare(wrapped, &base, &policy, limits, &Default::default(), None)
            .map_err(|e| e.to_string())?;
    run(command, Some((launch, &policy)), check == Check::Pty)?;
    if check != Check::Nested && !base.join("allow-probe").is_file() {
        return Err("workspace write probe failed".into());
    }
    Ok(())
}

fn worker(abi: u32) -> Result<(), String> {
    let (command, ready) = super::worker_with_abi(abi).map_err(|e| e.to_string())?;
    let response = output(command, None)?;
    if ready
        .as_ref()
        .is_none_or(|bytes| bytes.as_slice() != response)
    {
        return Err("invalid Worker readiness response".into());
    }
    Ok(())
}

/// 探测输出与控制帧分离；避免堵在满管道、继承管道的子进程或异常的宿主程序上。
pub(super) fn output(
    command: Command,
    launch: Option<(Launch, &SandboxPolicy)>,
) -> Result<Vec<u8>, String> {
    run(command, launch, false)
}

fn run(
    mut command: Command,
    mut launch: Option<(Launch, &SandboxPolicy)>,
    pty: bool,
) -> Result<Vec<u8>, String> {
    let err = |e: io::Error| e.to_string();
    let mut stdout = tempfile::tempfile().map_err(err)?;
    let mut stderr = tempfile::tempfile().map_err(err)?;
    let pair = pty
        .then(|| portable_pty::native_pty_system().openpty(Default::default()))
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(pair) = &pair {
        // 与实际终端共用从端和 setsid，不额外设置子进程组。
        crate::tools::bash::attach_pty(&mut command, pair.master.as_raw_fd()).map_err(err)?;
    } else {
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(stdout.try_clone().map_err(err)?)
            .stderr(stderr.try_clone().map_err(err)?);
    }
    let mut child = command.spawn().map_err(err)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let result = (|| {
        if let Some((setup, policy)) = &mut launch {
            setup
                .confirm(policy, &Default::default())
                .map_err(|e| e.to_string())?;
        }
        loop {
            if let Some(status) = child.try_wait().map_err(err)? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err("sandbox probe timed out".to_owned());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    let status = result
        .inspect_err(|_| {
            // 探针使用独立进程组；失败时不保留命名空间或 Worker。
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
        })
        .map_err(|cause| crate::sandbox::diagnostics::probe_error(&mut stderr, cause))?;
    if !status.success() {
        let stage = match status.code() {
            Some(20) => "loopback probe found a non-loopback network interface",
            Some(21) => "loopback interface missing from /proc/net/dev",
            Some(22) => "127.0.0.1 missing from /proc/net/fib_trie",
            Some(23) => "probe stdin or stdout is not a terminal",
            _ => "sandbox probe exited",
        };
        return Err(crate::sandbox::diagnostics::probe_error(
            &mut stderr,
            format!("{stage} ({status})"),
        ));
    }
    let mut data = Vec::new();
    stdout.rewind().map_err(err)?;
    stdout.take(65536).read_to_end(&mut data).map_err(err)?;
    Ok(data)
}

#[test]
fn optional_hardening_falls_back_without_changing_mandatory_isolation() {
    let absent = landlock(
        Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        |_| unreachable!(),
    );
    assert_eq!(absent.worker, WorkerIsolation::Absent);
    assert_eq!(absent.worker_abi, 0);
    let mut support = landlock(Ok(9), |_| Err("worker filter denied".into()));
    assert_eq!(support.worker, WorkerIsolation::Absent);
    assert_eq!(support.worker_abi, 0);
    assert_eq!(support.landlock_abi, 9);
    let mode = Mode::WorkspaceOnly;
    select_profile(&mut support, mode, ShellNetwork::Off, 9, |level| {
        if level > 6 {
            Err("unsupported".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    select_profile(&mut support, mode, ShellNetwork::Loopback, 9, |level| {
        if level != 0 {
            Err("EXDEV".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(support.profile(mode, ShellNetwork::Off).abi, 6);
    assert_eq!(support.profile(mode, ShellNetwork::Loopback).abi, 0);
    assert!(
        select_profile(&mut support, mode, ShellNetwork::Open, 9, |_| Err(
            "no mounts".into()
        ))
        .is_err()
    );
}
#[cfg(test)]
#[test]
fn kernel_launch_after_executable_replacement() {
    use std::fs;

    let Some(bin) = std::env::var_os("MOC_TEST_BIN") else {
        return;
    };
    // 启动器在进程内只登记一次，替换测试不能与其他测试共用这份句柄。
    if std::env::var_os("MOC_TEST_REPLACE_LAUNCHER").is_none() {
        // 只用基础隔离判断平台能力，不能把启动器本身的失败当作不支持。
        if !launch::bwrap().is_ok_and(|runner| runner.bind_fd)
            || probe(
                Mode::WorkspaceOnly,
                ShellNetwork::Open,
                Check::Shell,
                0,
                None,
            )
            .is_err()
        {
            return;
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .arg("kernel_launch_after_executable_replacement")
            .env("MOC_TEST_REPLACE_LAUNCHER", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    // 只替换临时目录里的硬链接，不复制或改写构建产物。
    let bin = fs::canonicalize(bin).unwrap();
    let dir = tempfile::tempdir_in(bin.parent().unwrap()).unwrap();
    let installed = dir.path().join("moc");
    fs::hard_link(bin, &installed).unwrap();
    launch::register_test_launcher(&installed);
    let mode = Mode::WorkspaceOnly;
    let network = ShellNetwork::Open;
    let abi = support().profile(mode, network).abi;
    let check = || {
        worker(0)?;
        probe(mode, network, Check::Shell, abi, None)
    };
    check().expect("替换前启动");
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, b"").unwrap();
    fs::rename(replacement, installed).unwrap();
    check().expect("替换后仍能启动原版本");
}
