//! 进程组之外只跟踪观察到亲缘关系的进程。Darwin 的 NOTE_FORK 不提供可靠的子 PID。
use crate::tools::ToolError;
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Start = (u64, u64);
fn start(info: &libc::proc_bsdinfo) -> Start {
    (info.pbi_start_tvsec, info.pbi_start_tvusec)
}

pub(super) fn info(pid: i32) -> io::Result<Option<libc::proc_bsdinfo>> {
    let mut record = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = size_of::<libc::proc_bsdinfo>() as i32;
    // 仅当内核写入了完整结构才读取其中的身份字段。
    unsafe {
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            record.as_mut_ptr().cast(),
            len,
        ) == len
        {
            return Ok(Some(record.assume_init()));
        }
        if libc::kill(pid, 0) == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            Ok(None)
        } else {
            Err(io::Error::other("cannot verify process identity"))
        }
    }
}

#[derive(Debug)]
struct Tree {
    known: BTreeMap<i32, Start>,
    queue: OwnedFd,
}

impl Tree {
    fn watch(&mut self, pid: i32, record: &libc::proc_bsdinfo) -> io::Result<()> {
        let change = libc::kevent {
            ident: pid as _,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_FORK | libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // 注册只读事件；登记期间正常退出的进程不需要继续追踪。
        let result = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if result < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(err);
        }
        self.known.insert(pid, start(record));
        Ok(())
    }

    fn scan(&mut self) -> io::Result<()> {
        let mut pending: Vec<_> = self.known.keys().copied().collect();
        let mut children = vec![0i32; 32];
        while let Some(pid) = pending.pop() {
            let expected = self.known[&pid];
            if info(pid)?.as_ref().map(start) != Some(expected) {
                self.known.remove(&pid);
                continue;
            }
            let count = loop {
                let bytes =
                    i32::try_from(size_of_val(children.as_slice())).map_err(io::Error::other)?;
                // proc_listchildpids 的入参以字节计，返回值以 PID 个数计。
                let count =
                    unsafe { libc::proc_listchildpids(pid, children.as_mut_ptr().cast(), bytes) };
                if count < 0 {
                    return Err(io::Error::last_os_error());
                }
                if (count as usize) < children.len() {
                    break count as usize;
                }
                children.resize(children.len() * 2, 0);
            };
            for &child in &children[..count] {
                if child <= 1 || self.known.contains_key(&child) {
                    continue;
                }
                if let Some(record) = info(child)?
                    && record.pbi_ppid == pid as u32
                    && info(pid)?.as_ref().map(start) == Some(expected)
                {
                    self.watch(child, &record)?;
                    if self.known.contains_key(&child) {
                        pending.push(child);
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Tracker {
    tree: Arc<Mutex<Tree>>,
    group_gone: AtomicBool,
    leader: Start,
}

fn error(e: io::Error) -> ToolError {
    ToolError::new("E_BASH_KILL", e.to_string())
}

impl Tracker {
    pub(super) fn new(pid: u32) -> Result<Self, ToolError> {
        let pid =
            i32::try_from(pid).map_err(|_| error(io::Error::other("invalid launcher PID")))?;
        let record = info(pid)
            .map_err(error)?
            .ok_or_else(|| error(io::Error::other("launcher exited")))?;
        if pid <= 1 || record.pbi_pgid != pid as u32 {
            return Err(error(io::Error::other(
                "launcher does not own an independent process group",
            )));
        }
        // kqueue 返回一个新的描述符，最后一个跟踪引用释放后自动关闭。
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(error(io::Error::last_os_error()));
        }
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(error(io::Error::last_os_error()));
        }
        let mut tree = Tree {
            known: BTreeMap::new(),
            queue,
        };
        tree.watch(pid, &record).map_err(error)?;
        if !tree.known.contains_key(&pid) {
            return Err(error(io::Error::other("launcher exited before tracking")));
        }
        let tree = Arc::new(Mutex::new(tree));
        let weak = Arc::downgrade(&tree);
        std::thread::Builder::new()
            .name("moc-descendants".into())
            .spawn(move || {
                let timeout = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                while let Some(tree) = weak.upgrade() {
                    let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
                    // 线程持有 tree 引用，整个等待期间 fd 都有效；不持有进程组锁。
                    let n = unsafe {
                        libc::kevent(fd, std::ptr::null(), 0, event.as_mut_ptr(), 1, &timeout)
                    };
                    if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        break;
                    }
                    let mut tree = tree.lock();
                    if let Err(e) = tree.scan() {
                        tracing::warn!(%e, "核验任务后代失败");
                    }
                    if tree.known.is_empty() {
                        break;
                    }
                }
            })
            .map_err(error)?;
        Ok(Self {
            tree,
            group_gone: AtomicBool::new(false),
            leader: start(&record),
        })
    }

    pub(super) fn signal(&self, pgid: u32, signal: i32) -> Result<bool, ToolError> {
        let mut tree = self.tree.lock();
        let mut result = tree.scan().map_err(error);
        // 先核验离组后代。给整组发信号后，同组进程可能正在退出，已无法读取身份。
        let mut separate = false;
        for (&pid, &expected) in &tree.known {
            match info(pid) {
                Ok(Some(record)) if start(&record) == expected && record.pbi_pgid != pgid => {
                    separate = true;
                    // 只向刚核实启动时间的离组进程发信号，绝不向其新组投递。
                    if unsafe { libc::kill(pid, signal) } != 0 {
                        let err = io::Error::last_os_error();
                        if err.raw_os_error() != Some(libc::ESRCH) {
                            result = Err(error(err));
                        }
                    }
                }
                Err(e) => result = Err(error(e)),
                _ => {}
            }
        }
        let group = if self.group_gone.load(Ordering::Acquire) {
            false
        } else {
            // 组长可能已退出而原组仍存在；同号新组长出现则绝不能向其进程组发信号。
            let alive = match info(pgid as i32) {
                Ok(Some(leader)) if start(&leader) != self.leader => Ok(false),
                Ok(_) => super::send_signal_unix(pgid, signal),
                Err(e) => Err(error(e)),
            };
            match alive {
                Ok(alive) => {
                    if !alive {
                        self.group_gone.store(true, Ordering::Release);
                    }
                    alive
                }
                Err(err) => {
                    result = Err(err);
                    false
                }
            }
        };
        result.map(|()| group || separate)
    }

    pub(super) fn finish(&self, pgid: u32) -> Result<(), ToolError> {
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            // 退出到回收之间，proc_pidinfo 可能已失败而 kill(pid, 0) 仍成功。
            // 只在原有期限内重新核验，不把身份不明当作已退出。
            match self.signal(pgid, libc::SIGKILL) {
                Ok(false) => return Ok(()),
                Err(err) if Instant::now() >= end => return Err(err),
                Ok(true) if Instant::now() >= end => {
                    return Err(error(io::Error::other("could not confirm descendant exit")));
                }
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    #[cfg(test)]
    pub(super) fn tracked(&self, pid: i32) -> Option<Start> {
        self.tree.lock().known.get(&pid).copied()
    }
}
