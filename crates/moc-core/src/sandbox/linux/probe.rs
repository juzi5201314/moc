//! 一次性验证实际命令链；探针不向核心线程施加 Landlock。
use super::{
    SandboxPolicy, SandboxRunner, SandboxScratch, SandboxSupport, SessionPermission as Mode,
    launch::{self, Launch},
    probe_config, rules, wrap_argv,
};
use crate::limits::BashLimits;
use crate::sandbox::ShellNetwork;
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
    let mut support = SandboxSupport::full_only();
    let abi = match rules::abi() {
        Ok(version) => version,
        Err(error) => {
            let reason = match error.raw_os_error() {
                Some(libc::ENOSYS) => "Landlock unavailable in kernel",
                Some(libc::EOPNOTSUPP) => "Landlock disabled",
                _ => "Landlock blocked by runtime",
            };
            support
                .failures
                .push(("landlock", format!("{reason}: {error}")));
            0
        }
    };
    support.landlock_abi = abi;
    if abi > 0 {
        match worker(abi) {
            Ok(()) => support.worker_abi = abi,
            Err(error) => support.failures.push(("worker", error)),
        }
        let standalone = if abi >= 3 {
            probe(Mode::Landlock, ShellNetwork::Open, Check::Shell, abi, None)
        } else {
            Err("Landlock ABI < 3".into())
        };
        match standalone {
            Ok(()) => {
                support.modes.push(Mode::Landlock);
                support.record(Mode::Landlock, true, abi);
            }
            Err(reason) => support.failures.push(("landlock", reason)),
        }
    }
    let runner = launch::bwrap();
    for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
        let runner = match &runner {
            Ok(runner) => runner,
            Err(error) => {
                support.failures.push((mode.as_str(), error.to_string()));
                continue;
            }
        };
        if let Err(reason) = probe(mode, ShellNetwork::Open, Check::Shell, 0, None) {
            support.failures.push((mode.as_str(), reason));
            continue;
        }
        let harden = abi >= 3 && runner.bind_fd && launch::executable().is_ok();
        if harden {
            if let Err(reason) = probe(mode, ShellNetwork::Open, Check::Shell, abi, None) {
                support.failures.push((mode.as_str(), reason));
                continue;
            }
            support.record(mode, true, abi);
        } else if abi >= 3 && support.failure("hardening").is_none() {
            support.failures.push((
                "hardening",
                "additional workspace restrictions unavailable".into(),
            ));
        }
        let applied = if harden { abi } else { 0 };
        support.workspace_runner = Some(SandboxRunner::Bubblewrap);
        support.modes.push(mode);
        for network in [ShellNetwork::Off, ShellNetwork::Loopback] {
            match probe(mode, network, Check::Shell, applied, None) {
                Ok(()) if network == ShellNetwork::Off => support.offline_modes.push(mode),
                Ok(()) => support.loopback_modes.push(mode),
                Err(reason) => {
                    let key = match (mode, network) {
                        (Mode::Workspace, ShellNetwork::Off) => "workspace-offline",
                        (Mode::WorkspaceOnly, ShellNetwork::Off) => "workspace-only-offline",
                        (Mode::Workspace, _) => "workspace-loopback",
                        _ => "workspace-only-loopback",
                    };
                    support.failures.push((key, reason));
                }
            }
        }
        // 两种隔离网络使用相同的 Landlock 域外套接字策略。
        if support.offline_modes.contains(&mode) || support.loopback_modes.contains(&mode) {
            support.record(mode, false, applied);
        }
        if mode == Mode::Workspace {
            // 兼容性检查不决定普通命令能否执行。
            support.nested_workspace = Some(probe(
                mode,
                ShellNetwork::Open,
                Check::Nested,
                applied,
                None,
            ));
            match probe(mode, ShellNetwork::Open, Check::Pty, applied, None) {
                Ok(()) => support.pty_modes.push((mode, ShellNetwork::Open)),
                Err(reason) => support.failures.push(("pty", reason)),
            }
            match probe(mode, ShellNetwork::Open, Check::Overlay, applied, None) {
                Ok(()) => support.home_overlay = true,
                Err(reason) => support.failures.push(("home_overlay", reason)),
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
            let applied = if support.profile(mode, true) != Default::default() {
                abi
            } else {
                0
            };
            if let Err(reason) = probe(mode, ShellNetwork::Open, Check::Shell, applied, limits) {
                support
                    .failures
                    .push((super::limits_key(mode), format!("systemd-run: {reason}")));
            }
        }
    }
    support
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
    policy.landlock_abi = abi;
    if check == Check::Overlay && super::mounts::overlay_home(&policy).is_none() {
        return Err("HOME unavailable".into());
    }
    // 在独立子进程中验证写打开，不能仅凭 ABI 查询或创建规则成功就宣称可用。
    let script = if mode == Mode::Landlock {
        "test -r ../deny-probe && ! ( : >> ../deny-probe ) && : > ./allow-probe"
    } else if network == ShellNetwork::Loopback {
        // 读取当前 PID 命名空间的 procfs；不向外网发包，也不依赖 ip、Python 等可选工具。
        r#"seen=0
        while read -r dev rest; do
            case "$dev" in lo:) seen=1 ;; *:) exit 1 ;; esac
        done < /proc/net/dev
        test "$seen" = 1 || exit 1
        while read -r row; do
            case "$row" in *127.0.0.1) : > ./allow-probe; break ;; esac
        done < /proc/net/fib_trie"#
    } else if check == Check::Pty {
        "test -t 0 && test -t 1 && : > ./allow-probe"
    } else {
        ": > ./allow-probe"
    };
    let base = workspace.path().join("project");
    std::fs::create_dir(&base).map_err(|e| e.to_string())?;
    if mode == Mode::Landlock {
        std::fs::File::create(workspace.path().join("deny-probe")).map_err(|e| e.to_string())?;
    }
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
    let status = result.inspect_err(|_| {
        // 探针使用独立进程组；失败时不保留命名空间或 Worker。
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
    })?;
    if !status.success() {
        // 只返回可操作的原因，避免把底层程序名和宿主路径带进权限菜单。
        let mut detail = Vec::new();
        stderr.rewind().map_err(err)?;
        stderr.take(1024).read_to_end(&mut detail).map_err(err)?;
        let detail = String::from_utf8_lossy(&detail);
        let reason = if detail.contains("ENOSPC") && detail.contains("namespace") {
            "system namespace limit reached"
        } else if detail.contains("Operation not permitted") || detail.contains("Permission denied")
        {
            "system denied isolation setup"
        } else {
            "sandbox probe failed"
        };
        return Err(format!("{reason} ({status})"));
    }
    let mut data = Vec::new();
    stdout.rewind().map_err(err)?;
    stdout.take(65536).read_to_end(&mut data).map_err(err)?;
    Ok(data)
}

#[cfg(test)]
#[test]
fn kernel_launch_after_executable_replacement() {
    use std::fs;

    let Some(bin) = std::env::var_os("MOC_TEST_BIN") else {
        return;
    };
    let Ok(abi @ 3..) = rules::abi() else { return };
    // 启动器在进程内只登记一次，替换测试不能与其他测试共用这份句柄。
    if std::env::var_os("MOC_TEST_REPLACE_LAUNCHER").is_none() {
        // 只用基础隔离判断平台能力，不能把启动器本身的失败当作不支持。
        if !launch::bwrap().is_ok_and(|runner| runner.bind_fd)
            || probe(Mode::Workspace, ShellNetwork::Open, Check::Shell, 0, None).is_err()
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
    probe(Mode::Workspace, ShellNetwork::Open, Check::Shell, abi, None).expect("替换前启动");
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, b"").unwrap();
    fs::rename(replacement, installed).unwrap();
    probe(Mode::Workspace, ShellNetwork::Open, Check::Shell, abi, None)
        .expect("替换后仍能启动原版本");
}
