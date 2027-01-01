//! 在内核记录中核对连接的两端，不把环境变量、路径或 PID 单独当作授权凭证。
use crate::tools::bash::ProcessGroup;
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
};

/// 空操作只查询当前进程是否已受 Seatbelt 限制。不把继承到的环境变量当成沙盒。
pub(super) fn sandboxed() -> io::Result<bool> {
    unsafe extern "C" {
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            kind: libc::c_int,
            ...
        ) -> libc::c_int;
    }
    // 操作为 NULL 时没有过滤参数；失败不能当作已隔离。
    match unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) } {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(io::Error::last_os_error()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Process {
    pid: u32,
    birth: (u64, u64),
}

impl Process {
    pub(super) fn capture(pid: u32) -> io::Result<Self> {
        let info = ProcessGroup::record(i32::try_from(pid).map_err(io::Error::other)?)?;
        if info.pbi_uid != unsafe { libc::geteuid() } {
            return Err(io::Error::other("workspace peer user changed"));
        }
        Ok(Self {
            pid,
            birth: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        })
    }

    pub(super) fn alive(self) -> bool {
        Self::capture(self.pid).is_ok_and(|now| now == self)
    }

    /// 父进程可以是 Shell、Node 等中间进程，不能要求两个 moc 直接相邻。
    pub(super) fn descendant(self, root: Self, host: u32) -> anyhow::Result<()> {
        let mut pid = self.pid;
        for _ in 0..64 {
            anyhow::ensure!(pid > 1, "not a descendant of this workspace");
            let info = ProcessGroup::record(pid as i32)?;
            if pid == root.pid {
                anyhow::ensure!(
                    info.pbi_ppid == host && root.alive() && self.alive(),
                    "workspace launcher changed"
                );
                return Ok(());
            }
            pid = info.pbi_ppid;
        }
        anyhow::bail!("workspace ancestor chain too long")
    }

    pub(super) fn image(self, entry: &Path) -> anyhow::Result<()> {
        super::super::verify_peer(self.pid, entry)?;
        anyhow::ensure!(self.alive(), "workspace image exited during authentication");
        Ok(())
    }
}

pub(super) fn peer_pid(stream: &UnixStream) -> io::Result<u32> {
    let mut pid: libc::pid_t = 0;
    let mut len = size_of_val(&pid) as libc::socklen_t;
    // 内核返回连接时的进程号；不从套接字内容读取身份。
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of_val(&pid) || pid <= 1 {
        return Err(io::Error::other("invalid workspace peer PID"));
    }
    Ok(pid as u32)
}
