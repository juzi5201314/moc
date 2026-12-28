//! 可信入口与 Core 的专用控制通道。目标不能从标准流伪造启动状态。
use super::rules::{Identity, Policy};
use crate::{sandbox::SandboxPolicy, tools::ToolError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStringExt, net::UnixStream, process::ExitStatusExt},
    },
    process::Command,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub(super) const ENTRY: &str = "--moc-landlock";
pub(super) const MOUNT: &str = "/dev/.moc-launch";
const VERSION: u8 = 1;
const MAX_FRAME: usize = 12 * 1024 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const EXEC_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub executable: Identity,
    pub mounted: bool,
    pub policy: Policy,
    pub argv: Vec<Vec<u8>>,
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
}

#[derive(Serialize, Deserialize, PartialEq)]
enum Reply {
    Ready {
        abi: u32,
        profile: moc_shared::sandbox::LandlockProfile,
    },
    InitFailed(String),
    Started,
    ExecFailed(String),
}

fn encode(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut data = vec![VERSION, 0, 0, 0, 0];
    serde_json::to_writer(&mut data, value)?;
    let length = data.len() - 5;
    if length > MAX_FRAME {
        return Err(io::Error::other("sandbox frame too large"));
    }
    data[1..5].copy_from_slice(&(length as u32).to_le_bytes());
    Ok(data)
}

fn receive<T: DeserializeOwned>(stream: &mut UnixStream) -> io::Result<T> {
    let mut header = [0; 5];
    stream.read_exact(&mut header)?;
    let size = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
    if header[0] != VERSION || size > MAX_FRAME {
        return Err(io::Error::other("invalid sandbox frame"));
    }
    let mut payload = vec![0; size];
    stream.read_exact(&mut payload)?;
    serde_json::from_slice(&payload).map_err(io::Error::other)
}

fn timeouts(socket: &UnixStream, timeout: Duration) -> io::Result<()> {
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))
}

pub(super) struct Control {
    stream: UnixStream,
    expected: Reply,
    payload: Vec<u8>,
}

impl Control {
    pub(super) fn new(request: Request) -> io::Result<(Self, OwnedFd)> {
        let (stream, child) = UnixStream::pair()?;
        timeouts(&stream, READY_TIMEOUT)?;
        let expected = Reply::Ready {
            abi: request.policy.abi,
            profile: request.policy.profile,
        };
        Ok((
            Self {
                stream,
                expected,
                payload: encode(&request)?,
            },
            child.into(),
        ))
    }

    pub(super) fn confirm(
        mut self,
        policy: &SandboxPolicy,
        cancel: &CancellationToken,
    ) -> Result<(), ToolError> {
        if cancel.is_cancelled() || policy.cancelled() {
            return Err(ToolError::permission_changed());
        }
        let unavailable = |e: io::Error| super::unavailable(e.to_string());
        self.stream.write_all(&self.payload).map_err(unavailable)?;
        match receive(&mut self.stream).map_err(unavailable)? {
            Reply::InitFailed(detail) => return Err(super::unavailable(detail)),
            ready if ready == self.expected => (),
            _ => return Err(super::unavailable("unexpected launcher capabilities")),
        }
        timeouts(&self.stream, EXEC_TIMEOUT).map_err(unavailable)?;
        let _launch = policy.begin_launch()?;
        if cancel.is_cancelled() || policy.cancelled() {
            return Err(ToolError::permission_changed());
        }
        let unknown = || {
            ToolError::new(
                "E_SANDBOX_START_UNKNOWN",
                "Sandbox launcher lost after Go. The command may have run; do not retry automatically.",
            )
        };
        self.stream.write_all(&[VERSION]).map_err(unavailable)?;
        match receive(&mut self.stream).map_err(|_| unknown())? {
            Reply::Started => Ok(()),
            Reply::ExecFailed(error) => Err(ToolError::new("E_BASH_SPAWN", error)),
            _ => Err(unknown()),
        }
    }
}

fn prepare(stream: &mut UnixStream) -> anyhow::Result<(Command, Reply)> {
    let request: Request = receive(stream)?;
    let exe = File::open("/proc/self/exe")?;
    anyhow::ensure!(
        Identity::of(&exe)? == request.executable,
        "launcher identity changed"
    );
    if request.mounted {
        let mounted = File::open(MOUNT)?;
        anyhow::ensure!(
            Identity::of(&mounted)? == request.executable,
            "unexpected launcher mount"
        );
        let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // 通过已打开对象检查最终挂载状态，不重新解析宿主程序路径。
        anyhow::ensure!(unsafe { libc::fstatvfs(mounted.as_raw_fd(), info.as_mut_ptr()) } == 0);
        anyhow::ensure!(
            unsafe { info.assume_init().f_flag } & libc::ST_RDONLY != 0,
            "writable launcher"
        );
    }
    request.policy.apply()?;
    let mut argv = request.argv.into_iter().map(OsString::from_vec);
    let mut cmd = Command::new(
        argv.next()
            .ok_or_else(|| anyhow::anyhow!("missing sandbox command"))?,
    );
    cmd.args(argv).env_clear().envs(
        request
            .env
            .into_iter()
            .map(|(key, value)| (OsString::from_vec(key), OsString::from_vec(value))),
    );
    Ok((
        cmd,
        Reply::Ready {
            abi: request.policy.abi,
            profile: request.policy.profile,
        },
    ))
}

/// CLI 主线程的隐藏入口。没有配置、日志框架或 Tokio，关闭控制端以外的非标准描述符。
pub(super) fn run(fd: i32) -> anyhow::Result<i32> {
    anyhow::ensure!(fd >= 3, "invalid control fd");
    // 进程尚未启动其他线程。先复制再取得所有权，手动传入无效编号也不会构造无效的 OwnedFd。
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    anyhow::ensure!(copy >= 3, "invalid control fd");
    let mut stream = unsafe { UnixStream::from_raw_fd(copy) };
    if copy > 3 {
        anyhow::ensure!(
            unsafe { libc::syscall(libc::SYS_close_range, 3u32, copy as u32 - 1, 0u32) } == 0
        );
    }
    anyhow::ensure!(
        unsafe { libc::syscall(libc::SYS_close_range, copy as u32 + 1, u32::MAX, 0u32) } == 0
    );
    timeouts(&stream, READY_TIMEOUT)?;
    let (mut command, ready) = match prepare(&mut stream) {
        Ok(ready) => ready,
        Err(error) => {
            stream.write_all(&encode(&Reply::InitFailed(error.to_string()))?)?;
            return Ok(125);
        }
    };
    stream.write_all(&encode(&ready)?)?;
    let mut go = [0];
    stream.read_exact(&mut go)?;
    anyhow::ensure!(go == [VERSION]);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            stream.write_all(&encode(&Reply::ExecFailed(error.to_string()))?)?;
            return Ok(126);
        }
    };
    if stream.write_all(&encode(&Reply::Started)?).is_err() {
        let _ = child.kill();
    }
    drop(stream);
    let status = child.wait()?;
    if let Some(signal) = status.signal() {
        // 使用同一信号退出，保持宿主对进程状态的解释。
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        return Ok(128 + signal);
    }
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Shutdown;

    #[test]
    fn go_separates_unavailable_from_unknown_execution() {
        let policy = SandboxPolicy::full("/".into());
        let channel = || {
            let (stream, peer) = UnixStream::pair().unwrap();
            timeouts(&stream, Duration::from_millis(100)).unwrap();
            let expected = Reply::Ready {
                abi: 7,
                profile: moc_shared::sandbox::LandlockProfile::for_mode(
                    moc_protocol::SessionPermission::WorkspaceOnly,
                    true,
                    7,
                ),
            };
            (
                Control {
                    stream,
                    expected,
                    payload: Vec::new(),
                },
                peer,
            )
        };
        for (ready, code) in [
            (false, "E_SANDBOX_UNAVAILABLE"),
            (true, "E_SANDBOX_START_UNKNOWN"),
        ] {
            let (control, mut peer) = channel();
            if ready {
                peer.write_all(&encode(&control.expected).unwrap()).unwrap();
            }
            peer.shutdown(Shutdown::Write).unwrap();
            let error = control
                .confirm(&policy, &CancellationToken::new())
                .unwrap_err();
            assert_eq!(error.code, code);
            let mut go = Vec::new();
            peer.read_to_end(&mut go).unwrap();
            assert_eq!(go, if ready { vec![VERSION] } else { vec![] });
        }
        let (control, _silent) = channel();
        assert_eq!(
            control
                .confirm(&policy, &CancellationToken::new())
                .unwrap_err()
                .code,
            "E_SANDBOX_UNAVAILABLE"
        );

        // 先接收请求再撤销，确保覆盖等待 Ready 时权限变化，而不是请求尚未发送就取消。
        let (mut control, mut peer) = channel();
        control.payload.push(1);
        let cancel = CancellationToken::new();
        let ready = encode(&control.expected).unwrap();
        std::thread::scope(|s| {
            let task = s.spawn(|| control.confirm(&policy, &cancel));
            peer.read_exact(&mut [0]).unwrap();
            cancel.cancel();
            peer.write_all(&ready).unwrap();
            assert!(task.join().unwrap().is_err());
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        });
    }
}
