//! 切换时只替换接收新连接的套接字，保留现有回环连接及工作台端口。

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

pub type Rebind = (bool, oneshot::Sender<bool>);

pub(crate) async fn request(tx: &mpsc::Sender<Rebind>, lan: bool) -> bool {
    let (reply, result) = oneshot::channel();
    tx.send((lan, reply)).await.is_ok() && result.await == Ok(true)
}

/// 内嵌模式由 Axum 驱动切换；共享模式由启动端在同一个接收循环中处理控制流。
pub(crate) struct LocalListener {
    tcp: WebListener,
    changes: mpsc::Receiver<Rebind>,
}

impl LocalListener {
    pub(crate) fn new(socket: TcpListener) -> io::Result<(Self, mpsc::Sender<Rebind>)> {
        let (tx, changes) = mpsc::channel(1);
        let tcp = WebListener::new(socket)?;
        Ok((Self { tcp, changes }, tx))
    }
}

impl axum::serve::Listener for LocalListener {
    type Io = WebStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (WebStream, SocketAddr) {
        loop {
            tokio::select! {
                biased;
                Some((lan, reply)) = self.changes.recv() => {
                    let _ = reply.send(self.tcp.rebind(lan).await);
                }
                accepted = self.tcp.accept() => return accepted,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.tcp.addr)
    }
}

pub struct WebListener {
    socket: Option<TcpListener>,
    addr: SocketAddr,
    lan: CancellationToken,
}

impl WebListener {
    pub(crate) fn new(socket: TcpListener) -> io::Result<Self> {
        Ok(Self {
            addr: socket.local_addr()?,
            socket: Some(socket),
            lan: CancellationToken::new(),
        })
    }

    pub async fn rebind(&mut self, lan: bool) -> bool {
        let ip = if lan {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let next = SocketAddr::from((ip, self.addr.port()));
        if self.addr == next && self.socket.is_some() {
            return true;
        }
        // 通配地址和回环地址不能同时占用同一端口。热切换禁止退回随机端口。
        drop(self.socket.take());
        match TcpListener::bind(next).await {
            Ok(socket) => {
                self.socket = Some(socket);
                self.addr = next;
                if !lan {
                    self.lan.cancel();
                    self.lan = CancellationToken::new();
                }
                true
            }
            Err(error) => {
                tracing::warn!(%error, %next, "切换 Web 监听范围失败，恢复原地址");
                self.socket = TcpListener::bind(self.addr).await.ok();
                false
            }
        }
    }

    pub async fn accept(&mut self) -> (WebStream, SocketAddr) {
        // 极少数情况下原地址也被抢占，只尝试恢复原端口。
        let socket = loop {
            if let Some(socket) = &mut self.socket {
                break socket;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            self.socket = TcpListener::bind(self.addr).await.ok();
        };
        let (tcp, peer) = axum::serve::Listener::accept(socket).await;
        let stop = (!peer.ip().is_loopback()).then(|| Box::pin(self.lan.clone().cancelled_owned()));
        (WebStream { tcp, stop }, peer)
    }
}

/// 关闭局域网时也唤醒尚未发送 HTTP 请求的连接和空闲长连接。
pub struct WebStream {
    tcp: TcpStream,
    stop: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
}

impl WebStream {
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(stop) = &mut self.stop
            && stop.as_mut().poll(cx).is_ready()
        {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }
}

impl AsyncRead for WebStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for WebStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}
