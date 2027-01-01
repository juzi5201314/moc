//! macOS 工作区：先进入文件与网络策略，再通过继承的私有套接字取得目标环境。
use super::{
    SandboxPolicy, SandboxRunner, ShellNetwork, WrappedCommand,
    native::{Request, TIMEOUT, unavailable},
};
use crate::{shell::ShellChoice, tools::ToolError};
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus},
};

pub(super) mod broker;
mod profile;
pub(super) use profile::{Rules, compile, validate};

pub(super) fn permits(parent: ShellNetwork, child: ShellNetwork) -> bool {
    parent == ShellNetwork::Open || child == ShellNetwork::Off || parent == child
}

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
pub(super) const ABSENT: &str = "Seatbelt: system sandbox-exec not found";
pub(super) fn available() -> Result<Option<SandboxRunner>, String> {
    match std::fs::metadata(SANDBOX_EXEC) {
        Ok(meta) if meta.is_file() => Ok(Some(SandboxRunner::Seatbelt)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(_) => Err("Seatbelt: sandbox-exec is not a regular file".into()),
        Err(error) => Err(format!("Seatbelt: cannot inspect sandbox-exec: {error}")),
    }
}

pub(super) fn wrap(
    shell: &ShellChoice,
    command: &str,
    _cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<WrappedCommand, ToolError> {
    let scratch = policy.scratch()?;
    policy.prepare_paths()?;
    let (program, args) = crate::shell::command_line(shell, command);
    let program = program.canonicalize().map_err(unavailable)?;
    Ok(WrappedCommand {
        program: program.into_os_string(),
        args,
        envs: scratch.target_env(policy),
        scratch: Some(scratch),
        overlay_work: None,
    })
}

pub(super) fn command(entry: &Path, profile: &str) -> Result<Command, ToolError> {
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .args(["-p", profile])
        .arg(entry);
    Ok(cmd)
}

pub(super) struct Channel {
    server: Option<UnixStream>,
    child: Option<UnixStream>,
}

impl Channel {
    pub(super) fn prepare(cmd: &mut Command) -> io::Result<Self> {
        let (server, child) = UnixStream::pair()?;
        let fd = child.as_raw_fd();
        if fd < 3 {
            return Err(io::Error::other("missing control descriptor"));
        }
        cmd.arg(fd.to_string());
        // 只在 fork 后的子进程清除 CLOEXEC，其他并发任务不能继承此端点。
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            server: Some(server),
            child: Some(child),
        })
    }

    pub(super) fn connect(&mut self, _pid: u32) -> io::Result<UnixStream> {
        self.child.take();
        timed(self.server.take().expect("控制通道只能交接一次"))
    }
}

fn timed(stream: UnixStream) -> io::Result<UnixStream> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

pub(super) fn verify_peer(pid: u32, expected: &Path) -> io::Result<()> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // proc_pidpath 将已运行映像的路径写入指定容量的缓冲区。
    let len =
        unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if len <= 0 {
        return Err(io::Error::last_os_error());
    }
    if expected.as_os_str().as_bytes() != &path[..len as usize] {
        return Err(io::Error::other("unexpected workspace launcher image"));
    }
    Ok(())
}

pub(super) fn accept(parent: u32, descriptor: String) -> anyhow::Result<UnixStream> {
    let fd: i32 = descriptor.parse()?;
    // 还原 CLOEXEC 后才能启动目标。继承的 socketpair 无文件名，用户命令无法重新连接。
    unsafe {
        anyhow::ensure!(fd >= 3 && libc::getppid() as u32 == parent);
        anyhow::ensure!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0);
        let stream = UnixStream::from_raw_fd(fd);
        stream.peer_addr()?;
        Ok(timed(stream)?)
    }
}

pub(super) fn prepare_target(request: Request) -> anyhow::Result<Command> {
    if request.worker {
        anyhow::ensure!(
            request.program == std::env::current_exe()?.canonicalize()?,
            "unexpected Worker image"
        );
    }
    let mut cmd = Command::new(request.program);
    cmd.env_clear()
        .envs(request.env)
        .args(request.args)
        .current_dir(request.cwd);
    Ok(cmd)
}

pub(super) fn spawn(mut cmd: Command) -> io::Result<Child> {
    cmd.spawn()
}

pub(super) fn wait(mut child: Child) -> anyhow::Result<i32> {
    exit_code(child.wait()?)
}

fn exit_code(status: ExitStatus) -> anyhow::Result<i32> {
    if let Some(signal) = status.signal() {
        // 让管道和终端保留信号退出语义，而不是把它误报为普通非零退出。
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        return Ok(128 + signal);
    }
    Ok(status.code().unwrap_or(1))
}
