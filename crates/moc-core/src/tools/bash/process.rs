//! 管道和 PTY 进程共用的完成句柄。转为后台任务只转移所有权，不会重置 monitored 超时。

use super::group::GRACEFUL_STOP_TIMEOUT;
use super::{BashArgs, JobLog, ProcessExit, ProcessGroup, ToolError};
use crate::limits::BashLimits;
#[cfg(unix)]
use crate::sandbox::WrappedCommand;
#[cfg(target_os = "linux")]
use crate::sandbox::linux::Launch;
#[cfg(any(target_os = "macos", windows))]
use crate::sandbox::native::Launch;
use crate::sandbox::{SandboxPolicy, wrap_command};
use futures_util::future::BoxFuture;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};
use tokio_util::sync::CancellationToken;

/// 子进程退出后等管道或 PTY 读写完成的时限。超时就放弃读写并回收任务，免得逃出
/// 进程组的子孙进程一直占着文件描述符，导致并发名额无法释放。
const DRAIN_GRACE: Duration = Duration::from_secs(2);

pub(crate) struct Process {
    pub pid: Option<u32>,
    pub group: ProcessGroup,
    pub started_at: std::time::Instant,
    pub completion: BoxFuture<'static, Result<ProcessExit, ToolError>>,
}

#[cfg(all(test, any(target_os = "macos", windows)))]
mod native_tests;

impl Process {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn(
        args: BashArgs,
        shell: crate::shell::ShellChoice,
        cwd: PathBuf,
        timeout: Option<Duration>,
        log: JobLog,
        policy: SandboxPolicy,
        limits: Option<BashLimits>,
    ) -> Result<Self, ToolError> {
        Self::spawn_with_graces(
            args,
            shell,
            cwd,
            timeout,
            log,
            policy,
            limits,
            DRAIN_GRACE,
            GRACEFUL_STOP_TIMEOUT,
        )
        .await
    }

    /// 排空宽限按调用注入：测试构造短宽限的进程，不碰全局态，并行测试互不干扰。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn_with_drain_grace(
        args: BashArgs,
        shell: crate::shell::ShellChoice,
        cwd: PathBuf,
        timeout: Option<Duration>,
        log: JobLog,
        policy: SandboxPolicy,
        limits: Option<BashLimits>,
        drain_grace: Duration,
    ) -> Result<Self, ToolError> {
        Self::spawn_with_graces(
            args,
            shell,
            cwd,
            timeout,
            log,
            policy,
            limits,
            drain_grace,
            GRACEFUL_STOP_TIMEOUT,
        )
        .await
    }

    /// 排空与优雅停止宽限按调用注入，供单测注入短宽限且保持并行隔离。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn_with_graces(
        args: BashArgs,
        shell: crate::shell::ShellChoice,
        cwd: PathBuf,
        timeout: Option<Duration>,
        log: JobLog,
        policy: SandboxPolicy,
        limits: Option<BashLimits>,
        drain_grace: Duration,
        graceful_stop_timeout: Duration,
    ) -> Result<Self, ToolError> {
        #[cfg(any(target_os = "macos", windows))]
        if !policy.mode.is_unsandboxed() && args.pty.unwrap_or(false) {
            let support = crate::sandbox::detect();
            if !support.pty_modes.contains(&(policy.mode, policy.network)) {
                let key = format!("{}-pty", policy.network.probe_key(policy.mode));
                let reason = support
                    .failure(&key)
                    .or_else(|| support.workspace_failure(policy.mode, policy.network))
                    .unwrap_or("no terminal probe result");
                return Err(ToolError::new(
                    "E_SANDBOX_UNAVAILABLE",
                    format!("{key}: {reason}. Use a non-interactive command without PTY."),
                ));
            }
        }
        if args.pty.unwrap_or(false) {
            Self::pty(
                args,
                shell,
                cwd,
                timeout,
                log,
                policy,
                limits,
                drain_grace,
                graceful_stop_timeout,
            )
            .await
        } else {
            let cancel = CancellationToken::new();
            let guard = cancel.clone().drop_guard();
            let spawn = move || {
                Self::pipe(
                    args,
                    &shell,
                    cwd,
                    timeout,
                    log,
                    policy,
                    limits,
                    drain_grace,
                    graceful_stop_timeout,
                    &cancel,
                )
            };
            // 文件系统重验和启动握手不能阻塞 Tokio 工作线程。
            let result = tokio::task::spawn_blocking(spawn)
                .await
                .map_err(|e| ToolError::new("E_BASH_SPAWN", e.to_string()))?;
            guard.disarm();
            result
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pipe(
        args: BashArgs,
        shell: &crate::shell::ShellChoice,
        cwd: PathBuf,
        timeout: Option<Duration>,
        log: JobLog,
        policy: SandboxPolicy,
        limits: Option<BashLimits>,
        drain_grace: Duration,
        graceful_stop_timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Self, ToolError> {
        let mut wrapped = wrap_command(shell, &args.command, &cwd, &policy)?;
        let keepalive = (wrapped.scratch.take(), wrapped.overlay_work.take());
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let mut sandbox = None;
        let mut command = if policy.mode.is_unsandboxed() {
            let (program, argv) = crate::limits::wrap(wrapped.program, wrapped.args, limits)
                .map_err(|e| ToolError::new("E_BASH_SPAWN", e.to_string()))?;
            let mut command = Command::new(program);
            args.proxy.apply(command.as_std_mut());
            #[cfg(windows)]
            if let Some(path) = shell.bash_tool_path() {
                command.env("PATH", path);
            }
            command
                .current_dir(&cwd)
                .args(argv)
                .envs(args.env.unwrap_or_default())
                .envs(wrapped.envs)
                .env_remove("BASH_ENV")
                .env_remove("ENV");
            command
        } else {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            {
                let (command, setup) = Launch::prepare(
                    wrapped,
                    &cwd,
                    &policy,
                    limits,
                    &args.proxy,
                    args.env.as_ref(),
                )?;
                sandbox = Some(setup);
                Command::from(command)
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            unreachable!()
        };
        command
            .stdin(if args.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        let group = ProcessGroup::for_suspended_spawn(&mut command, limits)?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.as_std_mut().process_group(0);
        }
        let launch = policy.begin_launch()?;
        if cancel.is_cancelled() {
            return Err(ToolError::permission_changed());
        }
        #[cfg(target_os = "linux")]
        let child = crate::sandbox::linux::Launch::spawn_pipe(command, policy.mode);
        #[cfg(not(target_os = "linux"))]
        let child = command.spawn();
        let mut child = child.map_err(|error| {
            let code = if !policy.mode.is_unsandboxed() {
                "E_SANDBOX_UNAVAILABLE"
            } else {
                "E_BASH_SPAWN"
            };
            ToolError::new(code, error.to_string())
        })?;
        drop(launch);
        let pid = child.id();
        #[cfg(windows)]
        {
            let handle = child.raw_handle().ok_or_else(|| {
                ToolError::new(
                    "E_BASH_SPAWN",
                    "cannot obtain the Windows child-process handle",
                )
            })?;
            group.assign_and_resume_suspended_process(handle)?;
        }
        #[cfg(unix)]
        let group = ProcessGroup::new(pid)?;
        #[cfg(target_os = "macos")]
        if sandbox.is_some()
            && let Err(error) = group.track_descendants()
        {
            let _ = child.start_kill();
            let _ = tokio::runtime::Handle::current().block_on(child.wait());
            return Err(error);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if let Some(mut setup) = sandbox
            && let Err(error) = setup.confirm(
                &policy,
                cancel,
                #[cfg(any(target_os = "macos", windows))]
                pid,
            )
        {
            let _ = group.kill_force();
            let _ = tokio::runtime::Handle::current().block_on(child.wait());
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let error = if error.code == "E_SANDBOX_UNAVAILABLE" {
                let mut error = error;
                error.message = tokio::runtime::Handle::current().block_on(
                    crate::sandbox::diagnostics::startup_error(&mut child, error.message),
                );
                error
            } else {
                error
            };
            #[cfg(target_os = "macos")]
            if let Err(cleanup) = group.finish_descendants() {
                tracing::error!(%cleanup, "启动中断后未能确认工作区进程退出");
            }
            return Err(error);
        }
        let completion_group = group.clone();
        let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
        let input = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout 已配置为管道");
        let stderr = child.stderr.take().expect("stderr 已配置为管道");
        let reader_log = log.clone();
        let mut reader = tokio::spawn(async move {
            let write_input = async move {
                if let (Some(mut input), Some(text)) = (input, args.stdin) {
                    match input.write_all(text.as_bytes()).await {
                        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                            return Err(error);
                        }
                        _ => {}
                    }
                }
                Ok::<_, std::io::Error>(())
            };
            let (output, errors, input) = tokio::join!(
                super::super::job::copy_output(stdout, reader_log.clone()),
                super::super::job::copy_output(stderr, reader_log),
                write_input
            );
            // stdout 与 stderr 仍共用原日志；只有纯 stderr 才能核对报错目标。
            let stdout = output?;
            let stderr = errors?;
            input?;
            Ok::<_, std::io::Error>(!stdout && stderr)
        });
        let completion = Box::pin(async move {
            let _keepalive = keepalive;
            let (waited, timed_out) = tokio::select! {
                status = child.wait() => (status, false),
                _ = async {
                    if let Some(deadline) = deadline { tokio::time::sleep_until(deadline).await; }
                    else { std::future::pending::<()>().await; }
                } => {
                    completion_group.kill_force()?;
                    (child.wait().await, true)
                }
                _ = completion_group.wait_graceful_deadline(graceful_stop_timeout) => {
                    completion_group.kill_force()?;
                    (child.wait().await, false)
                }
            };
            let status = match waited {
                Ok(status) => status,
                Err(error) => {
                    reader.abort();
                    return Err(ToolError::new("E_BASH_WAIT", error.to_string()));
                }
            };
            #[cfg(target_os = "macos")]
            let cleanup = completion_group.clone();
            let mut completion_group = Some(completion_group);
            if let Some(group) = completion_group.as_ref() {
                if group.is_graceful() {
                    // 优雅停止期间父进程先退时，保持组句柄存活并等待同组子孙完成清理或到期强杀，
                    // 绝不能提前 drop 触发 ProcessGroupInner::Drop 抢杀。
                    group
                        .wait_graceful_exit_async(graceful_stop_timeout)
                        .await?;
                } else if !timed_out && !group.is_forced_or_reaped() {
                    // 非优雅正常退出保持原有释放顺序：已退净则标记跳过 SIGKILL，否则交由 Drop 回收残留子孙。
                    group.mark_reaped_if_empty();
                    completion_group.take();
                }
            }
            #[cfg(target_os = "macos")]
            tokio::task::spawn_blocking(move || cleanup.finish_descendants())
                .await
                .map_err(|e| ToolError::new("E_BASH_KILL", e.to_string()))??;
            let complete_stderr = match tokio::time::timeout(drain_grace, &mut reader).await {
                Ok(joined) => joined
                    .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?
                    .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?,
                Err(_) => {
                    tracing::warn!("子进程已退出但 stdout 仍被占用，停止读取输出");
                    reader.abort();
                    false
                }
            };
            if let Some(group) = completion_group.take() {
                group.mark_reaped_if_empty();
            }
            log.finish()
                .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?;
            let (tail, intact) = log.diagnostic_tail(complete_stderr);
            Ok(ProcessExit::pipe(
                status,
                timed_out,
                &tail,
                intact,
                limits.is_some_and(BashLimits::has_memory_cap),
            ))
        });
        Ok(Self {
            pid,
            group,
            started_at: std::time::Instant::now(),
            completion,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty(
        args: BashArgs,
        shell: crate::shell::ShellChoice,
        cwd: PathBuf,
        timeout: Option<Duration>,
        log: JobLog,
        policy: SandboxPolicy,
        limits: Option<BashLimits>,
        drain_grace: Duration,
        graceful_stop_timeout: Duration,
    ) -> Result<Self, ToolError> {
        let cancel = CancellationToken::new();
        let cancel_on_drop = cancel.clone().drop_guard();
        let (started, ready) = tokio::sync::oneshot::channel();
        let worker = moc_shared::task::spawn_blocking(move || {
            run_pty(
                args,
                shell,
                cwd,
                timeout,
                log,
                policy,
                limits,
                drain_grace,
                graceful_stop_timeout,
                cancel,
                started,
            )
        });
        let (pid, group) = match ready.await {
            Ok((pid, group)) => (pid, group),
            Err(_) => {
                return match worker.await {
                    Ok(Err(error)) => match error.downcast::<ToolError>() {
                        Ok(error) => Err(error),
                        Err(error) => Err(ToolError::new("E_PTY", error.to_string())),
                    },
                    Err(error) => Err(ToolError::new("E_PTY", error.to_string())),
                    Ok(Ok(_)) => Err(ToolError::new("E_PTY", "PTY did not report startup status")),
                };
            }
        };
        let completion_group = group.clone();
        let completion = Box::pin(async move {
            let _cancel_on_drop = cancel_on_drop;
            let result = worker
                .await
                .map_err(|error| ToolError::new("E_PTY", error.to_string()))?
                .map_err(|error| ToolError::new("E_PTY", error.to_string()));
            drop(completion_group);
            result
        });
        Ok(Self {
            pid,
            group,
            started_at: std::time::Instant::now(),
            completion,
        })
    }
}

/// portable_pty 的 spawn_command 会关闭非标准 FD。只在需要交接 FD 时直接打开同一对 PTY 的从端。
#[cfg(target_os = "linux")]
pub(crate) fn attach_pty(
    command: &mut std::process::Command,
    master: Option<i32>,
) -> std::io::Result<()> {
    use std::os::fd::FromRawFd;
    let master = master.ok_or_else(|| std::io::Error::other("missing PTY fd"))?;
    // TIOCGPTPEER 返回新描述符，避免通过不稳定的 /dev/pts 路径重新查找。
    let fd = unsafe {
        libc::ioctl(
            master,
            libc::TIOCGPTPEER,
            libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let slave = unsafe { std::fs::File::from_raw_fd(fd) };
    configure_terminal(command, slave)
}

#[cfg(target_os = "macos")]
pub(crate) fn attach_pty(
    command: &mut std::process::Command,
    slave: Option<PathBuf>,
) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = slave.ok_or_else(|| std::io::Error::other("missing PTY slave"))?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(path)?;
    configure_terminal(command, file)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn configure_terminal(
    command: &mut std::process::Command,
    slave: std::fs::File,
) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    #[cfg(target_os = "macos")]
    if crate::sandbox::native::delegated() {
        // 代理只转交从端。让受限的实际启动器成为控制终端的会话首进程。
        command.process_group(0);
        return Ok(());
    }
    // fork 后仅执行异步信号安全的会话/终端操作，0 已经指向从端。
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_pty(
    args: BashArgs,
    shell: crate::shell::ShellChoice,
    cwd: PathBuf,
    timeout: Option<Duration>,
    log: JobLog,
    policy: SandboxPolicy,
    limits: Option<BashLimits>,
    drain_grace: Duration,
    graceful_stop_timeout: Duration,
    cancel: CancellationToken,
    started: tokio::sync::oneshot::Sender<(Option<u32>, ProcessGroup)>,
) -> std::io::Result<ProcessExit> {
    // 先校验环境与挂载。无效的请求不应占用终端，或被宿主 openpty 错误掩盖。
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let prepared = if policy.mode.is_unsandboxed() {
        None
    } else {
        let wrapped =
            wrap_command(&shell, &args.command, &cwd, &policy).map_err(std::io::Error::other)?;
        Some(
            Launch::prepare(
                wrapped,
                &cwd,
                &policy,
                limits,
                &args.proxy,
                args.env.as_ref(),
            )
            .map_err(std::io::Error::other)?,
        )
    };
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let shell = &shell;
    let user_env = args.env.clone().unwrap_or_default();
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let mut sandbox = None;
    #[cfg(unix)]
    let mut _pty_keepalive = None;
    #[cfg(windows)]
    let group = ProcessGroup::new_windows(limits).map_err(std::io::Error::other)?;
    let mut child: Box<dyn portable_pty::Child + Send + Sync> = if !policy.mode.is_unsandboxed() {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let (mut command, setup) = prepared.expect("受限 PTY 已校验启动参数");
            #[cfg(target_os = "linux")]
            attach_pty(&mut command, pair.master.as_raw_fd())?;
            #[cfg(target_os = "macos")]
            attach_pty(&mut command, pair.master.tty_name())?;
            sandbox = Some(setup);
            let _launch = policy.begin_launch().map_err(std::io::Error::other)?;
            if cancel.is_cancelled() {
                return Err(std::io::Error::other(ToolError::permission_changed()));
            }
            Box::new(command.spawn().map_err(|error| {
                std::io::Error::other(ToolError::new("E_SANDBOX_UNAVAILABLE", error.to_string()))
            })?)
        }
        #[cfg(windows)]
        {
            let (command, setup) = prepared.expect("受限 PTY 已校验启动参数");
            let builder = crate::sandbox::windows::terminal(&command);
            sandbox = Some(setup);
            let _launch = policy.begin_launch().map_err(std::io::Error::other)?;
            if cancel.is_cancelled() {
                return Err(std::io::Error::other(ToolError::permission_changed()));
            }
            pair.slave
                .spawn_command(builder)
                .map_err(|e| std::io::Error::other(e.to_string()))?
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        unreachable!()
    } else {
        #[cfg(unix)]
        let (program, arguments, sandbox_envs) = {
            let wrapped = wrap_command(shell, &args.command, &cwd, &policy)
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let WrappedCommand {
                program,
                args,
                envs,
                scratch,
                overlay_work,
                ..
            } = wrapped;
            let (program, args) = crate::limits::wrap(program, args, limits)?;
            _pty_keepalive = Some((scratch, overlay_work));
            (program, args, envs)
        };
        #[cfg(windows)]
        let (program, arguments, sandbox_envs): (
            std::ffi::OsString,
            Vec<std::ffi::OsString>,
            Vec<(std::ffi::OsString, std::ffi::OsString)>,
        ) = {
            let (program, arguments) = crate::shell::pty_idle_command(shell);
            (program.into_os_string(), arguments, Vec::new())
        };
        let mut builder = CommandBuilder::new(program);
        for argument in arguments {
            builder.arg(argument);
        }
        builder.cwd(cwd);
        for (name, value) in args.proxy.env() {
            if let Some(value) = value {
                builder.env(name, value);
            } else {
                builder.env_remove(name);
            }
        }
        #[cfg(windows)]
        if matches!(
            shell.kind,
            crate::shell::ShellKind::Bash | crate::shell::ShellKind::GitBash
        ) {
            builder.env("PS1", "");
            if let Some(path) = shell.bash_tool_path() {
                builder.env("PATH", path);
            }
        }
        for (key, value) in user_env {
            builder.env(key, value);
        }
        for (key, value) in sandbox_envs {
            builder.env(key, value);
        }
        builder.env_remove("BASH_ENV");
        builder.env_remove("ENV");
        let _launch = policy.begin_launch().map_err(std::io::Error::other)?;
        pair.slave
            .spawn_command(builder)
            .map_err(|error| std::io::Error::other(error.to_string()))?
    };
    let pid = child.process_id();
    #[cfg(windows)]
    {
        let Some(handle) = portable_pty::Child::as_raw_handle(&*child) else {
            let _ = child.kill();
            return Err(std::io::Error::other(
                "cannot obtain the Windows PTY child-process handle",
            ));
        };
        if let Err(error) = group
            .assign_running_process(handle)
            .map_err(std::io::Error::other)
            .and_then(|_| crate::sandbox::windows::initialize_terminal(&mut writer))
        {
            let _ = child.kill();
            return Err(error);
        }
    }
    #[cfg(unix)]
    let group = ProcessGroup::new(pid).map_err(|error| std::io::Error::other(error.to_string()))?;
    #[cfg(target_os = "macos")]
    if sandbox.is_some()
        && let Err(error) = group.track_descendants()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::Error::other(error));
    }
    drop(pair.slave);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if let Some(setup) = sandbox.as_mut()
        && let Err(error) = setup.confirm(
            &policy,
            &cancel,
            #[cfg(any(target_os = "macos", windows))]
            pid,
        )
    {
        let _ = group.kill_force();
        let _ = child.wait();
        #[cfg(target_os = "macos")]
        if let Err(cleanup) = group.finish_descendants() {
            tracing::error!(%cleanup, "启动中断后未能确认工作区终端退出");
        }
        return Err(std::io::Error::other(error));
    }
    #[cfg(windows)]
    if args.command.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows shell commands cannot contain NUL bytes",
        ));
    }
    #[cfg(unix)]
    let input = args.stdin.unwrap_or_default().into_bytes();
    #[cfg(windows)]
    let input = if policy.mode.is_unsandboxed() {
        crate::shell::pty_input(shell, &args.command, args.stdin.as_deref())
    } else {
        args.stdin.unwrap_or_default().into_bytes()
    };
    // ConPTY 关闭输入端会向仍在运行的进程发送关闭事件。保留写端直到子进程退出。
    #[cfg(windows)]
    let writer_thread = std::thread::spawn(move || writer.write_all(&input).map(|_| writer));
    #[cfg(unix)]
    let writer_thread = std::thread::spawn(move || writer.write_all(&input));
    let began = std::time::Instant::now();
    let _ = started.send((pid, group.clone()));
    let reader_log = log.clone();
    let reader_thread = std::thread::spawn(move || -> std::io::Result<()> {
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                return Ok(());
            }
            reader_log.append(&buffer[..count])?;
        }
    });
    let mut timed_out = false;
    let waited = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Err(error) => break Err(error),
            Ok(None) => {}
        }
        timed_out = timeout.is_some_and(|limit| began.elapsed() >= limit);
        if timed_out || cancel.is_cancelled() {
            break group
                .kill_force()
                .map_err(std::io::Error::other)
                .and_then(|()| child.wait());
        }
        if group.graceful_expired(graceful_stop_timeout) {
            break group
                .kill_force()
                .map_err(std::io::Error::other)
                .and_then(|()| child.wait());
        }
        let mut sleep_for = Duration::from_millis(20);
        if let Some(limit) = timeout {
            sleep_for = sleep_for.min(limit.saturating_sub(began.elapsed()));
        }
        if let Some(remaining) = group.graceful_remaining(graceful_stop_timeout) {
            sleep_for = sleep_for.min(remaining);
        }
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
    };
    if waited.is_ok() && !cancel.is_cancelled() && group.is_graceful() {
        // 优雅停止期间父进程先退时，在排空输出与释放进程组前等待同组子孙退净或宽限到期强杀。
        group
            .wait_graceful_exit_blocking(graceful_stop_timeout, &cancel)
            .map_err(std::io::Error::other)?;
    }
    #[cfg(target_os = "macos")]
    group.finish_descendants().map_err(std::io::Error::other)?;
    // 读写共用一个排空期限；无人读取 stdin 时，写线程也可能一直阻塞。
    let drain_deadline = std::time::Instant::now() + drain_grace;
    while !reader_thread.is_finished() || !writer_thread.is_finished() {
        let remaining = drain_deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
    // 只在此处定稿；放弃 join 后读线程即使收到迟到输出，也不会改写日志。
    // 读写端为独立 fd，外部无法取消阻塞 read，也杀不到逃逸进程组的子孙；
    // 放弃 join 可能泄漏仍持有 PTY fd 和 JobLog 的读线程，但任务名额可回收，优于原来的永久挂死。
    log.finish()?;
    if writer_thread.is_finished() {
        let _ = writer_thread.join();
    } else {
        tracing::warn!("子进程已退出但 PTY 输入仍阻塞，放弃等待写线程");
    }
    if reader_thread.is_finished() {
        reader_thread
            .join()
            .map_err(|_| std::io::Error::other("PTY output thread exited unexpectedly"))??;
    } else {
        tracing::warn!("子进程已退出但 PTY 输出仍被占用，放弃等待读线程");
    }
    let status = waited?;
    group.mark_reaped_if_empty();
    let (tail, _) = log.diagnostic_tail(false);
    Ok(ProcessExit::pty(
        status,
        timed_out,
        &tail,
        limits.is_some_and(BashLimits::has_memory_cap),
    ))
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use crate::config::{OnDenied, ResolvedSandboxConfig};
    use crate::sandbox::{SandboxGrants, SandboxPolicy, SandboxScratch};
    use std::fs;
    use std::sync::Arc;

    #[cfg(target_os = "linux")]
    mod linux {
        include!("linux_tests.rs");
    }
    #[cfg(target_os = "macos")]
    mod macos {
        include!("process/macos_tests.rs");
    }

    fn bash_args(command: &str) -> BashArgs {
        BashArgs {
            description: Some(format!("Run `{command}`")),
            command: command.to_owned(),
            cwd: None,
            env: None,
            proxy: Default::default(),
            timeout_secs: Some(5),
            lifecycle: Some(crate::tools::bash::BashLifecycle::Monitored),
            pty: Some(false),
            stdin: None,
            asynchronous: false,
            sandbox_permissions: None,
            additional_directory: None,
            additional_directories: None,
            justification: None,
            force_bash: false,
        }
    }
    fn test_shell() -> crate::shell::ShellChoice {
        crate::shell::detect()
            .expect("测试环境必须有 shell")
            .clone()
    }

    async fn test_log(path: PathBuf) -> JobLog {
        JobLog::create(path, 1024).expect("创建测试日志")
    }

    fn policy(mode: moc_protocol::SessionPermission, workspace: &std::path::Path) -> SandboxPolicy {
        policy_with(mode, workspace, false)
    }

    fn policy_with(
        mode: moc_protocol::SessionPermission,
        workspace: &std::path::Path,
        overlay_home: bool,
    ) -> SandboxPolicy {
        let config = ResolvedSandboxConfig {
            default_mode: mode,
            network: true,
            external_network: true,
            on_denied: OnDenied::Ask,
            allow_unsandboxed: true,
            overlay_home,
            host: Default::default(),
            allowed_read_dirs: Vec::new(),
            allowed_dirs: Vec::new(),
            allowed_commands: Vec::new(),
            extra_read_paths: Vec::new(),
            extra_write_paths: Vec::new(),
            deny_read_paths: Vec::new(),
            deny_write_paths: Vec::new(),
        };
        let scratch = (mode != moc_protocol::SessionPermission::Full)
            .then(|| Arc::new(SandboxScratch::new().expect("scratch")));
        SandboxPolicy::new(
            mode,
            workspace.to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            scratch,
        )
    }

    #[tokio::test]
    async fn read_only_agent_shell_uses_private_scratch_when_sharing_is_off() {
        use moc_protocol::SessionPermission::{Workspace, WorkspaceOnly};
        let support = crate::sandbox::detect();
        for mode in [Workspace, WorkspaceOnly] {
            if !support.supports(mode) {
                eprintln!("跳过不可用后端 {mode:?}");
                continue;
            }
            let root = tempfile::tempdir().unwrap();
            let work = root.path().join("project");
            fs::create_dir(&work).unwrap();
            fs::write(work.join("file"), "original").unwrap();
            fs::write(root.path().join("external"), "external").unwrap();
            std::os::unix::fs::symlink("../external", work.join("link")).unwrap();
            let mut p = policy_with(mode, &work, true);
            p.landlock = support.profile(mode, p.network);
            p.extra_write.push(root.path().canonicalize().unwrap());
            p.restrict_writes(None);
            let script = r#"test "$(cat file)" = original || exit 11
                printf ok > "$TMPDIR/check" && test "$(cat "$TMPDIR/check")" = ok || exit 12
                ( : > created ) && exit 13
                ( : > file ) && exit 14
                sh -c 'echo leak > link' && exit 15
                mv file renamed && exit 16
                rm file && exit 17
                exit 0"#;
            for pty in [false, true] {
                if pty && !support.pty_modes.contains(&(mode, p.network)) {
                    continue;
                }
                let mut args = bash_args(script);
                args.pty = Some(pty);
                let log = test_log(root.path().join(format!("{pty}.log"))).await;
                let process = Process::spawn(
                    args,
                    test_shell(),
                    work.clone(),
                    Some(Duration::from_secs(5)),
                    log,
                    p.clone(),
                    None,
                )
                .await
                .unwrap();
                let status = process.completion.await.unwrap();
                assert_eq!(status.code(), Some(0), "{mode:?} pty={pty}");
                assert_eq!(fs::read_to_string(work.join("file")).unwrap(), "original");
                assert_eq!(
                    fs::read_to_string(root.path().join("external")).unwrap(),
                    "external"
                );
                assert!(!work.join("created").exists());
            }
            p.read_only = false;
            p.overlay_home = false;
            let log = test_log(root.path().join("control.log")).await;
            let process = Process::spawn(
                bash_args("echo ok > created"),
                test_shell(),
                work.clone(),
                Some(Duration::from_secs(5)),
                log,
                p,
                None,
            )
            .await
            .unwrap();
            assert_eq!(process.completion.await.unwrap().code(), Some(0));
            assert!(work.join("created").is_file());
        }
    }
    #[tokio::test]
    async fn workspace_shell_writes_workspace_but_not_external_paths() {
        if !crate::sandbox::detect().supports(moc_protocol::SessionPermission::Workspace) {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let marker = directory.path().join("marker");
        fs::write(&marker, "keep").expect("写入 marker");
        let path = directory.path().join("workspace.log");
        let log = test_log(path).await;
        let process = Process::spawn(
            bash_args("printf x > workspace-marker"),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy(moc_protocol::SessionPermission::Workspace, directory.path()),
            None,
        )
        .await
        .expect("启动 workspace shell");
        let result = process.completion.await.expect("等待 workspace shell");
        assert_eq!(result.code(), Some(0));
        assert_eq!(
            fs::read_to_string(directory.path().join("workspace-marker"))
                .expect("读取 workspace marker"),
            "x"
        );

        let external =
            std::path::PathBuf::from(format!("/moc-external-marker-{}", std::process::id()));
        let path = directory.path().join("external.log");
        let log = test_log(path).await;
        let process = Process::spawn(
            bash_args(&format!("printf x > {}", external.display())),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy(moc_protocol::SessionPermission::Workspace, directory.path()),
            None,
        )
        .await
        .expect("启动 external shell");
        let result = process.completion.await.expect("等待 external shell");
        assert_ne!(result.code(), Some(0));
        assert!(result.denial.is_some());
        assert!(!external.exists(), "沙盒不能写入工作区外");
    }

    #[tokio::test]
    async fn denied_file_writes_fail_instead_of_being_discarded() {
        if !crate::sandbox::detect().supports(moc_protocol::SessionPermission::Workspace) {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let denied = directory.path().join("denied.txt");
        fs::write(&denied, "keep").expect("写入 denied");
        let config = ResolvedSandboxConfig {
            default_mode: moc_protocol::SessionPermission::Workspace,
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
            deny_write_paths: vec![std::fs::canonicalize(&denied).expect("canonical denied")],
        };
        let policy = SandboxPolicy::new(
            moc_protocol::SessionPermission::Workspace,
            directory.path().to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let log = test_log(directory.path().join("denied.log")).await;
        let process = Process::spawn(
            bash_args(&format!("printf overwritten > {}", denied.display())),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy,
            None,
        )
        .await
        .expect("启动 deny shell");
        let result = process.completion.await.expect("等待 deny shell");
        assert_ne!(result.code(), Some(0), "deny_write 必须让写入失败");
        assert_eq!(
            fs::read_to_string(&denied).expect("读取 denied"),
            "keep",
            "deny_write 不能把内容写丢"
        );
    }

    #[tokio::test]
    async fn denied_directory_writes_fail() {
        if !crate::sandbox::detect().supports(moc_protocol::SessionPermission::Workspace) {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let denied = directory.path().join("denied-dir");
        fs::create_dir(&denied).expect("创建 denied 目录");
        let config = ResolvedSandboxConfig {
            default_mode: moc_protocol::SessionPermission::Workspace,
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
            deny_write_paths: vec![std::fs::canonicalize(&denied).expect("canonical denied")],
        };
        let policy = SandboxPolicy::new(
            moc_protocol::SessionPermission::Workspace,
            directory.path().to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let log = test_log(directory.path().join("denied-dir.log")).await;
        let process = Process::spawn(
            bash_args(&format!("printf x > {}/new-file", denied.display())),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy,
            None,
        )
        .await
        .expect("启动 deny dir shell");
        let result = process.completion.await.expect("等待 deny dir shell");
        assert_ne!(result.code(), Some(0), "deny_write 目录必须让写入失败");
        assert!(!denied.join("new-file").exists(), "deny 目录不能写丢文件");
    }

    #[tokio::test]
    async fn denied_read_directory_is_empty() {
        if !crate::sandbox::detect().supports(moc_protocol::SessionPermission::Workspace) {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let denied = directory.path().join("denied-dir");
        fs::create_dir(&denied).expect("创建 denied 目录");
        fs::write(denied.join("secret"), "secret").expect("写入 secret");
        let config = ResolvedSandboxConfig {
            default_mode: moc_protocol::SessionPermission::Workspace,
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
            deny_read_paths: vec![std::fs::canonicalize(&denied).expect("canonical denied")],
            deny_write_paths: Vec::new(),
        };
        let policy = SandboxPolicy::new(
            moc_protocol::SessionPermission::Workspace,
            directory.path().to_path_buf(),
            &config,
            &SandboxGrants::default(),
            &SandboxGrants::default(),
            Some(Arc::new(SandboxScratch::new().expect("scratch"))),
        );
        let log = test_log(directory.path().join("denied-read.log")).await;
        // 两平台拒读形态不同：Linux 把被拒目录遮蔽成空视图（ls 成功但无输出，
        // 文件被空占位遮蔽），macOS Seatbelt 直接拒（ls/cat 失败）。两者
        // stdout 均为空，因此断言「无输出」而非「非零退出」才跨平台一致。
        // 也不用 `test -e`：zsh 的存在性检查走 access(F_OK)，Seatbelt 拦不住。
        let process = Process::spawn(
            bash_args(&format!(
                "test -z \"$(ls {} 2>/dev/null)\" && test -z \"$(cat {}/secret 2>/dev/null)\"",
                denied.display(),
                denied.display()
            )),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy,
            None,
        )
        .await
        .expect("启动 deny read shell");
        let result = process.completion.await.expect("等待 deny read shell");
        assert_eq!(result.code(), Some(0), "deny_read 目录必须为空");
    }

    #[tokio::test]
    async fn workspace_overlay_writes_home_in_sandbox_not_host() {
        let support = crate::sandbox::detect();
        if !support.supports(moc_protocol::SessionPermission::Workspace) || !support.home_overlay {
            return;
        }
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        if !home.is_dir() {
            return;
        }
        let name = format!(".moc-overlay-test-{}", std::process::id());
        let host_path = home.join(&name);
        if host_path.exists() {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let log = test_log(directory.path().join("overlay.log")).await;
        let command = format!(r#"printf x > "$HOME/{name}" && cat "$HOME/{name}""#);
        let process = Process::spawn(
            bash_args(&command),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy_with(
                moc_protocol::SessionPermission::Workspace,
                directory.path(),
                true,
            ),
            None,
        )
        .await
        .expect("启动 overlay shell");
        let result = process.completion.await.expect("等待 overlay shell");
        let host_exists = host_path.exists();
        if host_exists {
            let _ = fs::remove_file(&host_path);
        }
        assert_eq!(result.code(), Some(0));
        assert!(!host_exists, "overlay 写入不能落到宿主 HOME");
    }

    #[tokio::test]
    async fn workspace_only_hides_host_home() {
        if !crate::sandbox::detect().supports(moc_protocol::SessionPermission::WorkspaceOnly) {
            return;
        }
        // 使用独立的宿主临时目录，避免测试依赖 HOME 可写。WorkspaceOnly 会把
        // 沙盒自己的临时目录挂载到 /tmp，因此这个宿主文件在沙盒内不可见。
        let marker_dir = tempfile::tempdir().expect("宿主临时目录");
        let marker = marker_dir
            .path()
            .join(format!(".moc-hidden-test-{}", std::process::id()));
        fs::write(&marker, "hidden").expect("写入宿主 marker");
        let directory = tempfile::tempdir().expect("临时目录");
        let log = test_log(directory.path().join("hidden.log")).await;
        let process = Process::spawn(
            bash_args(&format!("cat {}", marker.display())),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy(
                moc_protocol::SessionPermission::WorkspaceOnly,
                directory.path(),
            ),
            None,
        )
        .await
        .expect("启动 workspace-only shell");
        let result = process.completion.await.expect("等待 workspace-only shell");
        let host_marker_still_there = marker.exists();
        let _ = fs::remove_file(&marker);
        assert_ne!(result.code(), Some(0), "workspace-only 不能读宿主 HOME");
        assert!(host_marker_still_there, "宿主文件不能被沙盒删除或改写");
    }

    #[tokio::test]
    async fn lingering_grandchild_does_not_stall_completion() {
        // 宽限缩到 10ms：孙子占着 stdout 时必须被放弃，而不是真实等 2s。
        let directory = tempfile::tempdir().expect("临时目录");
        let log = test_log(directory.path().join("drain.log")).await;
        let process = Process::spawn_with_drain_grace(
            bash_args("sleep 20 & echo done"),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(60)),
            log,
            policy(moc_protocol::SessionPermission::Full, directory.path()),
            None,
            Duration::from_millis(10),
        )
        .await
        .expect("启动 shell");
        let result = tokio::time::timeout(Duration::from_secs(6), process.completion)
            .await
            .expect("占着 stdout 的子孙进程不能让任务永远无法回收")
            .expect("等待 shell");
        assert_eq!(result.code(), Some(0));
    }

    #[tokio::test]
    async fn lingering_pty_grandchild_does_not_stall_completion() {
        // macOS 上会话首进程退出会让 master 立即 EOF，无法复现阻塞，因此本测试主要在 Linux CI 生效。
        let directory = tempfile::tempdir().expect("临时目录");
        let log = test_log(directory.path().join("pty-drain.log")).await;
        // 忽略挂断信号，让后台进程在 shell 退出后继续持有 PTY slave。
        let mut args = bash_args("trap '' HUP; sleep 20 & printf done");
        args.pty = Some(true);
        let process = Process::spawn_with_drain_grace(
            args,
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(1)),
            log.clone(),
            policy(moc_protocol::SessionPermission::Full, directory.path()),
            None,
            Duration::from_millis(10),
        )
        .await
        .expect("启动 PTY shell");
        let result = tokio::time::timeout(Duration::from_secs(6), process.completion).await;
        let seen = log.bytes_seen();
        log.append(b"late output").expect("追加迟到输出");
        let finished = log.bytes_seen() == seen;
        // 超时失败时也先回收后台进程，让阻塞线程退出，避免测试运行时等待它们。
        process.group.kill_force().expect("回收测试进程组");
        let result = result
            .expect("占着 PTY 的子孙进程不能让任务永远无法回收")
            .expect("等待 PTY shell");
        assert_eq!(result.code(), Some(0));
        assert!(!result.timed_out);
        assert!(finished, "任务返回前必须定稿日志");
        let text = fs::read(log.path()).expect("读取日志");
        assert!(String::from_utf8_lossy(&text).contains("done"));
    }

    #[tokio::test]
    async fn bash_env_is_not_sourced() {
        let directory = tempfile::tempdir().expect("临时目录");
        let marker = directory.path().join("bash-env-ran");
        let script = directory.path().join("env.sh");
        std::fs::write(&script, format!("touch {}\n", marker.display())).expect("写入 BASH_ENV");
        let mut args = bash_args("printf ok");
        args.env = Some(std::collections::BTreeMap::from([(
            "BASH_ENV".to_owned(),
            script.display().to_string(),
        )]));
        let log = test_log(directory.path().join("env.log")).await;
        let process = Process::spawn(
            args,
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(5)),
            log,
            policy(moc_protocol::SessionPermission::Full, directory.path()),
            None,
        )
        .await
        .expect("启动 shell");
        let result = process.completion.await.expect("等待 shell");
        assert_eq!(result.code(), Some(0));
        assert!(!marker.exists(), "BASH_ENV 不应被执行");
    }

    #[tokio::test]
    async fn bash_proxy_reaches_pipe_and_pty_before_explicit_env() {
        let directory = tempfile::tempdir().unwrap();
        for pty in [false, true] {
            let mut args = bash_args(
                r#"test "$HTTP_PROXY" = http://proxy.test:8080 && test "$https_proxy" = http://proxy.test:8080 && test "$ALL_PROXY" = override"#,
            );
            args.pty = Some(pty);
            args.proxy = moc_network::Route::parse("http://proxy.test:8080", "").unwrap();
            args.env = Some(std::collections::BTreeMap::from([(
                "ALL_PROXY".into(),
                "override".into(),
            )]));
            let process = Process::spawn(
                args,
                test_shell(),
                directory.path().to_owned(),
                Some(Duration::from_secs(5)),
                test_log(directory.path().join(format!("proxy-{pty}.log"))).await,
                policy(moc_protocol::SessionPermission::Full, directory.path()),
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                process.completion.await.unwrap().code(),
                Some(0),
                "pty={pty}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cpu_limit_reaches_the_shell() {
        if !crate::limits::support().available {
            return;
        }
        let directory = tempfile::tempdir().expect("临时目录");
        let log = test_log(directory.path().join("limits.log")).await;
        let limits = crate::limits::BashLimits {
            cpu_cores: 1,
            memory_high_bytes: 0,
            memory_max_bytes: 0,
            memory_total_bytes: 0,
            memory_swap_bytes: 0,
        };
        let process = Process::spawn(
            bash_args("IFS=: read -r _ _ cgroup_path < /proc/self/cgroup; read quota period < \"/sys/fs/cgroup${cgroup_path}/cpu.max\"; printf 'CPU_QUOTA=%s CPU_PERIOD=%s' \"$quota\" \"$period\""),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(10)),
            log.clone(),
            policy(moc_protocol::SessionPermission::Full, directory.path()),
            Some(limits),
        )
        .await
        .expect("启动受限 shell");
        let result = process.completion.await.expect("等待受限 shell");
        let (text, _) = log.read_tail(10).expect("读取输出");
        assert_eq!(result.code(), Some(0), "log: {text}");
        assert!(
            text.contains("CPU_QUOTA=100000 CPU_PERIOD=100000"),
            "实际 CPU 配额：{text}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn limited_shell_preserves_variables_and_ignores_payload_launcher_paths() {
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;

        if !crate::limits::support().available {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("fake-launcher-ran");
        let fake = directory.path().join("systemd-run");
        fs::write(
            &fake,
            format!("#!/bin/sh\nprintf wrong > '{}'\nexit 0\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let limits = BashLimits {
            cpu_cores: 1,
            memory_high_bytes: 0,
            memory_max_bytes: 0,
            memory_total_bytes: 0,
            memory_swap_bytes: 0,
        };
        for pty in [false, true] {
            for path in [directory.path().display().to_string(), String::new()] {
                let mut args = bash_args(
                    "v=hello; printf 'VALUE=%s\\n' \"${v}\"; IFS=: read -r _ _ cgroup_path < /proc/self/cgroup; read quota period < \"/sys/fs/cgroup${cgroup_path}/cpu.max\"; printf 'CPU_QUOTA=%s CPU_PERIOD=%s' \"$quota\" \"$period\"",
                );
                args.pty = Some(pty);
                args.env = Some(BTreeMap::from([("PATH".into(), path)]));
                let log = test_log(
                    directory
                        .path()
                        .join(format!("launcher-{pty}-{}.log", crate::ids::entry_id())),
                )
                .await;
                let process = Process::spawn(
                    args,
                    test_shell(),
                    directory.path().to_owned(),
                    Some(Duration::from_secs(10)),
                    log.clone(),
                    policy(moc_protocol::SessionPermission::Full, directory.path()),
                    Some(limits),
                )
                .await
                .unwrap();
                let result = process.completion.await.unwrap();
                let (text, _) = log.read_tail(10).unwrap();
                assert_eq!(result.code(), Some(0), "{text}");
                assert!(text.contains("VALUE=hello"), "{text}");
                assert!(
                    text.contains("CPU_QUOTA=100000 CPU_PERIOD=100000"),
                    "实际 CPU 配额：{text}"
                );
                assert!(!marker.exists());
            }
        }
    }

    async fn wait_for_file(path: &std::path::Path, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        while !path.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "等待标记文件超时：{}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn graceful_stop_waits_for_grandchild_cleanup_without_drop_kill() {
        let directory = tempfile::tempdir().expect("临时目录");
        for pty in [false, true] {
            let ready = directory.path().join(format!("ready-{pty}"));
            let cleaned = directory.path().join(format!("cleaned-{pty}"));
            let log = test_log(directory.path().join(format!("graceful-clean-{pty}.log"))).await;
            // 父 shell 收到 SIGTERM 立即退出，后台子进程捕获 SIGTERM 在延迟后写清理文件再退出。
            let command = format!(
                "(trap '' HUP; trap 'trap \"\" TERM; sleep 0.15; printf ok > \"{cleaned}\"; exit 0' TERM; printf ready > \"{ready}\"; sleep 20 & wait) & trap 'exit 0' TERM; sleep 20 & wait",
                cleaned = cleaned.display(),
                ready = ready.display(),
            );
            let mut args = bash_args(&command);
            args.pty = Some(pty);
            let Process {
                group, completion, ..
            } = Process::spawn_with_graces(
                args,
                test_shell(),
                directory.path().to_owned(),
                Some(Duration::from_secs(30)),
                log,
                policy(moc_protocol::SessionPermission::Full, directory.path()),
                None,
                Duration::from_secs(1),
                Duration::from_secs(3),
            )
            .await
            .expect("启动优雅停止测试进程");

            wait_for_file(&ready, Duration::from_secs(5)).await;
            let stopped_at = std::time::Instant::now();
            group.terminate_graceful().expect("发送优雅停止信号");
            // 故意立刻释放外部唯一一份 ProcessGroup，验证父进程先退时 Drop 绝不抢杀收尾子孙。
            drop(group);

            let result = tokio::time::timeout(Duration::from_secs(5), completion)
                .await
                .expect("优雅停止不能卡死")
                .expect("等待进程完成");
            assert!(!result.timed_out);
            assert_eq!(
                fs::read_to_string(&cleaned).expect("子孙清理文件必须已完整写入"),
                "ok",
                "pty={pty}"
            );
            assert!(
                stopped_at.elapsed() < Duration::from_secs(2),
                "进程组退净后应立即返回，不该硬等满 3s 宽限（pty={pty}，实际耗时 {:?}）",
                stopped_at.elapsed()
            );
        }
    }

    #[tokio::test]
    async fn graceful_stop_forces_sigkill_after_grace_when_sigterm_ignored() {
        let directory = tempfile::tempdir().expect("临时目录");
        for pty in [false, true] {
            let ready = directory.path().join(format!("ignore-ready-{pty}"));
            let log = test_log(directory.path().join(format!("graceful-ignore-{pty}.log"))).await;
            let command = format!(
                "trap '' TERM; printf ready > \"{ready}\"; sleep 20; true",
                ready = ready.display(),
            );
            let mut args = bash_args(&command);
            args.pty = Some(pty);
            let process = Process::spawn_with_graces(
                args,
                test_shell(),
                directory.path().to_owned(),
                Some(Duration::from_secs(30)),
                log,
                policy(moc_protocol::SessionPermission::Full, directory.path()),
                None,
                Duration::from_secs(1),
                Duration::from_millis(150),
            )
            .await
            .expect("启动忽略 SIGTERM 的进程");

            wait_for_file(&ready, Duration::from_secs(5)).await;
            let stopped_at = std::time::Instant::now();
            process.group.terminate_graceful().expect("触发优雅停止");
            let result = tokio::time::timeout(Duration::from_secs(5), process.completion)
                .await
                .expect("宽限到期后必须兜底回收")
                .expect("等待进程完成");
            let elapsed = stopped_at.elapsed();
            assert!(!result.timed_out, "pty={pty}");
            assert_eq!(
                result.signal_name().as_deref(),
                Some("SIGKILL"),
                "忽略 SIGTERM 宽限到期应由 SIGKILL 回收（pty={pty}）"
            );
            assert!(
                elapsed >= Duration::from_millis(120) && elapsed < Duration::from_secs(2),
                "宽限计时异常（pty={pty}，实际耗时 {elapsed:?}）"
            );
        }
    }

    #[tokio::test]
    async fn graceful_stop_forces_sigkill_on_stubborn_grandchild_after_parent_exits() {
        let directory = tempfile::tempdir().expect("临时目录");
        let ready = directory.path().join("stubborn-ready");
        let log = test_log(directory.path().join("stubborn-grandchild.log")).await;
        // 父 shell 收到 SIGTERM 立刻退出，但后台子孙忽略 SIGTERM，须在短宽限到期后由 SIGKILL 强制清理。
        let command = format!(
            "(trap '' TERM; printf ready > \"{ready}\"; sleep 20; true) & trap 'exit 0' TERM; sleep 20 & wait",
            ready = ready.display(),
        );
        let Process {
            pid,
            group,
            completion,
            ..
        } = Process::spawn_with_graces(
            bash_args(&command),
            test_shell(),
            directory.path().to_owned(),
            Some(Duration::from_secs(30)),
            log,
            policy(moc_protocol::SessionPermission::Full, directory.path()),
            None,
            Duration::from_secs(1),
            Duration::from_millis(150),
        )
        .await
        .expect("启动顽固子孙进程");
        let pgid = libc::pid_t::try_from(pid.expect("Unix 子进程一定有 PID")).unwrap();

        wait_for_file(&ready, Duration::from_secs(5)).await;
        let stopped_at = std::time::Instant::now();
        group.terminate_graceful().expect("触发优雅停止");
        drop(group);

        let result = tokio::time::timeout(Duration::from_secs(5), completion)
            .await
            .expect("顽固子孙不能阻塞完成")
            .expect("等待进程完成");
        let elapsed = stopped_at.elapsed();
        assert!(!result.timed_out);
        assert!(
            elapsed >= Duration::from_millis(120) && elapsed < Duration::from_secs(2),
            "总宽限应约为 150ms，实际耗时 {elapsed:?}"
        );
        // 确认 SIGKILL 强制清理后顽固子孙已彻底退出，不留孤儿进程。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            // SAFETY: 仅以信号 0 探测本测试创建的独立进程组是否已清空。
            let alive = unsafe { libc::kill(-pgid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
            if !alive {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "顽固子孙进程组未被 SIGKILL 清空"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn hard_timeout_kills_immediately_without_graceful_wait() {
        let directory = tempfile::tempdir().expect("临时目录");
        for pty in [false, true] {
            let log = test_log(directory.path().join(format!("hard-timeout-{pty}.log"))).await;
            let mut args = bash_args("trap '' TERM; sleep 20; true");
            args.pty = Some(pty);
            let started = std::time::Instant::now();
            let process = Process::spawn_with_graces(
                args,
                test_shell(),
                directory.path().to_owned(),
                Some(Duration::from_millis(150)),
                log,
                policy(moc_protocol::SessionPermission::Full, directory.path()),
                None,
                Duration::from_secs(1),
                Duration::from_secs(5),
            )
            .await
            .expect("启动硬超时测试进程");
            let result = tokio::time::timeout(Duration::from_secs(5), process.completion)
                .await
                .expect("硬超时必须立即强杀")
                .expect("等待进程完成");
            let elapsed = started.elapsed();
            assert!(result.timed_out, "pty={pty}");
            assert!(
                elapsed < Duration::from_secs(2),
                "硬超时不得追加 5s 优雅宽限（pty={pty}，实际耗时 {elapsed:?}）"
            );
        }
    }
}
