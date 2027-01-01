//! 控制管道仅本用户可打开，双向核对进程 ID；不交给目标或复用标准流。
use super::{path::wide, private};
use crate::sandbox::native::TIMEOUT;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    },
    System::{
        Pipes::*,
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
};

const PREFIX: &str = r"\\.\pipe\moc-launch-";
pub(in crate::sandbox) struct Channel(Option<File>);

impl Channel {
    pub(in crate::sandbox) fn prepare(command: &mut Command) -> io::Result<Self> {
        let name = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        let file = private::create(false, |security| {
            // 仅一个实例，非继承且拒绝远程客户端。握手失败时关闭句柄即销毁管道。
            let handle = unsafe {
                CreateNamedPipeW(
                    wide(name.as_ref()).as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    65536,
                    1024,
                    0,
                    security,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { File::from_raw_handle(handle) })
        })?;
        command.arg(name);
        // 单元测试由 Rust 测试程序启动真实的调试版 CLI，仍核对两端 PID 和绝对映像路径。
        #[cfg(all(test, debug_assertions))]
        command.env(
            "MOC_TEST_PARENT_IMAGE",
            std::env::current_exe()?.canonicalize()?,
        );
        Ok(Self(Some(file)))
    }

    pub(in crate::sandbox) fn connect(&mut self, pid: u32) -> io::Result<Stream> {
        let file = self.0.take().expect("只允许一次交接");
        let deadline = Instant::now() + TIMEOUT;
        while unsafe { ConnectNamedPipe(file.as_raw_handle(), ptr::null_mut()) } == 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error().map(|n| n as u32) {
                Some(ERROR_PIPE_CONNECTED) => break,
                Some(ERROR_PIPE_LISTENING) => pause(deadline)?,
                _ => return Err(err),
            }
        }
        let mut actual = 0;
        if unsafe { GetNamedPipeClientProcessId(file.as_raw_handle(), &mut actual) } == 0
            || actual != pid
        {
            return Err(io::Error::other("unexpected workspace control client"));
        }
        Ok(Stream { file, deadline })
    }
}

pub(in crate::sandbox) fn accept(parent: u32, name: String) -> anyhow::Result<Stream> {
    let id = name
        .strip_prefix(PREFIX)
        .ok_or_else(|| io::Error::other("invalid workspace channel"))?;
    uuid::Uuid::parse_str(id)?;
    let file = File::options()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
        .open(name)
        .map_err(|e| anyhow::anyhow!("打开启动控制管道失败：{e}"))?;
    let mut server = 0;
    unsafe {
        anyhow::ensure!(
            GetNamedPipeServerProcessId(file.as_raw_handle(), &mut server) != 0 && server == parent
        );
        anyhow::ensure!(
            SetNamedPipeHandleState(file.as_raw_handle(), &PIPE_NOWAIT, ptr::null(), ptr::null())
                != 0
        );
    }
    let expected = std::env::current_exe()?.canonicalize()?;
    #[cfg(debug_assertions)]
    let expected = std::env::var_os("MOC_TEST_PARENT_IMAGE")
        .map(PathBuf::from)
        .unwrap_or(expected);
    verify_peer(parent, &expected).map_err(|e| anyhow::anyhow!("核对控制端映像失败：{e}"))?;
    Ok(Stream {
        file,
        deadline: Instant::now() + TIMEOUT,
    })
}

pub(in crate::sandbox) fn verify_peer(pid: u32, expected: &Path) -> io::Result<()> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut name = [0u16; 32768];
    let mut len = name.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, name.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let actual = PathBuf::from(OsString::from_wide(&name[..len as usize]));
    if actual.canonicalize()? != expected {
        return Err(io::Error::other("unexpected launcher image"));
    }
    Ok(())
}

fn pause(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    std::thread::sleep(Duration::from_millis(2));
    Ok(())
}

pub(in crate::sandbox) struct Stream {
    file: File,
    deadline: Instant,
}
impl Stream {
    pub(super) fn new(file: File) -> Self {
        Self {
            file,
            deadline: Instant::now() + TIMEOUT,
        }
    }
    pub(super) fn renew(&mut self) {
        self.deadline = Instant::now() + TIMEOUT;
    }
    pub(super) fn available(&self) -> io::Result<u32> {
        let mut n = 0;
        if unsafe {
            PeekNamedPipe(
                self.file.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut n,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(n)
    }
    pub(super) fn duplicate(&self) -> io::Result<Self> {
        Ok(Self::new(self.file.try_clone()?))
    }
}
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // PIPE_NOWAIT 暂时没有数据时，File::read 也可能返回 Ok(0)。先确认有数据，
        // 避免把空管道当作 EOF；对端已断开时 PeekNamedPipe 会立即报错。
        if buf.is_empty() {
            return Ok(0);
        }
        while self.available()? == 0 {
            pause(self.deadline)?;
        }
        self.file.read(buf)
    }
}
impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            match self.file.write(buf) {
                Ok(0) if !buf.is_empty() => pause(self.deadline)?,
                r => return r,
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
