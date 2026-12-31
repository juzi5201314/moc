//! 每条连接只有一个任务读写套接字。上传受阻或上层暂停消费时，仍能处理对端的控制帧。
use std::future::poll_fn;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use moc_i18n::t;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::WebSocketStream;
use tungstenite::protocol::frame::{Fragment, Frame, coding::Data};
use tungstenite::{Error, Message, Utf8Bytes};

use crate::LlmError;

const FRAGMENT_BYTES: usize = 1024 * 1024;
const READ_AHEAD_BYTES: usize = 1024 * 1024;
const RECEIVE_BATCH: usize = 32;

type Event = Result<Message, LlmError>;

struct Upload {
    text: Utf8Bytes,
    deadline: Instant,
    sent: oneshot::Sender<Result<(), LlmError>>,
}

pub(super) struct Socket {
    uploads: mpsc::Sender<Upload>,
    messages: mpsc::UnboundedReceiver<Event>,
    task: JoinHandle<()>,
}

impl Socket {
    pub(super) fn new<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: WebSocketStream<S>,
    ) -> Self {
        let (uploads, requests) = mpsc::channel(1);
        let (sender, messages) = mpsc::unbounded_channel();
        let driver = Driver {
            stream,
            sender,
            queued_pongs: 0,
            read_ahead: None,
        };
        Self {
            uploads,
            messages,
            task: tokio::spawn(driver.run(requests)),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        self.task.is_finished()
    }

    pub(super) async fn send(&mut self, text: String, timeout: Duration) -> Result<(), LlmError> {
        let (sent, result) = oneshot::channel();
        let upload = Upload {
            text: text.into(),
            deadline: Instant::now() + timeout,
            sent,
        };
        if self.uploads.send(upload).await.is_ok()
            && let Ok(result) = result.await
        {
            return result;
        }
        // 空闲期间已经断开：只取原始读错误，不把上一条响应的关闭码归给新请求。
        while let Ok(message) = self.messages.try_recv() {
            message?;
        }
        Err(stream_error(Error::ConnectionClosed))
    }

    pub(super) fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        self.messages.poll_recv(cx)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn stream_error(error: Error) -> LlmError {
    LlmError::Stream(error.to_string())
}

fn frames(text: Utf8Bytes) -> impl Iterator<Item = Message> {
    let mut first = true;
    let mut bytes = Bytes::from(text);
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let opcode = if std::mem::take(&mut first) {
            Data::Text
        } else {
            Data::Continue
        };
        let part = bytes.split_to(bytes.len().min(FRAGMENT_BYTES));
        let end = if bytes.is_empty() {
            Fragment::Final
        } else {
            Fragment::More
        };
        Some(Message::Frame(Frame::message_fragment(part, opcode, end)))
    })
}

struct Driver<S> {
    stream: WebSocketStream<S>,
    sender: mpsc::UnboundedSender<Event>,
    queued_pongs: usize,
    // 上传期间消费者还在等写完，限制跨分片累计预读量，不能让连续入站消息饿死写端。
    read_ahead: Option<usize>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Driver<S> {
    fn poll_incoming(&mut self, cx: &mut Context<'_>, draining: bool) -> Poll<Result<(), Error>> {
        if !draining && self.queued_pongs > 0 && self.stream.poll_flush_unpin(cx)?.is_ready() {
            self.queued_pongs = 0;
        }
        for _ in 0..RECEIVE_BATCH {
            if self.read_ahead == Some(0) {
                return Poll::Ready(Ok(()));
            }
            if !draining && self.queued_pongs >= RECEIVE_BATCH {
                return Poll::Pending;
            }
            let next = self.stream.poll_next_unpin(cx);
            if draining && next.is_pending() {
                return Poll::Ready(Ok(()));
            }
            let message = ready!(next).ok_or(Error::ConnectionClosed)??;
            if let Some(remaining) = &mut self.read_ahead
                && (draining || !matches!(message, Message::Ping(_) | Message::Pong(_)))
            {
                *remaining = remaining.saturating_sub(message.len() + size_of::<Message>());
            }
            match message {
                Message::Ping(_) => {
                    // tungstenite 已经排入 Pong。先刷它，再开始下一片正文。
                    match self.stream.poll_flush_unpin(cx) {
                        Poll::Ready(Ok(())) => self.queued_pongs = 0,
                        Poll::Ready(Err(err)) if !draining => return Poll::Ready(Err(err)),
                        _ => self.queued_pongs += 1,
                    }
                }
                Message::Pong(_) => {}
                other => {
                    let closed = other.is_close();
                    if self.sender.send(Ok(other)).is_err() || closed {
                        return Poll::Ready(Err(Error::ConnectionClosed));
                    }
                }
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    async fn write(&mut self, message: Message, started: &mut bool) -> Result<(), Error> {
        let mut pending = Some(message);
        let mut first_poll = true;
        poll_fn(|cx| {
            let read_first = std::mem::take(&mut first_poll);
            if read_first {
                let _ = self.poll_incoming(cx, false)?;
            }
            if pending.is_some() && self.stream.poll_ready_unpin(cx)?.is_ready() {
                let result = self.stream.start_send_unpin(pending.take().unwrap());
                // I/O 错误也可能发生在部分帧头已发送之后。
                *started |= matches!(result, Ok(()) | Err(Error::Io(_)));
                result?;
            }
            if pending.is_none() && self.stream.poll_flush_unpin(cx)?.is_ready() {
                return Poll::Ready(Ok(()));
            }
            if !read_first {
                let _ = self.poll_incoming(cx, false)?;
            }
            Poll::Pending
        })
        .await
    }

    async fn run(mut self, mut requests: mpsc::Receiver<Upload>) {
        loop {
            let Some(Upload {
                text,
                deadline,
                sent,
            }) = (tokio::select! {
                biased;
                request = requests.recv() => request,
                result = poll_fn(|cx| self.poll_incoming(cx, false)) => {
                    if let Err(error) = result {
                        let _ = self.sender.send(Err(stream_error(error)));
                    }
                    return;
                }
            })
            else {
                return;
            };
            let mut started = false;
            self.read_ahead = Some(READ_AHEAD_BYTES);
            let write = async {
                if text.len() <= FRAGMENT_BYTES {
                    self.write(Message::Text(text), &mut started).await?;
                } else {
                    for frame in frames(text) {
                        self.write(frame, &mut started).await?;
                    }
                }
                Ok(())
            };
            let error = match timeout_at(deadline, write).await {
                Ok(Ok(())) => {
                    self.read_ahead = None;
                    let _ = sent.send(Ok(()));
                    continue;
                }
                Ok(Err(error)) => {
                    if started && !matches!(error, Error::ConnectionClosed) {
                        let _ =
                            timeout_at(deadline, poll_fn(|cx| self.poll_incoming(cx, true))).await;
                    }
                    stream_error(error)
                }
                Err(_) => LlmError::timeout(t!("llm.err.ws_send_timeout").into_owned()),
            };
            if started {
                // 已发出部分请求时，先让解码器处理服务端提前发来的错误或终态，再报告本地写错误。
                let _ = self.sender.send(Err(error));
                let _ = sent.send(Ok(()));
            } else {
                let _ = sent.send(Err(error));
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tungstenite::protocol::Role;

    #[tokio::test]
    async fn pong_precedes_the_last_fragment_of_a_backpressured_upload() {
        let (client, server) = tokio::io::duplex(1024);
        let mut socket =
            Socket::new(WebSocketStream::from_raw_socket(client, Role::Client, None).await);
        let mut peer =
            WebSocketStream::from_raw_socket(BufReader::new(server), Role::Server, None).await;
        // UTF-8 字符横跨分片，组装后仍必须是同一条完整的文本消息。
        let text = "中".repeat(FRAGMENT_BYTES / 3 + 100);
        let receive = async {
            peer.get_mut().fill_buf().await.unwrap();
            let ping = Bytes::from_static(b"ping");
            peer.send(Message::Ping(ping.clone())).await.unwrap();
            assert_eq!(peer.next().await.unwrap().unwrap(), Message::Pong(ping));
            assert_eq!(peer.next().await.unwrap().unwrap().to_text().unwrap(), text);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let (sent, ()) =
                tokio::join!(socket.send(text.clone(), Duration::from_secs(4)), receive);
            sent.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn premature_reply_survives_an_interrupted_upload() {
        let (client, server) = tokio::io::duplex(1024);
        let mut socket =
            Socket::new(WebSocketStream::from_raw_socket(client, Role::Client, None).await);
        let mut peer =
            WebSocketStream::from_raw_socket(BufReader::new(server), Role::Server, None).await;
        let reply = Message::text(r#"{"type":"error","status":429}"#);
        let reject = async {
            peer.get_mut().fill_buf().await.unwrap();
            peer.send(reply.clone()).await.unwrap();
            drop(peer);
        };
        let (sent, ()) = tokio::join!(
            socket.send("x".repeat(4096), Duration::from_secs(2)),
            reject
        );
        sent.unwrap();
        assert_eq!(
            poll_fn(|cx| socket.poll_next(cx)).await.unwrap().unwrap(),
            reply
        );
        assert!(poll_fn(|cx| socket.poll_next(cx)).await.unwrap().is_err());
    }
}
