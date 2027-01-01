//! 宿主只启动固定的受限入口。监听器随外层启动器退出，每个请求的进程组随代理退出。
use super::super::{Channel, command};
use super::{PROBE, Process, Rules, SPAWN, native, peer_pid, timed};
use crate::tools::bash::ProcessGroup;
use anyhow::Context;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::{
        fd::OwnedFd,
        unix::{
            net::{UnixListener, UnixStream},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::Arc,
    thread,
    time::Duration,
};
use uuid::Uuid;

const LIMIT: usize = 8;

pub(in crate::sandbox) struct Host {
    pub(super) socket: Socket,
    pub(super) rules: Rules,
}

pub(super) struct Socket {
    listener: UnixListener,
    pub(super) path: PathBuf,
    proof: Uuid,
}
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Socket {
    pub(super) fn bind(root: &Path) -> io::Result<Self> {
        if super::identity::sandboxed()? {
            return Err(io::Error::other(
                "cannot delegate further from a sandboxed process",
            ));
        }
        // 控制端点位于私有根，不放进授予命令的 tmp、var-tmp、home 子目录。
        let path = root.join(format!("b{:016x}", Uuid::now_v7().as_u128() as u64));
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            proof: Uuid::now_v7(),
        })
    }

    pub(super) fn endpoint(&self) -> String {
        format!(
            "{}:{}:{}",
            std::process::id(),
            self.proof,
            self.path.display()
        )
    }
}

impl Host {
    pub(in crate::sandbox) fn start(self, pid: u32) -> io::Result<()> {
        let owner = Process::capture(pid)?;
        let host = Arc::new(self);
        thread::Builder::new()
            .name("moc-seatbelt".into())
            .spawn(move || {
                while owner.alive() {
                    match host.socket.listener.accept() {
                        Ok((pipe, _)) if Arc::strong_count(&host) <= LIMIT => {
                            let host = host.clone();
                            let _ = thread::Builder::new()
                                .name("moc-seatbelt-child".into())
                                .spawn(move || {
                                    if let Err(error) = host.serve(owner, pipe) {
                                        tracing::debug!(%error, "受限工作区委托未完成");
                                    }
                                });
                        }
                        Ok(_) => (),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15))
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(())
    }

    fn serve(&self, owner: Process, pipe: UnixStream) -> anyhow::Result<()> {
        pipe.set_nonblocking(false)?;
        let mut pipe = timed(pipe)?;
        let peer = Process::capture(peer_pid(&pipe)?)?;
        let entry = native::executable()?;
        peer.descendant(owner, std::process::id())?;
        peer.image(entry)?;
        pipe.write_all(self.socket.proof.as_bytes())?;
        pipe.write_all(&[self.rules.network as u8])?;
        let mut op = [0];
        pipe.read_exact(&mut op)?;
        if op == [PROBE] {
            let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let addr = server.local_addr()?;
            TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
            pipe.write_all(&addr.port().to_le_bytes())?;
            pipe.set_read_timeout(Some(native::TIMEOUT * 4))?;
            pipe.read_exact(&mut op)?;
            anyhow::ensure!(op == [PROBE]);
            pipe.write_all(&[native::READY])?;
            drop(server);
            return Ok(());
        }
        anyhow::ensure!(op == [SPAWN], "invalid workspace broker operation");
        let mut task = match self.launch(&mut pipe, peer, owner, entry) {
            Ok(task) => task,
            Err(error) => {
                native::failure::send(&mut pipe, &format!("{error:#}"))?;
                return Ok(());
            }
        };
        // 此后只向代理发送状态，不再读取命令或标准流。
        pipe.write_all(&[native::READY])?;
        loop {
            if let Some(status) = task.child.try_wait()? {
                task.group.finish_descendants()?;
                task.finished = true;
                pipe.write_all(&status.into_raw().to_le_bytes())?;
                return Ok(());
            }
            if !owner.alive() || !peer.alive() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn launch(
        &self,
        pipe: &mut UnixStream,
        peer: Process,
        owner: Process,
        entry: &Path,
    ) -> anyhow::Result<Task> {
        let rules: Rules = native::read_request(pipe)?;
        let worker = rules.worker;
        let profile = rules.delegated(&self.rules, entry)?;
        peer.descendant(owner, std::process::id())?;
        peer.image(native::executable()?)?;
        let mut cmd = command(entry, &profile)?;
        cmd.arg(super::ENTRY).arg(std::process::id().to_string());
        let mut channel = Channel::prepare(&mut cmd)?;
        let root = self
            .socket
            .path
            .parent()
            .context("missing private broker directory")?;
        let mut errors = tempfile::tempfile_in(root)?;
        cmd.stdin(OwnedFd::from(pipe.try_clone()?))
            .stdout(Stdio::null())
            .stderr(errors.try_clone()?);
        // 不继承宿主的控制终端。管道和 PTY 都需要可独立回收的进程组。
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().context("launch nested Seatbelt")?;
        let pid = child.id();
        let task = Task::track(child)?;
        let mut setup = channel.connect(pid)?;
        native::failure::ready(&mut setup, "nested Seatbelt entry").map_err(|e| {
            anyhow::anyhow!(crate::sandbox::diagnostics::probe_error(
                &mut errors,
                e.to_string()
            ))
        })?;
        super::super::verify_peer(pid, native::executable()?)?;
        setup.write_all(&[worker as u8])?;
        Ok(task)
    }
}

struct Task {
    child: Child,
    group: ProcessGroup,
    finished: bool,
}

impl Task {
    fn track(mut child: Child) -> anyhow::Result<Self> {
        let group = ProcessGroup::new(Some(child.id())).inspect_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
        })?;
        let task = Self {
            child,
            group,
            finished: false,
        };
        task.group.track_descendants()?;
        Ok(task)
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let _ = self.group.kill_force();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.group.finish_descendants();
    }
}
