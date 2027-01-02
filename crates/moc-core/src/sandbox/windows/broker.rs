//! 每个普通工作区启动器拥有一个端点。宿主只接受同一作业、同一 AppContainer 内的 moc。
use super::{Rules, channel::Stream, path::wide, private};
use crate::{
    sandbox::{
        ShellNetwork,
        native::{MAX_REQUEST, NETWORKS, Request, TIMEOUT},
    },
    tools::bash::ProcessGroup,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::Stdio,
    ptr,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    Security::{
        GetLengthSid, GetTokenInformation, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY,
        TokenAppContainerSid,
    },
    Storage::FileSystem::*,
    System::{JobObjects::*, Pipes::*, Threading::*},
};
mod relay;
pub(in crate::sandbox) use relay::{proxy, run};
pub(in crate::sandbox) const ENTRY: &str = "--moc-workspace-broker";
pub(in crate::sandbox) const ENV: &str = "MOC_WORKSPACE_BROKER";
const PREFIX: &str = r"\\.\pipe\moc-nested-";
const LIMIT: u32 = 8;
const PROBE: u8 = 1;
const SPAWN: u8 = 2;
const ACCEPTED: u8 = 3;
const REJECTED: u8 = 4;

pub(in crate::sandbox) fn requested() -> bool {
    std::env::var_os(ENV).is_some() && private::app_container().unwrap_or(false)
}

fn connect() -> anyhow::Result<Stream> {
    anyhow::ensure!(requested());
    let endpoint = std::env::var(ENV)?;
    let (pid, id) = endpoint
        .split_once(':')
        .ok_or_else(|| io::Error::other("invalid endpoint"))?;
    let (id, proof) = id
        .split_once(':')
        .ok_or_else(|| io::Error::other("missing broker proof"))?;
    let proof = uuid::Uuid::parse_str(proof)?;
    let pid = pid.parse::<u32>()?;
    let name = format!("{PREFIX}{}", uuid::Uuid::parse_str(id)?);
    let end = Instant::now() + TIMEOUT;
    let file = loop {
        match File::options()
            .access_mode(FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES)
            .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(file) => break file,
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < end => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(anyhow::anyhow!("打开代理管道：{e}")),
        }
    };
    let mut server = 0;
    unsafe {
        anyhow::ensure!(
            GetNamedPipeServerProcessId(file.as_raw_handle(), &mut server) != 0 && server == pid
        );
        anyhow::ensure!(
            SetNamedPipeHandleState(file.as_raw_handle(), &PIPE_NOWAIT, ptr::null(), ptr::null())
                != 0
        );
    }
    // AppContainer 不能查询宿主进程映像。核对内核提供的服务端 PID 和本次启动独有、未写入管道名的凭证。
    let mut pipe = Stream::new(file);
    let mut nonce = [0; 16];
    pipe.read_exact(&mut nonce)?;
    anyhow::ensure!(nonce == *proof.as_bytes());
    Ok(pipe)
}

pub(in crate::sandbox) fn probe() -> anyhow::Result<ShellNetwork> {
    let mut pipe = connect()?;
    pipe.write_all(&[PROBE])?;
    let mut answer = [0; 2];
    pipe.read_exact(&mut answer)?;
    anyhow::ensure!(answer[0] == ACCEPTED);
    NETWORKS
        .into_iter()
        .find(|&n| n as u8 == answer[1])
        .ok_or_else(|| anyhow::anyhow!("无效的外层网络策略"))
}

const LISTEN: u8 = 5;
const FINISH: u8 = 6;

pub(in crate::sandbox) struct Listener {
    pipe: Stream,
    pub(in crate::sandbox) port: u16,
}

impl Listener {
    pub(in crate::sandbox) fn start() -> anyhow::Result<Self> {
        let mut pipe = connect()?;
        pipe.write_all(&[LISTEN])?;
        Self::receive(pipe)
    }

    fn receive(mut pipe: Stream) -> anyhow::Result<Self> {
        let mut port = [0; 2];
        pipe.read_exact(&mut port)?;
        Ok(Self {
            pipe,
            port: u16::from_le_bytes(port),
        })
    }

    pub(in crate::sandbox) fn finish(mut self) -> anyhow::Result<()> {
        self.pipe.renew();
        self.pipe.write_all(&[FINISH])?;
        let mut ack = [0];
        self.pipe.read_exact(&mut ack)?;
        anyhow::ensure!(ack == [ACCEPTED]);
        Ok(())
    }
}

fn serve_listener(pipe: &mut Stream, peer: &OwnedHandle) -> anyhow::Result<()> {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let addr = listener.local_addr()?;
    // 外层可能已禁网，正向对照由宿主自己完成。探针结束前不能按握手超时关闭监听器。
    TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
    pipe.write_all(&addr.port().to_le_bytes())?;
    while pipe.available()? == 0 {
        anyhow::ensure!(unsafe { WaitForSingleObject(peer.as_raw_handle(), 10) } == WAIT_TIMEOUT);
    }
    pipe.renew();
    let mut op = [0];
    pipe.read_exact(&mut op)?;
    anyhow::ensure!(op == [FINISH]);
    TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
    pipe.write_all(&[ACCEPTED])?;
    Ok(())
}

fn process(pid: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn package(process: &OwnedHandle) -> anyhow::Result<Vec<u8>> {
    // SID 指针的有效期与 GetTokenInformation 的缓冲区相同。
    unsafe {
        let mut token = ptr::null_mut();
        anyhow::ensure!(OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) != 0);
        let token = OwnedHandle::from_raw_handle(token);
        let mut data = [0usize; 64];
        let mut len = 0;
        anyhow::ensure!(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenAppContainerSid,
                data.as_mut_ptr().cast(),
                size_of_val(&data) as u32,
                &mut len
            ) != 0
        );
        let sid = (*data.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        anyhow::ensure!(!sid.is_null());
        Ok(std::slice::from_raw_parts(sid.cast(), GetLengthSid(sid) as usize).to_vec())
    }
}

pub(in crate::sandbox) struct Host {
    name: String,
    first: File,
    job: OwnedHandle,
    ceiling: Rules,
    proof: uuid::Uuid,
}

fn listen(name: &str, first: bool) -> io::Result<File> {
    private::broker_pipe(|security| {
        let flags = if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
        let handle = unsafe {
            CreateNamedPipeW(
                wide(name.as_ref()).as_ptr(),
                PIPE_ACCESS_DUPLEX | flags,
                PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                LIMIT + 1,
                65536,
                65536,
                0,
                security,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    })
}

impl Host {
    pub(super) fn bind(ceiling: Rules) -> anyhow::Result<(Self, String)> {
        anyhow::ensure!(!private::app_container()?);
        let id = uuid::Uuid::new_v4();
        let proof = uuid::Uuid::new_v4();
        let name = format!("{PREFIX}{id}");
        let first = listen(&name, true)?;
        // 匿名子作业仅用于核对来源；外部会话作业仍负责撤销和清理整棵进程树。
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        anyhow::ensure!(!raw.is_null());
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        anyhow::ensure!(unsafe { AssignProcessToJobObject(raw, GetCurrentProcess()) } != 0);
        Ok((
            Self {
                name,
                first,
                job,
                ceiling,
                proof,
            },
            format!("{}:{id}:{proof}", std::process::id()),
        ))
    }

    pub(super) fn start(self, pid: u32) {
        let _ = thread::Builder::new().spawn(move || self.serve(pid));
    }

    fn serve(self, pid: u32) -> anyhow::Result<()> {
        let parent = process(pid)?;
        let identity = package(&parent)?;
        let ceiling = Arc::new(self.ceiling);
        let image = std::env::current_exe()?.canonicalize()?;
        let mut pipe = self.first;
        loop {
            if Arc::strong_count(&ceiling) > LIMIT as usize {
                thread::sleep(Duration::from_millis(15));
                continue;
            }
            let raw = pipe.as_raw_handle();
            if unsafe { ConnectNamedPipe(raw, ptr::null_mut()) } == 0 {
                match io::Error::last_os_error().raw_os_error().map(|e| e as u32) {
                    Some(ERROR_PIPE_LISTENING) => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Some(ERROR_PIPE_CONNECTED) => (),
                    _ => {
                        pipe = listen(&self.name, false)?;
                        continue;
                    }
                }
            }
            let next = listen(&self.name, false)?;
            let mut client = 0;
            let mut member = 0;
            if unsafe { GetNamedPipeClientProcessId(raw, &mut client) } != 0
                && let Ok(peer) = process(client)
                && unsafe {
                    IsProcessInJob(peer.as_raw_handle(), self.job.as_raw_handle(), &mut member)
                } != 0
                && member != 0
                && package(&peer).is_ok_and(|sid| sid == identity)
                && super::verify_peer(client, &image).is_ok()
            {
                let ceiling = ceiling.clone();
                let proof = self.proof;
                let _ = thread::Builder::new().spawn(move || handle(pipe, peer, ceiling, proof));
            }
            pipe = next;
        }
    }
}

fn handle(
    file: File,
    peer: OwnedHandle,
    ceiling: Arc<Rules>,
    proof: uuid::Uuid,
) -> anyhow::Result<()> {
    let mut pipe = Stream::new(file.try_clone()?);
    pipe.write_all(proof.as_bytes())?;
    let mut op = [0];
    pipe.read_exact(&mut op)?;
    if op == [PROBE] {
        pipe.write_all(&[ACCEPTED, ceiling.network as u8])?;
        return Ok(());
    }
    if op == [LISTEN] {
        return serve_listener(&mut pipe, &peer);
    }
    anyhow::ensure!(op == [SPAWN]);
    let mut size = [0; 4];
    pipe.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    anyhow::ensure!(len <= MAX_REQUEST);
    let mut payload = vec![0; len];
    pipe.read_exact(&mut payload)?;
    let mut request: Request = serde_json::from_slice(&payload)?;
    let _pins = ceiling.constrain(&mut request).inspect_err(|_| {
        let _ = pipe.write_all(&[REJECTED]);
    })?;
    let group = if request.worker {
        ProcessGroup::new_worker()?
    } else {
        // 代理进程所在的内层作业不包含宿主创建的目标，须在目标作业上再施加命令配额。
        ProcessGroup::new_windows(request.limits)?
    };
    let mut command = super::command(&std::env::current_exe()?, &request.rules)?;
    // 宿主重新编码已裁剪的策略。受信进程只从匿名 stdin 读取它，不从双工管道接收策略。
    let mut child = command
        .arg(ENTRY)
        .stdin(Stdio::piped())
        .stdout(file)
        .stderr(Stdio::null())
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()?;
    if let Err(e) = group.assign_and_resume_suspended_process(child.as_raw_handle()) {
        let _ = child.kill();
        return Err(e.into());
    }
    serde_json::to_writer(child.stdin.take().unwrap(), &request)?;
    while child.try_wait()?.is_none() {
        if unsafe { WaitForSingleObject(peer.as_raw_handle(), 25) } != WAIT_TIMEOUT {
            break;
        }
    }
    // 关闭最后一个 Job 句柄同时终止目标及其派生进程。
    drop(group);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_requires_live_host_confirmation() -> anyhow::Result<()> {
        let name = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        let server = listen(&name, true)?;
        let client = File::options().read(true).write(true).open(&name)?;
        let peer = process(std::process::id())?;
        let host = thread::spawn(move || serve_listener(&mut Stream::new(server), &peer));
        let probe = Listener::receive(Stream::new(client))?;
        std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, probe.port))?;
        probe.finish()?;
        host.join().unwrap()?;

        let server = listen(&name, true)?;
        let client = File::options().read(true).write(true).open(&name)?;
        let mut pipe = Stream::new(server);
        pipe.write_all(&1234u16.to_le_bytes())?;
        let probe = Listener::receive(Stream::new(client))?;
        drop(pipe);
        assert!(probe.finish().is_err());
        Ok(())
    }
}
