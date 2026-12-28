//! 双模 CDP 1.3 传输层：
//! - **Pipe 模式**（Linux / macOS 本机托管默认）：经 fd 3（子进程读）/ fd 4（子进程写）传 `\0` 分隔 JSON 帧，零 TCP 端口监听；
//! - **WebSocket 模式**（Windows / WSL2→Windows / 外部 `cdp_url` 附加）：经 `tokio-tungstenite` 传输文本 JSON 帧。

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

use crate::BrowserError;

/// 单条 CDP 消息的最大允许字节数（64 MiB，覆盖高分辨率 PNG 截屏与大快照）。
pub const MAX_CDP_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// 持有底层读写后台任务，Drop 时自动中止。
pub struct CdpTransportTasks {
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for CdpTransportTasks {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// 抽象的双向 CDP 文本帧传输信道（屏蔽 Pipe 与 WebSocket 差异）。
pub struct CdpTransport {
    pub tx: mpsc::Sender<String>,
    pub rx: mpsc::Receiver<Result<String, BrowserError>>,
    tasks: CdpTransportTasks,
}

impl CdpTransport {
    /// 拆出收发端与任务守卫，避免提前触发 `Drop` 中止底层读写任务。
    pub fn into_parts(
        self,
    ) -> (
        mpsc::Sender<String>,
        mpsc::Receiver<Result<String, BrowserError>>,
        CdpTransportTasks,
    ) {
        (self.tx, self.rx, self.tasks)
    }

    /// 基于任意 `AsyncRead` + `AsyncWrite` 构造 `\0` 分隔的 Pipe 传输（用于真实 fd 3/4 管道与内存单测）。
    pub fn from_nul_pipe<R, W>(reader: R, mut writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::channel::<String>(32);
        let (in_tx, in_rx) = mpsc::channel::<Result<String, BrowserError>>(4);

        let write_task = tokio::spawn(async move {
            while let Some(payload) = out_rx.recv().await {
                if payload.as_bytes().contains(&0) {
                    tracing::warn!("CDP pipe payload 包含非法 NUL 字节，已丢弃");
                    continue;
                }
                if writer.write_all(payload.as_bytes()).await.is_err()
                    || writer.write_all(&[0u8]).await.is_err()
                    || writer.flush().await.is_err()
                {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });

        let read_task = tokio::spawn(async move {
            let mut buf_reader = BufReader::with_capacity(64 * 1024, reader);
            let mut frame = Vec::with_capacity(4096);
            loop {
                frame.clear();
                match read_nul_frame(&mut buf_reader, &mut frame, MAX_CDP_FRAME_BYTES).await {
                    Ok(true) => match String::from_utf8(std::mem::take(&mut frame)) {
                        Ok(text) => {
                            if in_tx.send(Ok(text)).await.is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = in_tx
                                .send(Err(BrowserError::Transport(format!(
                                    "invalid UTF-8 CDP pipe frame: {err}"
                                ))))
                                .await;
                            break;
                        }
                    },
                    Ok(false) => break,
                    Err(err) => {
                        let _ = in_tx.send(Err(err)).await;
                        break;
                    }
                }
            }
        });

        Self {
            tx: out_tx,
            rx: in_rx,
            tasks: CdpTransportTasks {
                tasks: vec![write_task, read_task],
            },
        }
    }

    /// 连接到指定 `ws://` / `wss://` CDP 端点。
    pub async fn connect_websocket(url: &str) -> Result<Self, BrowserError> {
        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(MAX_CDP_FRAME_BYTES);
        ws_config.max_frame_size = Some(MAX_CDP_FRAME_BYTES);

        let (stream, _) = tokio_tungstenite::connect_async_with_config(url, Some(ws_config), true)
            .await
            .map_err(|err| {
                BrowserError::Transport(format!("failed to connect CDP WebSocket `{url}`: {err}"))
            })?;

        Ok(Self::from_ws_stream(stream))
    }

    /// 从任意已建立的 tungstenite `WebSocketStream` 构造传输（便于本地 mock WS 单测）。
    pub fn from_ws_stream<S>(stream: tokio_tungstenite::WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sink, mut source) = stream.split();
        let (out_tx, mut out_rx) = mpsc::channel::<String>(32);
        let (in_tx, in_rx) = mpsc::channel::<Result<String, BrowserError>>(4);

        let write_task = tokio::spawn(async move {
            while let Some(payload) = out_rx.recv().await {
                if sink.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let read_task = tokio::spawn(async move {
            while let Some(item) = source.next().await {
                match item {
                    Ok(Message::Text(text)) => {
                        if in_tx.send(Ok(text.to_string())).await.is_err() {
                            break;
                        }
                    }
                    Ok(Message::Binary(bytes)) => match String::from_utf8(bytes.to_vec()) {
                        Ok(text) => {
                            if in_tx.send(Ok(text)).await.is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = in_tx
                                .send(Err(BrowserError::Transport(format!(
                                    "invalid UTF-8 CDP WebSocket frame: {err}"
                                ))))
                                .await;
                            break;
                        }
                    },
                    Ok(Message::Close(_)) => break,
                    Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                    Err(err) => {
                        let _ = in_tx
                            .send(Err(BrowserError::Transport(format!(
                                "CDP WebSocket read error: {err}"
                            ))))
                            .await;
                        break;
                    }
                }
            }
        });

        Self {
            tx: out_tx,
            rx: in_rx,
            tasks: CdpTransportTasks {
                tasks: vec![write_task, read_task],
            },
        }
    }
}

/// 逐块读取直至 `\0` 终止符；在扩展缓冲前强制上限校验防止 OOM。
pub async fn read_nul_frame<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool, BrowserError> {
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|err| BrowserError::Transport(format!("CDP pipe read error: {err}")))?;
        if available.is_empty() {
            return if out.is_empty() {
                Ok(false)
            } else {
                Err(BrowserError::Transport(
                    "CDP pipe closed mid-frame without NUL terminator".into(),
                ))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == 0) {
            if out.len() + pos > max_bytes {
                return Err(BrowserError::Transport(format!(
                    "CDP pipe frame exceeds {max_bytes} byte limit"
                )));
            }
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(true);
        }
        let len = available.len();
        if out.len() + len > max_bytes {
            return Err(BrowserError::Transport(format!(
                "CDP pipe frame exceeds {max_bytes} byte limit"
            )));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

/// Unix 专用：以 `--remote-debugging-pipe` 启动子进程，将管道绑定到子进程的 fd 3（读）和 fd 4（写）。
#[cfg(unix)]
pub fn spawn_chromium_pipe(
    program: &std::path::Path,
    args: &[String],
) -> Result<(tokio::process::Child, CdpTransport), BrowserError> {
    spawn_chromium_pipe_with_proxy(program, args, &Default::default())
}

#[cfg(unix)]
pub(crate) fn spawn_chromium_pipe_with_proxy(
    program: &std::path::Path,
    args: &[String],
    route: &moc_network::Route,
) -> Result<(tokio::process::Child, CdpTransport), BrowserError> {
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

    fn make_cloexec_pipe() -> Result<(OwnedFd, OwnedFd), BrowserError> {
        let mut fds = [0 as libc::c_int; 2];
        let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if rc != 0 {
            return Err(BrowserError::Io(std::io::Error::last_os_error()));
        }
        for fd in fds {
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(BrowserError::Io(err));
            }
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    // p2c: 父写 p2c_write -> 子进程从 fd 3 读；c2p: 子进程向 fd 4 写 -> 父从 c2p_read 读。
    let (p2c_read, p2c_write) = make_cloexec_pipe()?;
    let (c2p_read, c2p_write) = make_cloexec_pipe()?;

    // 非阻塞模式是 tokio::net::unix::pipe 的前置要求。
    for fd in [&p2c_write, &c2p_read] {
        use std::os::fd::AsRawFd;
        let raw = fd.as_raw_fd();
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(BrowserError::Io(std::io::Error::last_os_error()));
        }
    }

    let child_read_raw = p2c_read.into_raw_fd();
    let child_write_raw = c2p_write.into_raw_fd();

    let mut command = tokio::process::Command::new(program);
    route.apply(command.as_std_mut());
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        // 重定向 stderr 到空设备，避免无人消费管道导致 Chromium 写满缓冲后死锁阻塞。
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    // SAFETY: pre_exec 仅调用 async-signal-safe 的 POSIX dup2/fcntl/close/prctl。
    unsafe {
        command.pre_exec(move || {
            let mut r = child_read_raw;
            let mut w = child_write_raw;

            // 防止 r == 4 时 dup2(r, 3) 之前或之后与目标 fd 冲突。
            if r == 4 {
                let duped = libc::dup(r);
                if duped < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                r = duped;
            }
            if w == 3 {
                let duped = libc::dup(w);
                if duped < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                w = duped;
            }

            if r != 3 && libc::dup2(r, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }

            if w != 4 && libc::dup2(w, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::fcntl(4, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }

            if r != 3 && r != 4 {
                libc::close(r);
            }
            if w != 3 && w != 4 && w != r {
                libc::close(w);
            }

            // Linux 下父进程意外退出时内核自动向托管浏览器发 SIGKILL，杜绝孤儿进程。
            #[cfg(target_os = "linux")]
            {
                let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            }
            Ok(())
        });
    }

    let spawn_result = command.spawn();
    // 父进程必须关闭子进程端 fd，否则子进程退出后读端收不到 EOF。
    unsafe {
        libc::close(child_read_raw);
        libc::close(child_write_raw);
    }

    let child = spawn_result.map_err(|err| {
        BrowserError::Launch(format!(
            "failed to launch `{}` with --remote-debugging-pipe: {err}",
            program.display()
        ))
    })?;

    let pipe_sender =
        tokio::net::unix::pipe::Sender::from_owned_fd(p2c_write).map_err(BrowserError::Io)?;
    let pipe_receiver =
        tokio::net::unix::pipe::Receiver::from_owned_fd(c2p_read).map_err(BrowserError::Io)?;
    let transport = CdpTransport::from_nul_pipe(pipe_receiver, pipe_sender);
    Ok((child, transport))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nul_pipe_round_trip_and_frame_limit() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);

        let mut client = CdpTransport::from_nul_pipe(cr, cw);
        let mut server = CdpTransport::from_nul_pipe(sr, sw);

        client
            .tx
            .try_send(r#"{"id":1,"method":"Browser.getVersion"}"#.into())
            .unwrap();
        let req = server.rx.recv().await.unwrap().unwrap();
        assert_eq!(req, r#"{"id":1,"method":"Browser.getVersion"}"#);

        server
            .tx
            .try_send(r#"{"id":1,"result":{"product":"Chrome/136"}}"#.into())
            .unwrap();
        let resp = client.rx.recv().await.unwrap().unwrap();
        assert_eq!(resp, r#"{"id":1,"result":{"product":"Chrome/136"}}"#);

        // 验证超限帧被及时拒绝
        let mut oversized = BufReader::new(std::io::Cursor::new(b"1234567890\0".as_slice()));
        let mut buf = Vec::new();
        assert!(read_nul_frame(&mut oversized, &mut buf, 4).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_chromium_pipe_does_not_block_on_heavy_stderr_output() {
        let script = "head -c 1048576 /dev/zero | tr '\\0' 'E' >&2; printf 'ready\\0' >&4";
        let (mut child, mut transport) = spawn_chromium_pipe(
            std::path::Path::new("/bin/sh"),
            &["-c".to_owned(), script.to_owned()],
        )
        .expect("spawn pipe test helper");

        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), transport.rx.recv())
            .await
            .expect("子进程写 1 MiB stderr 不应阻塞 CDP 帧接收")
            .expect("应收到 CDP 帧")
            .expect("CDP 帧应为合法 UTF-8");
        assert_eq!(frame, "ready");
        let _ = child.wait().await;
    }
}
