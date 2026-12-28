//! 受限命令的宿主执行阶段。目标环境只通过子进程专用 FD 传输。
use super::{
    SandboxPolicy, SessionPermission as Mode, WrappedCommand,
    handshake::{Control, ENTRY, MOUNT, Request},
    rules::{Identity, Policy},
    unavailable,
};
use crate::{limits::BashLimits, tools::ToolError};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::{self, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};
use tokio_util::sync::CancellationToken;

static EXECUTABLE: OnceLock<File> = OnceLock::new();
static BWRAP: OnceLock<Result<Bwrap, String>> = OnceLock::new();

pub(super) struct Bwrap {
    path: PathBuf,
    file: File,
    pub bind_fd: bool,
}

/// 嵌入方只应在主程序确实分派隐藏入口时调用，早于插件或异步运行时。
pub fn register_launcher() -> io::Result<()> {
    let _ = EXECUTABLE.set(File::open("/proc/self/exe")?);
    Ok(())
}

#[cfg(test)]
pub(super) fn register_test_launcher(path: &Path) {
    let _ = EXECUTABLE.set(File::open(path).expect("MOC_TEST_BIN"));
}

pub(super) fn executable() -> io::Result<&'static File> {
    EXECUTABLE
        .get()
        .ok_or_else(|| io::Error::other("Landlock launcher not registered"))
}

pub(super) fn bwrap() -> io::Result<&'static Bwrap> {
    let runner = BWRAP
        .get_or_init(|| Bwrap::detect().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| io::Error::other(e.clone()))?;
    if Identity::of(&File::open(&runner.path)?)? != Identity::of(&runner.file)? {
        return Err(io::Error::other("workspace launcher changed since probe"));
    }
    Ok(runner)
}

impl Bwrap {
    fn detect() -> io::Result<Self> {
        let path = super::host_program("bwrap")
            .ok_or_else(|| io::Error::other("workspace launcher not found"))?;
        let file = File::open(&path)?;
        let query = |arg| {
            let mut cmd = Command::new(fd_path(&file));
            cmd.env_clear().arg(arg);
            super::probe::output(cmd, None).map_err(io::Error::other)
        };
        query("--version")?;
        let help = query("--help")?;
        let help = String::from_utf8_lossy(&help);
        Ok(Self {
            path,
            file,
            bind_fd: help.contains("--bind-fd") && help.contains("--ro-bind-fd"),
        })
    }

    /// 这里只遍历 Core 生成的选项与绝对路径，不接触目标的命令、环境或参数。
    fn bind_sources(&self, args: &mut [OsString], pass: &mut Vec<OwnedFd>) -> io::Result<()> {
        if !self.bind_fd {
            return Ok(());
        }
        for index in 0..args.len() {
            let flag = match args[index].as_bytes() {
                b"--bind" => "--bind-fd",
                b"--ro-bind" => "--ro-bind-fd",
                _ => continue,
            };
            let file = super::rules::open(Path::new(&args[index + 1]))?;
            args[index] = flag.into();
            args[index + 1] = file.as_raw_fd().to_string().into();
            pass.push(file.into());
        }
        Ok(())
    }
}

fn fd_path(file: &File) -> OsString {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

type Environment = BTreeMap<OsString, OsString>;

fn environment(
    proxy: &moc_network::Route,
    user: Option<&BTreeMap<String, String>>,
    forced: Vec<(OsString, OsString)>,
) -> Result<Environment, ToolError> {
    let mut env: Environment = std::env::vars_os().collect();
    for (key, value) in proxy.env() {
        if let Some(value) = value {
            env.insert(key.into(), value.into());
        } else {
            env.remove(OsStr::new(key));
        }
    }
    if let Some(user) = user {
        env.extend(user.iter().map(|(k, v)| (k.into(), v.into())));
    }
    env.extend(forced);
    for key in ["ENV", "BASH_ENV", "MOC_LANDLOCK_FD", "MOC_PTC_WORKER_ABI"] {
        env.remove(OsStr::new(key));
    }
    for (key, value) in &env {
        if key.is_empty()
            || key.as_bytes().contains(&b'=')
            || key.as_bytes().contains(&0)
            || value.as_bytes().contains(&0)
        {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "Invalid Bash environment key or value",
            ));
        }
    }
    Ok(env)
}

fn env_args(env: Environment) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::memfd_create(c"moc-env".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // memfd 没有路径，bwrap 消费 --args 后关闭，不暴露给 Shell。
    let mut file = unsafe { File::from_raw_fd(fd) };
    let mut bytes = Vec::new();
    let mut arg = |value: &OsStr| -> io::Result<()> {
        bytes.extend(CString::new(value.as_bytes())?.into_bytes_with_nul());
        Ok(())
    };
    arg(OsStr::new("--clearenv"))?;
    for (key, value) in env {
        arg(OsStr::new("--setenv"))?;
        arg(&key)?;
        arg(&value)?;
    }
    file.write_all(&bytes)?;
    file.rewind()?;
    Ok(file.into())
}

pub(crate) struct Launch {
    control: Option<Control>,
    pass: Vec<OwnedFd>,
    // 必须保留到命令完成，不能随握手结束清理上层目录。
    _keep: (
        Option<std::sync::Arc<super::SandboxScratch>>,
        Option<tempfile::TempDir>,
    ),
}

impl Launch {
    pub(crate) fn prepare(
        wrapped: WrappedCommand,
        cwd: &Path,
        policy: &SandboxPolicy,
        limits: Option<BashLimits>,
        proxy: &moc_network::Route,
        user: Option<&BTreeMap<String, String>>,
    ) -> Result<(Command, Self), ToolError> {
        let env = environment(proxy, user, wrapped.envs)?;
        let mounted = policy.mode != Mode::Landlock;
        let mut args = wrapped.args;
        let mut program = wrapped.program;
        let tail = if mounted {
            wrapped.target
        } else {
            std::iter::once(program.clone())
                .chain(std::mem::take(&mut args))
                .collect()
        };
        let mut pass: Vec<OwnedFd> = Vec::new();
        let mut control = None;
        let io_error = |error: io::Error| unavailable(error.to_string());
        if mounted {
            let runner = bwrap().map_err(io_error)?;
            runner
                .bind_sources(&mut args, &mut pass)
                .map_err(io_error)?;
            program = if limits.is_some() && crate::limits::support().available {
                let file = runner.file.try_clone().map_err(io_error)?;
                let program = fd_path(&file);
                pass.push(file.into());
                program
            } else {
                fd_path(&runner.file)
            };
        }
        if policy.landlock_abi >= 3 {
            let executable = executable().map_err(io_error)?;
            let handle = executable.try_clone().map_err(io_error)?;
            let fd = handle.as_raw_fd();
            pass.push(handle.into());
            let request = Request {
                executable: Identity::of(executable).map_err(io_error)?,
                mounted,
                policy: Policy {
                    abi: policy.landlock_abi,
                    profile: moc_shared::sandbox::LandlockProfile::for_mode(
                        policy.mode,
                        policy.network,
                        policy.landlock_abi,
                    ),
                    host_pts: (policy.mode == Mode::WorkspaceOnly)
                        .then(|| Identity::of(&super::rules::open(Path::new("/dev/pts"))?))
                        .transpose()
                        .map_err(io_error)?,
                    roots: wrapped.tree.roots().map_err(io_error)?,
                },
                argv: tail.into_iter().map(OsString::into_vec).collect(),
                env: env
                    .into_iter()
                    .map(|(k, v)| (k.into_vec(), v.into_vec()))
                    .collect(),
            };
            let (parent, child) = Control::new(request).map_err(io_error)?;
            if mounted {
                args.extend([
                    "--ro-bind-fd".into(),
                    fd.to_string().into(),
                    MOUNT.into(),
                    "--".into(),
                    MOUNT.into(),
                ]);
            } else {
                program = format!("/proc/self/fd/{fd}").into();
            }
            args.extend([ENTRY.into(), child.as_raw_fd().to_string().into()]);
            control = Some(parent);
            pass.push(child);
        } else if mounted {
            let fd = env_args(env).map_err(io_error)?;
            args.extend([
                "--args".into(),
                fd.as_raw_fd().to_string().into(),
                "--".into(),
            ]);
            args.extend(tail);
            pass.push(fd);
        } else {
            return Err(unavailable("Landlock requires ABI 3"));
        }
        let (program, args) = crate::limits::wrap(program, args, limits);
        let mut command = Command::new(program);
        command.env_clear().args(args).current_dir(cwd);
        for key in [
            "PATH",
            "HOME",
            "LANG",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let fds: Vec<_> = pass.iter().map(AsRawFd::as_raw_fd).collect();
        // 只在本次 fork 的子进程中交接。闭包内只调用异步信号安全的 fcntl。
        unsafe {
            command.pre_exec(move || {
                for fd in &fds {
                    if libc::fcntl(*fd, libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        Ok((
            command,
            Self {
                control,
                pass,
                _keep: (wrapped.scratch, wrapped.overlay_work),
            },
        ))
    }

    /// bwrap 的 --die-with-parent 绑定创建它的 Linux 线程，而不是整个 moc 进程。
    /// 管道启动任务会立即归还 Tokio 阻塞线程，空闲回收时会误杀仍在运行的命令。
    /// 仅把 spawn 交给常驻线程；握手和等待退出仍各自并行，PTY 本身就等到命令结束。
    pub(crate) fn spawn_pipe(
        mut command: tokio::process::Command,
        mode: Mode,
    ) -> io::Result<tokio::process::Child> {
        use std::sync::{LazyLock, mpsc};
        use tokio::{process::Child, runtime::Handle};

        if !matches!(mode, Mode::Workspace | Mode::WorkspaceOnly) {
            return command.spawn();
        }
        type Spawn = (
            Handle,
            tokio::process::Command,
            mpsc::SyncSender<io::Result<Child>>,
        );
        static PARENT: LazyLock<io::Result<mpsc::SyncSender<Spawn>>> = LazyLock::new(|| {
            let (send, requests) = mpsc::sync_channel::<Spawn>(0);
            std::thread::Builder::new()
                .name("moc-bwrap".into())
                .spawn(move || {
                    for (runtime, mut command, reply) in requests {
                        let _enter = runtime.enter();
                        let _ = reply.send(command.spawn());
                    }
                })?;
            Ok(send)
        });
        let (reply, result) = mpsc::sync_channel(1);
        PARENT
            .as_ref()
            .map_err(io::Error::other)?
            .send((Handle::current(), command, reply))
            .map_err(|_| io::Error::other("工作区启动线程已退出"))?;
        result.recv().map_err(io::Error::other)?
    }

    pub(crate) fn confirm(
        &mut self,
        policy: &SandboxPolicy,
        cancel: &CancellationToken,
    ) -> Result<(), ToolError> {
        self.pass.clear();
        if let Some(control) = self.control.take() {
            control.confirm(policy, cancel)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
async fn workspace_pipe_survives_launch_thread_exit() {
    // 不要求测试环境允许嵌套命名空间，直接模拟 bwrap --die-with-parent。
    let runtime = tokio::runtime::Handle::current();
    let mut child = std::thread::spawn(move || {
        let _enter = runtime.enter();
        let mut command = tokio::process::Command::new("/bin/cat");
        command
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true);
        // fork 后只安装父线程退出信号，不分配内存。
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Launch::spawn_pipe(command, Mode::Workspace).unwrap()
    })
    .join()
    .unwrap();
    // 启动线程已经退出。此时 wait 关闭 stdin，cat 应正常读到 EOF，而不是收到 SIGKILL。
    let status = child.wait().await.unwrap();
    assert!(status.success(), "{status}");
}
