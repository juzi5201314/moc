//! `/pty/*`：WebUI 终端分页的进程内 PTY 表。
//!
//! 一个终端 = portable-pty 起的一个登录 shell（Unix `$SHELL`，Windows 按
//! `moc_core::shell::detect()` 的交互参数）。PTY 读写都是阻塞调用：每终端
//! 三个线程——读线程把输出写进有界滚动缓冲并 broadcast 给所有附着者，写
//! 线程串行消费输入通道，wait 线程在退出时置位并广播。WebSocket 断开不杀
//! 进程；进程退出后条目保留到 DELETE；进程整体退出时由 Drop 终止子进程。

use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
#[cfg(not(unix))]
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::fd::FromRawFd;

use axum::Json;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use moc_i18n::t;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};

use crate::{AppState, origin_allowed};

/// 全进程终端数上限。
const MAX_TERMINALS: usize = 32;
/// 每终端滚动缓冲上限；回放只发这么多。
const SCROLLBACK_BYTES: usize = 512 * 1024;
/// broadcast 通道积压上限；落后的附着者被断开，重连后靠回放恢复一致画面。
const EVENT_CAPACITY: usize = 512;
/// 每个终端最多排队 32 块输入（512 KiB），满时暂停读取 WebSocket。
const INPUT_CHUNK_BYTES: usize = 16 * 1024;
const INPUT_CAPACITY: usize = 32;
/// 已退出且无订阅者的终端在表内最多保留 5 分钟，之后按需回收滚动缓冲与名额。
const EXITED_REAP_TTL: Duration = Duration::from_secs(300);
/// Unix 等待读线程排空 PTY 内核缓冲；ConPTY 管道的 EOF 不随子进程退出保证到达，
/// Windows 只留短窗口接收在途输出。
#[cfg(not(windows))]
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(2);
#[cfg(windows)]
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_millis(300);

/// 进程内终端表：`id` 单调递增，BTreeMap 序即创建时间序。
#[derive(Clone)]
pub struct Terminals {
    inner: Arc<Mutex<TableInner>>,
    slots: Arc<tokio::sync::Semaphore>,
}

impl Default for Terminals {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_TERMINALS)),
        }
    }
}

impl Terminals {
    pub(super) fn live_count(&self) -> usize {
        self.inner
            .lock()
            .expect("终端表锁")
            .items
            .values()
            .filter(|(terminal, _)| terminal.state.lock().expect("终端状态锁").exit.is_none())
            .count()
    }

    pub(super) fn shutdown(&self) {
        let items = std::mem::take(&mut self.inner.lock().expect("终端表锁").items);
        for (terminal, _) in items.into_values() {
            if terminal.state.lock().expect("终端状态锁").exit.is_none() {
                terminal.kill();
            }
        }
    }
    fn reap_stale_exited(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock().expect("终端表锁");
        inner.items.retain(|_, (terminal, _)| {
            if terminal.events.receiver_count() > 0 {
                return true;
            }
            let state = terminal.state.lock().expect("终端状态锁");
            !state
                .exited_at
                .is_some_and(|at| now.saturating_duration_since(at) >= EXITED_REAP_TTL)
        });
    }

    fn reserve(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.reap_stale_exited();
        self.slots.clone().try_acquire_owned().ok()
    }
}

#[derive(Default)]
struct TableInner {
    next_id: u64,
    // 名额随表项持有，DELETE 或过期回收才释放；启动期间由阻塞任务持有。
    items: BTreeMap<u64, (Arc<Terminal>, tokio::sync::OwnedSemaphorePermit)>,
}

/// 一条终端的对外视图（`/pty` 与 `/pty/list` 的 JSON 形状）。
#[derive(Debug, Serialize)]
pub struct TerminalInfo {
    pub id: u64,
    pub cwd: String,
    pub shell: String,
    pub created_at_ms: u64,
    pub exit_code: Option<i32>,
    pub exited: bool,
}

/// 附着者之间分发的事件：输出是原始字节，退出带状态码。
#[derive(Clone)]
enum TermEvent {
    Output(Bytes),
    Exit(Option<i32>),
}

struct TermState {
    scroll: Scrollback,
    /// `Some(code)` 表示进程已退出。
    exit: Option<Option<i32>>,
    /// 进程退出时间，供长期无人查看的已退出终端自动释放滚动缓冲与名额。
    exited_at: Option<Instant>,
}

/// 一个 PTY 终端。
struct Terminal {
    id: u64,
    cwd: PathBuf,
    shell: String,
    created_at_ms: u64,
    master: Mutex<Box<dyn MasterPty + Send>>,
    /// `clone_killer` 拿来的杀进程句柄：child 本体归 wait 线程做阻塞 wait。
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    #[cfg(unix)]
    child_pid: Option<libc::pid_t>,
    /// 子进程被回收即置位，早于退出广播；升级线程据此避免给已复用 PID 发信号。
    #[cfg(unix)]
    child_dead: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    /// 写线程退出时通知；测试用它确认写线程真的走了（它不持有 `Arc<Terminal>`）。
    #[allow(dead_code)] // 仅 cfg(test) 断言会读
    writer_done: Mutex<std::sync::mpsc::Receiver<()>>,
    /// 多个附着者共用一个输入流，大帧拆块时不允许另一帧穿插。
    input: tokio::sync::mpsc::Sender<Vec<u8>>,
    input_frame: tokio::sync::Mutex<()>,
    state: Mutex<TermState>,
    events: tokio::sync::broadcast::Sender<TermEvent>,
}

async fn queue_input(input: &tokio::sync::mpsc::Sender<Vec<u8>>, bytes: &[u8]) {
    for chunk in bytes.chunks(INPUT_CHUNK_BYTES) {
        let Ok(slot) = input.reserve().await else {
            return;
        };
        // 独立拷贝以免小块长期持有整帧的底层分配。
        slot.send(chunk.to_vec());
    }
}
impl Terminal {
    fn info(&self) -> TerminalInfo {
        let exit = self.state.lock().expect("终端状态锁").exit;
        TerminalInfo {
            id: self.id,
            cwd: self.cwd.to_string_lossy().into_owned(),
            shell: self.shell.clone(),
            created_at_ms: self.created_at_ms,
            exit_code: exit.flatten(),
            exited: exit.is_some(),
        }
    }

    /// 附着：同一把锁内快照缓冲并 subscribe，回放与实时流之间不丢不重。
    /// 第三个返回值是「附着时进程已退出」的退出码。
    fn attach(
        &self,
    ) -> (
        Vec<u8>,
        tokio::sync::broadcast::Receiver<TermEvent>,
        Option<Option<i32>>,
    ) {
        let state = self.state.lock().expect("终端状态锁");
        let receiver = self.events.subscribe();
        (state.scroll.snapshot(), receiver, state.exit)
    }

    async fn write(&self, bytes: &[u8]) {
        let _frame = self.input_frame.lock().await;
        queue_input(&self.input, bytes).await;
    }

    fn resize(&self, cols: u16, rows: u16) {
        let _ = self.master.lock().expect("master 锁").resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    /// 杀掉终端进程。读/写/wait 线程各持一份 `Arc<Terminal>`，靠 drop 计数
    /// 杀不掉进程（线程退出前永远有引用），必须显式调用；moc web 进程退出时
    /// master fd 关闭，shell 收 SIGHUP 结束。
    fn kill(self: &Arc<Self>) {
        self.closing.store(true, Ordering::Release);
        // 唤醒阻塞在 blocking_recv 的写线程；队列已满时它本就有数据可读。
        let _ = self.input.try_send(Vec::new());
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }

        #[cfg(unix)]
        {
            let terminal = Arc::clone(self);
            std::thread::spawn(move || {
                // SIGHUP 给 shell 优雅退出的机会（保存 history/trap），超时升级 SIGKILL 保证删除必有终。
                std::thread::sleep(Duration::from_millis(1500));
                // 子进程已被回收就不再发信号，防止误伤复用了 PID 的无关进程。
                if terminal.child_dead.load(Ordering::Acquire) {
                    return;
                }
                // 前台进程组号要现读：作业控制会把前台命令放进新组，spawn 时的组号已过期。
                // 必须在杀 shell 之前读：会话首领一死，PTY 可能不再返回原前台组号。
                let fg_pgid = terminal
                    .master
                    .lock()
                    .expect("master 锁")
                    .process_group_leader();
                if let Some(pid) = terminal.child_pid {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                if let Some(pgid) = fg_pgid {
                    unsafe {
                        // 负号才是整组：tcgetpgrp 给的是前台进程组号。
                        libc::kill(-pgid, libc::SIGKILL);
                    }
                }
            });
        }
    }
}

/// 512 KiB 有界滚动缓冲：超出时从头部淘汰，并对齐到下一个 `\n`，
/// 回放不从半个转义序列/半个 UTF-8 字符开始。使用 `VecDeque` 先裁剪再写入，
/// 避免 `Vec` 翻倍扩到 1 MiB 以及每次输出都 memmove 整块缓冲。
struct Scrollback {
    buffer: VecDeque<u8>,
}

impl Scrollback {
    fn new() -> Self {
        Self {
            buffer: VecDeque::new(),
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let buf_len = self.buffer.len();
        let total = buf_len.saturating_add(bytes.len());
        let excess = total.saturating_sub(SCROLLBACK_BYTES);
        if excess == 0 {
            self.buffer.extend(bytes.iter().copied());
            return;
        }
        // 在 (buffer, bytes) 逻辑串联序列中从 excess 起寻找首个 `\n` 对齐切点。
        let cut = if excess < buf_len {
            self.buffer
                .iter()
                .skip(excess)
                .position(|byte| *byte == b'\n')
                .map(|index| excess + index + 1)
                .or_else(|| {
                    bytes
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map(|index| buf_len + index + 1)
                })
                .unwrap_or(excess)
        } else {
            let start = excess - buf_len;
            bytes[start..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|index| buf_len + start + index + 1)
                .unwrap_or(excess)
        };
        if cut < buf_len {
            self.buffer.drain(..cut);
            self.buffer.extend(bytes.iter().copied());
        } else {
            self.buffer.clear();
            let offset = (cut - buf_len).min(bytes.len());
            self.buffer.extend(bytes[offset..].iter().copied());
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buffer.len());
        let (front, back) = self.buffer.as_slices();
        out.extend_from_slice(front);
        out.extend_from_slice(back);
        out
    }
}

/// 起一个新终端；`cwd` 必须是已存在的绝对目录。
fn spawn(
    cwd: PathBuf,
    id: u64,
    cols: u16,
    rows: u16,
    proxy: &moc_network::Route,
) -> std::io::Result<Arc<Terminal>> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| std::io::Error::other(error.to_string()))?;

    #[cfg(unix)]
    let (mut builder, shell_label) = {
        let builder = CommandBuilder::new_default_prog();
        let label = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
        (builder, label)
    };
    // 用户终端加载用户配置：不能用给 agent 的空闲参数（--noprofile/-NoProfile）。
    #[cfg(windows)]
    let (mut builder, shell_label) = {
        use moc_shared::shell::ShellKind;
        let choice = moc_shared::shell::detect()
            .ok_or_else(|| std::io::Error::other("no supported shell found on this platform"))?;
        let args: &[&str] = match choice.kind {
            ShellKind::Bash | ShellKind::GitBash => &["--login", "-i"],
            ShellKind::Zsh => &["-l", "-i"],
            ShellKind::Sh => &["-i"],
            ShellKind::Fish => &["-i"],
            ShellKind::Nushell => &[],
            ShellKind::PowerShell => &["-NoLogo"],
            ShellKind::Cmd => &[],
        };
        let mut builder = CommandBuilder::new(choice.program.clone());
        builder.args(args);
        (builder, choice.label().to_owned())
    };
    builder.cwd(&cwd);
    for (name, value) in proxy.env() {
        if let Some(value) = value {
            builder.env(name, value);
        } else {
            builder.env_remove(name);
        }
    }
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");

    let mut child = pair
        .slave
        .spawn_command(builder)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    #[cfg(unix)]
    let child_pid = child
        .process_id()
        .and_then(|pid| libc::pid_t::try_from(pid).ok());
    let killer = child.clone_killer();
    drop(pair.slave);
    #[cfg(unix)]
    let mut reader = {
        let fd = pair
            .master
            .as_raw_fd()
            .ok_or_else(|| std::io::Error::other("PTY master has no file descriptor"))?;
        // 读线程需要独立 fd，避免 portable-pty 的 reader 在孙进程持有 slave 时阻塞退出。
        // F_DUPFD_CLOEXEC 原子带上 close-on-exec，防止后续 spawn 的子进程继承该 fd。
        let fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // 先交给 File 持有，后续 fcntl 失败也会顺带关闭副本 fd。
        let reader = unsafe { File::from_raw_fd(fd) };
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        reader
    };
    #[cfg(not(unix))]
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    #[cfg(unix)]
    let writer = {
        let fd = pair
            .master
            .as_raw_fd()
            .ok_or_else(|| std::io::Error::other("PTY master has no file descriptor"))?;
        // 写线程持有独立的 close-on-exec fd，避免阻塞写拖住 master 的其他操作。
        let fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let writer = unsafe { File::from_raw_fd(fd) };
        // 非阻塞写 + poll 驱动：否则数据大于可用缓冲时 write 仍会中途阻塞，closing 无法中断。
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        writer
    };
    #[cfg(not(unix))]
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|error| std::io::Error::other(error.to_string()))?;

    let (events, _) = tokio::sync::broadcast::channel(EVENT_CAPACITY);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(INPUT_CAPACITY);
    let (writer_done_tx, writer_done_rx) = std::sync::mpsc::channel::<()>();
    let closing = Arc::new(AtomicBool::new(false));
    let child_dead = Arc::new(AtomicBool::new(false));
    let terminal = Arc::new(Terminal {
        id,
        cwd,
        shell: shell_label,
        created_at_ms: now_ms(),
        master: Mutex::new(pair.master),
        killer: Mutex::new(killer),
        #[cfg(unix)]
        child_pid,
        #[cfg(unix)]
        child_dead: Arc::clone(&child_dead),
        closing: Arc::clone(&closing),
        writer_done: Mutex::new(writer_done_rx),
        input: input_tx,
        input_frame: tokio::sync::Mutex::new(()),
        state: Mutex::new(TermState {
            scroll: Scrollback::new(),
            exit: None,
            exited_at: None,
        }),
        events,
    });

    // 读线程：输出 → 滚动缓冲 + broadcast（同一把锁，保证 attach 语义）。
    let reading = Arc::clone(&terminal);
    let writing_closing = Arc::clone(&closing);
    let (reader_done_tx, reader_done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16 * 1024];
        #[cfg(unix)]
        let fd = std::os::fd::AsRawFd::as_raw_fd(&reader);
        loop {
            #[cfg(unix)]
            {
                if closing.load(Ordering::Acquire) {
                    break;
                }
                let mut poll_fd = libc::pollfd {
                    fd,
                    events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
                    revents: 0,
                };
                let result = unsafe { libc::poll(&mut poll_fd, 1, 200) };
                if result == 0 {
                    continue;
                }
                if result < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if closing.load(Ordering::Acquire) {
                    break;
                }
            }
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
                Ok(count) => {
                    let chunk = Bytes::copy_from_slice(&buffer[..count]);
                    let mut state = reading.state.lock().expect("终端状态锁");
                    if state.exit.is_none() {
                        state.scroll.append(&chunk);
                        let _ = reading.events.send(TermEvent::Output(chunk));
                    }
                }
            }
        }
        let _ = reader_done_tx.send(());
    });

    // 写线程：串行消费输入，写入失败（进程已死）即退出。
    // SendOnDrop：多个返回路径统一在收尾发完成通知，供测试确认线程退出。
    struct SendOnDrop(std::sync::mpsc::Sender<()>);
    impl Drop for SendOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    #[cfg(unix)]
    {
        std::thread::spawn(move || {
            let _done = SendOnDrop(writer_done_tx);
            let fd = std::os::fd::AsRawFd::as_raw_fd(&writer);
            while let Some(bytes) = input_rx.blocking_recv() {
                if writing_closing.load(Ordering::Acquire) {
                    return;
                }
                let mut offset = 0;
                while offset < bytes.len() {
                    if writing_closing.load(Ordering::Acquire) {
                        return;
                    }
                    let mut poll_fd = libc::pollfd {
                        fd,
                        events: libc::POLLOUT | libc::POLLERR | libc::POLLHUP,
                        revents: 0,
                    };
                    let result = unsafe { libc::poll(&mut poll_fd, 1, 200) };
                    if result == 0 {
                        continue;
                    }
                    if result < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        return;
                    }
                    if writing_closing.load(Ordering::Acquire) {
                        return;
                    }
                    // 挂断/错误下写没有意义；直接退出，避免 EAGAIN 与即时 poll 组合成忙转。
                    if poll_fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        return;
                    }
                    let count = unsafe {
                        libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset)
                    };
                    if count < 0 {
                        match std::io::Error::last_os_error().kind() {
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock => {
                                continue;
                            }
                            _ => return,
                        }
                    }
                    if count == 0 {
                        return;
                    }
                    offset += count as usize;
                }
            }
        });
    }
    #[cfg(not(unix))]
    std::thread::spawn(move || {
        let _done = SendOnDrop(writer_done_tx);
        while let Some(bytes) = input_rx.blocking_recv() {
            if writing_closing.load(Ordering::Acquire) {
                return;
            }
            if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                break;
            }
        }
    });

    // wait 线程：退出后有限等待读线程排空；不 join 读线程——孙进程可能占着
    // pty 让读线程迟迟不 EOF，退出事件不该被它拖住。
    let waiting = Arc::clone(&terminal);
    std::thread::spawn(move || {
        #[cfg(unix)]
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    break Some(if status.signal().is_some() {
                        None
                    } else {
                        Some(status.exit_code().min(i32::MAX as u32) as i32)
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break None,
            }
        };
        #[cfg(not(unix))]
        let code = child.wait().ok().map(|status| {
            if status.signal().is_some() {
                None
            } else {
                Some(status.exit_code().min(i32::MAX as u32) as i32)
            }
        });
        let code = code.flatten();
        child_dead.store(true, Ordering::Release);
        let _ = reader_done_rx.recv_timeout(OUTPUT_DRAIN_GRACE);
        waiting.closing.store(true, Ordering::Release);
        let _ = waiting.input.try_send(Vec::new());
        let mut state = waiting.state.lock().expect("终端状态锁");
        state.exit = Some(code);
        state.exited_at = Some(Instant::now());
        let _ = waiting.events.send(TermEvent::Exit(code));
    });

    Ok(terminal)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    cwd: String,
}

/// `GET /pty/list`：该 cwd 子树下的终端（按创建时间排序）——「在终端中打开
/// 子目录」建的终端也要算进所属工作区。
pub async fn list(State(state): State<AppState>, Query(query): Query<ListQuery>) -> Response {
    let cwd = match canonical_dir(&query.cwd) {
        Some(cwd) => cwd,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                t!("web.err.cwd_invalid").into_owned(),
            )
                .into_response();
        }
    };
    state.terminals.reap_stale_exited();
    let inner = state.terminals.inner.lock().expect("终端表锁");
    Json(
        inner
            .items
            .values()
            .filter(|(terminal, _)| terminal.cwd.starts_with(&cwd))
            .map(|(terminal, _)| terminal.info())
            .collect::<Vec<_>>(),
    )
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    cwd: String,
    cols: u16,
    rows: u16,
}

/// `POST /pty`：创建终端；cwd 必须是存在的绝对目录，全进程上限 32 个。
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateBody>,
) -> Response {
    if !origin_allowed(&headers) {
        return (
            StatusCode::FORBIDDEN,
            t!("web.err.csrf_denied").into_owned(),
        )
            .into_response();
    }
    let Some(cwd) = canonical_dir(&body.cwd) else {
        return (
            StatusCode::BAD_REQUEST,
            t!("web.err.cwd_invalid").into_owned(),
        )
            .into_response();
    };
    let Some(permit) = state.terminals.reserve() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            t!("web.err.terminal_limit").into_owned(),
        )
            .into_response();
    };
    let id = {
        let mut inner = state.terminals.inner.lock().expect("终端表锁");
        inner.next_id += 1;
        inner.next_id
    };
    let terminals = state.terminals.clone();
    let proxy = state.core.terminal_proxy();
    match moc_shared::task::spawn_blocking(move || {
        let terminal = spawn(cwd, id, body.cols, body.rows, &proxy)?;
        let info = terminal.info();
        terminals
            .inner
            .lock()
            .expect("终端表锁")
            .items
            .insert(id, (terminal, permit));
        Ok::<_, std::io::Error>(info)
    })
    .await
    {
        Ok(Ok(info)) => Json(info).into_response(),
        Ok(Err(error)) => (
            StatusCode::BAD_REQUEST,
            t!("web.err.terminal_spawn", error = error).into_owned(),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            t!("web.err.terminal_spawn", error = error).into_owned(),
        )
            .into_response(),
    }
}

/// `DELETE /pty/{id}`：杀进程并移除条目。
pub async fn remove(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<u64>,
    headers: HeaderMap,
) -> Response {
    if !origin_allowed(&headers) {
        return (
            StatusCode::FORBIDDEN,
            t!("web.err.csrf_denied").into_owned(),
        )
            .into_response();
    }
    let removed = state
        .terminals
        .inner
        .lock()
        .expect("终端表锁")
        .items
        .remove(&id);
    match removed {
        Some((terminal, _permit)) => {
            terminal.kill();
            StatusCode::NO_CONTENT.into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            t!("web.err.terminal_not_found").into_owned(),
        )
            .into_response(),
    }
}

/// `GET /pty/{id}/ws`：附着终端——先发回放，再推实时输出；进程退出发
/// `{"type":"exit","code":N|null}`。客户端 binary 帧 = 输入字节，
/// text 帧 = `{"type":"resize","cols":N,"rows":N}`。
pub async fn attach(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<u64>,
    headers: HeaderMap,
) -> Response {
    if !origin_allowed(&headers) {
        return (StatusCode::FORBIDDEN, t!("web.err.ws_denied").into_owned()).into_response();
    }
    let terminal = state
        .terminals
        .inner
        .lock()
        .expect("终端表锁")
        .items
        .get(&id)
        .map(|(terminal, _)| Arc::clone(terminal));
    let Some(terminal) = terminal else {
        return (
            StatusCode::NOT_FOUND,
            t!("web.err.terminal_not_found").into_owned(),
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| serve(socket, terminal))
}

async fn serve(socket: WebSocket, terminal: Arc<Terminal>) {
    let (mut sink, mut stream) = socket.split();
    let (snapshot, mut events, exited) = terminal.attach();
    if !snapshot.is_empty() && sink.send(Message::Binary(snapshot.into())).await.is_err() {
        return;
    }
    if let Some(code) = exited {
        let _ = sink.send(exit_frame(code)).await;
        return;
    }

    // 服务端 → 客户端：实时输出与退出帧。
    let mut outbound = moc_shared::task::spawn(async move {
        while let Ok(event) = events.recv().await {
            let message = match event {
                TermEvent::Output(bytes) => Message::Binary(bytes),
                TermEvent::Exit(code) => {
                    let _ = sink.send(exit_frame(code)).await;
                    return;
                }
            };
            if sink.send(message).await.is_err() {
                return;
            }
        }
    });

    // 客户端 → 服务端：binary 帧进 PTY，text 帧做 resize；断开即返回，
    // 进程不死（重连后可继续回放）。
    let mut inbound = moc_shared::task::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Binary(bytes) => terminal.write(&bytes).await,
                Message::Text(text) => apply_control(&terminal, &text),
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => {}
            }
        }
    });

    tokio::select! {
        _ = &mut outbound => inbound.abort(),
        _ = &mut inbound => outbound.abort(),
    }
}

fn exit_frame(code: Option<i32>) -> Message {
    Message::Text(
        serde_json::json!({"type": "exit", "code": code})
            .to_string()
            .into(),
    )
}

/// text 帧只认 resize；其余控制类型与非法 JSON 直接忽略。
fn apply_control(terminal: &Terminal, text: &str) {
    #[derive(Deserialize)]
    struct Control<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
    }
    let Ok(control) = serde_json::from_str::<Control<'_>>(text) else {
        return;
    };
    if control.kind == "resize" {
        terminal.resize(control.cols, control.rows);
    }
}

fn canonical_dir(raw: &str) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    canonical.is_dir().then_some(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_input_waits_for_capacity_without_losing_bytes() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let bytes = vec![0xab; INPUT_CHUNK_BYTES + 1];
        let mut write = std::pin::pin!(queue_input(&tx, &bytes));
        assert!(futures_util::poll!(&mut write).is_pending());
        assert_eq!(rx.try_recv().unwrap(), &bytes[..INPUT_CHUNK_BYTES]);
        write.await;
        assert_eq!(rx.try_recv().unwrap(), [0xab]);
    }

    #[test]
    fn concurrent_reservations_include_starting_terminals() {
        let terminals = Terminals::default();
        let held: Vec<_> = (0..MAX_TERMINALS - 1)
            .map(|_| terminals.reserve().unwrap())
            .collect();
        let barrier = std::sync::Barrier::new(2);
        let permits = std::thread::scope(|scope| {
            let reserve = || {
                barrier.wait();
                terminals.reserve()
            };
            let left = scope.spawn(reserve);
            let right = scope.spawn(reserve);
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(permits.iter().filter(|permit| permit.is_some()).count(), 1);
        assert!(terminals.reserve().is_none());
        drop(permits);
        assert!(terminals.reserve().is_some(), "失败或移除后应释放名额");
        drop(held);
        assert_eq!(terminals.slots.available_permits(), MAX_TERMINALS);
    }

    #[test]
    fn scrollback_caps_and_aligns_eviction_to_newline() {
        let mut scroll = Scrollback::new();
        // 第一段末尾带换行：淘汰应对齐到它之后，不切碎 ANSI/UTF-8。
        let mut first = vec![b'x'; SCROLLBACK_BYTES / 2];
        first.extend_from_slice(b"\n");
        scroll.append(&first);
        let mut second = vec![b'y'; SCROLLBACK_BYTES];
        second.extend_from_slice(b"tail");
        scroll.append(&second);
        let snapshot = scroll.snapshot();
        assert!(snapshot.len() <= SCROLLBACK_BYTES);
        assert_eq!(snapshot.last(), Some(&b'l'));

        // 缓冲内无换行时按裸过量字节淘汰，仍不越上限。
        let mut scroll = Scrollback::new();
        scroll.append(&vec![b'z'; SCROLLBACK_BYTES + 10]);
        assert_eq!(scroll.snapshot().len(), SCROLLBACK_BYTES);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pty_tail_output_is_broadcast_before_exit() {
        let cwd = tempfile::tempdir().expect("临时目录");
        let terminal =
            spawn(cwd.path().to_path_buf(), 1, 80, 24, &Default::default()).expect("启动终端");
        let mut events = terminal.events.subscribe();
        terminal
            .write(b"head -c 262144 /dev/zero; printf 'TAIL_%s\\n' 'OUTPUT'; exit\n")
            .await;

        let mut output = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
                Ok(Ok(TermEvent::Output(bytes))) => output.extend_from_slice(&bytes),
                Ok(Ok(TermEvent::Exit(_))) => break,
                Ok(Err(error)) => {
                    terminal.kill();
                    panic!("接收终端事件失败: {error}");
                }
                Err(_) => {
                    terminal.kill();
                    panic!("等待终端输出和退出事件超时");
                }
            }
        }
        assert!(
            output
                .windows(b"TAIL_OUTPUT".len())
                .any(|window| window == b"TAIL_OUTPUT"),
            "Exit 前应收到命令产生的尾部输出，实际输出: {:?}",
            String::from_utf8_lossy(&output)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_releases_terminal_threads_with_background_slave_holder() {
        let cwd = tempfile::tempdir().expect("临时目录");
        let terminal =
            spawn(cwd.path().to_path_buf(), 1, 80, 24, &Default::default()).expect("启动终端");
        // trap '' HUP 让 shell 无视 SIGHUP，迫使 kill() 走升级 SIGKILL 的路径；
        // sleep 后台常驻并继承持有 slave fd，covering 孙进程占 slave 的场景。
        terminal.write(b"trap '' HUP\nsleep 300 &\n").await;

        // 等待命令回显并留出启动后台进程的时间，使其继续持有 slave fd。
        let delivery_deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if terminal
                .state
                .lock()
                .expect("终端状态锁")
                .scroll
                .snapshot()
                .windows(b"sleep 300 &".len())
                .any(|window| window == b"sleep 300 &")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < delivery_deadline,
                "终端未收到后台命令"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(100));

        terminal.kill();
        let exit_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&terminal) != 1 {
            assert!(
                std::time::Instant::now() < exit_deadline,
                "kill 后终端线程未退出，Arc 引用数仍为 {}，退出状态为 {:?}",
                Arc::strong_count(&terminal),
                terminal.state.lock().expect("终端状态锁").exit
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // 写线程不持有 Arc，单独靠完成通知确认它也退出了。
        terminal
            .writer_done
            .lock()
            .expect("写线程通知锁")
            .recv_timeout(Duration::from_secs(2))
            .expect("kill 后写线程未退出");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_escalation_terminates_foreground_job() {
        let cwd = tempfile::tempdir().expect("临时目录");
        let terminal =
            spawn(cwd.path().to_path_buf(), 1, 80, 24, &Default::default()).expect("启动终端");
        // shell 无视 SIGHUP，再跑常驻前台作业：作业控制会把它切进独立的前台进程组。
        // set -m 显式开作业控制，用户登录配置里的 set +m 不干扰测试。
        terminal.write(b"trap '' HUP\nset -m\nsleep 300\n").await;

        // 等前台进程组从 shell 切到 sleep 的组，拿到要验证的组号。
        let shell_pid = terminal.child_pid.expect("缺少子进程 PID");
        let switch_deadline = std::time::Instant::now() + Duration::from_secs(2);
        let fg_pgid = loop {
            let pgid = terminal
                .master
                .lock()
                .expect("master 锁")
                .process_group_leader();
            if let Some(pgid) = pgid
                && pgid != shell_pid
            {
                break pgid;
            }
            assert!(
                std::time::Instant::now() < switch_deadline,
                "前台进程组未切换到 sleep"
            );
            std::thread::sleep(Duration::from_millis(20));
        };

        terminal.kill();
        // 升级线程读到的前台组必须在 shell 被杀前取到；SIGKILL 送达后组内不再有存活成员。
        // 已退出未回收的僵尸 kill(pid,0) 仍返回成功，ps 里标 Z 的按死亡处理。
        let dead_deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let alive = unsafe { libc::kill(fg_pgid, 0) } == 0 && {
                let stat = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", fg_pgid.to_string().as_str()])
                    .output()
                    .ok()
                    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                    .unwrap_or_default();
                !stat.starts_with('Z')
            };
            if !alive {
                break;
            }
            assert!(
                std::time::Instant::now() < dead_deadline,
                "前台作业在终端删除后仍存活"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
