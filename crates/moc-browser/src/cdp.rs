//! 多路复用 CDP 1.3 客户端：请求/响应关联、`sessionId` 路由与异步事件广播。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::BrowserError;
use crate::transport::{CdpTransport, CdpTransportTasks};

/// 默认单条 CDP 命令超时。
const DEFAULT_CDP_TIMEOUT: Duration = Duration::from_secs(30);
/// 每个事件至少占一格；按原始帧大小向上取整，所有可靠订阅共享 64 MiB 预算。
const EVENT_SLOT_BYTES: usize = 64 * 1024;
const EVENT_SLOTS: usize = crate::transport::MAX_CDP_FRAME_BYTES / EVENT_SLOT_BYTES;

struct QueuedEvent {
    event: Arc<CdpEvent>,
    _budget: tokio::sync::OwnedSemaphorePermit,
}

/// 来自浏览器的 CDP 事件（含扁平化 `sessionId` 路由标识）。
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub session_id: Option<String>,
    pub method: String,
    pub params: Value,
}

type PendingMap = Mutex<HashMap<u64, oneshot::Sender<Result<Value, BrowserError>>>>;

/// 调用方取消 future 时也要撤销应答槽位，不能依赖浏览器最终回复。
struct PendingCall<'a> {
    map: &'a PendingMap,
    id: u64,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.map.lock().remove(&self.id);
    }
}

struct ReliableSub {
    id: u64,
    tx: mpsc::Sender<Arc<QueuedEvent>>,
    /// 跳过高带宽 `Page.screencastFrame` 事件，避免不消费视频流的路由任务被反复唤醒。
    skip_screencast: bool,
}

type ReliableSubList = Mutex<Vec<ReliableSub>>;

/// 可靠订阅不会因 Lagged 丢失控制事件。消费者积压时，背压沿传输层传到浏览器。
pub struct ReliableEventSubscription {
    id: u64,
    rx: mpsc::Receiver<Arc<QueuedEvent>>,
    subs: Weak<ReliableSubList>,
}

impl ReliableEventSubscription {
    pub async fn recv(&mut self) -> Option<Arc<CdpEvent>> {
        self.rx.recv().await.map(|queued| Arc::clone(&queued.event))
    }
}

impl Drop for ReliableEventSubscription {
    fn drop(&mut self) {
        if let Some(subs) = self.subs.upgrade() {
            subs.lock().retain(|sub| sub.id != self.id);
        }
    }
}

/// 共享 CDP 1.3 客户端句柄；线程安全、可廉价克隆。
#[derive(Clone)]
pub struct CdpClient {
    inner: Arc<CdpClientInner>,
}

struct CdpClientInner {
    next_id: AtomicU64,
    next_sub_id: AtomicU64,
    alive: AtomicBool,
    tx: mpsc::Sender<String>,
    pending: Arc<PendingMap>,
    events: broadcast::Sender<Arc<CdpEvent>>,
    reliable_subs: Arc<ReliableSubList>,
    _transport_guard: Mutex<Option<CdpTransportGuard>>,
}

struct CdpTransportGuard {
    reader_task: tokio::task::JoinHandle<()>,
    _transport_tasks: CdpTransportTasks,
}

impl Drop for CdpTransportGuard {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

impl CdpClient {
    /// 基于已建立的 `CdpTransport` 启动 CDP 1.3 多路复用分发循环。
    pub fn new(transport: CdpTransport) -> Self {
        let (tx, mut rx, transport_tasks) = transport.into_parts();
        let pending: Arc<PendingMap> = Arc::new(Mutex::new(HashMap::new()));
        // 常规事件统一走 reliable_subs；广播环仅作短命等待/测试用，容量缩至 64 且无订阅者时不入队。
        let (events, _) = broadcast::channel::<Arc<CdpEvent>>(64);
        let reliable_subs: Arc<ReliableSubList> = Arc::new(Mutex::new(Vec::new()));

        let inner = Arc::new(CdpClientInner {
            next_id: AtomicU64::new(1),
            next_sub_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            tx,
            pending: Arc::clone(&pending),
            events: events.clone(),
            reliable_subs: Arc::clone(&reliable_subs),
            _transport_guard: Mutex::new(None),
        });

        let weak = Arc::downgrade(&inner);
        let reader_pending = Arc::clone(&pending);
        let reader_events = events;
        let reader_reliable = Arc::clone(&reliable_subs);

        let reader_task = tokio::spawn(async move {
            let budget = Arc::new(tokio::sync::Semaphore::new(EVENT_SLOTS));
            while let Some(frame) = rx.recv().await {
                match frame {
                    Ok(raw) => {
                        if raw.len() > crate::transport::MAX_CDP_FRAME_BYTES {
                            tracing::warn!("CDP 帧超过容量上限，关闭连接");
                            break;
                        }
                        let Ok(mut msg) = serde_json::from_str::<Value>(&raw) else {
                            tracing::debug!("忽略非法 CDP JSON 帧");
                            continue;
                        };
                        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                            let sender = reader_pending.lock().remove(&id);
                            if let Some(sender) = sender {
                                if let Some(err) = msg.get("error") {
                                    let code =
                                        err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
                                    let message = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("unknown CDP error")
                                        .to_owned();
                                    let _ = sender.send(Err(BrowserError::Cdp { code, message }));
                                } else {
                                    let result =
                                        msg.get_mut("result").map(Value::take).unwrap_or(json!({}));
                                    let _ = sender.send(Ok(result));
                                }
                            }
                        } else if let Some(method) =
                            msg.get("method").and_then(Value::as_str).map(str::to_owned)
                        {
                            let session_id = msg
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let params =
                                msg.get_mut("params").map(Value::take).unwrap_or(json!({}));
                            let is_screencast = method == "Page.screencastFrame";
                            let event = Arc::new(CdpEvent {
                                session_id,
                                method,
                                params,
                            });
                            // 所有订阅取走同一个事件后才退还额度。等额度时不能持有订阅锁，
                            // 否则慢订阅即使被释放也无法唤醒投递者。
                            let slots = raw.len().div_ceil(EVENT_SLOT_BYTES);
                            debug_assert!((1..=EVENT_SLOTS).contains(&slots));
                            let Ok(Ok(permit)) = tokio::time::timeout(
                                DEFAULT_CDP_TIMEOUT,
                                Arc::clone(&budget).acquire_many_owned(slots as u32),
                            )
                            .await
                            else {
                                tracing::warn!("CDP 事件消费停滞，关闭连接以释放挂起请求");
                                break;
                            };
                            let queued = Arc::new(QueuedEvent {
                                event: Arc::clone(&event),
                                _budget: permit,
                            });
                            {
                                let mut subs = reader_reliable.lock();
                                subs.retain(|sub| {
                                    if is_screencast && sub.skip_screencast {
                                        !sub.tx.is_closed()
                                    } else {
                                        // 每个排队事件至少持有一格，取得新额度后队列必有空位。
                                        debug_assert!(sub.tx.capacity() > 0 || sub.tx.is_closed());
                                        sub.tx.try_send(Arc::clone(&queued)).is_ok()
                                    }
                                });
                            }
                            if !is_screencast && reader_events.receiver_count() > 0 {
                                let _ = reader_events.send(event);
                            }
                        }
                    }
                    Err(err) => {
                        tracing::debug!(%err, "CDP 传输层读取结束");
                        break;
                    }
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.alive.store(false, Ordering::Release);
            }
            // 先置 alive=false 再持 reliable_subs 锁清空，与 subscribe_reliable 保持严格同步消除 TOCTOU。
            reader_reliable.lock().clear();
            let mut map = reader_pending.lock();
            for (_, sender) in map.drain() {
                let _ = sender.send(Err(BrowserError::Transport("CDP connection closed".into())));
            }
        });

        *inner._transport_guard.lock() = Some(CdpTransportGuard {
            reader_task,
            _transport_tasks: transport_tasks,
        });

        Self { inner }
    }

    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Acquire)
    }

    /// 订阅非视频帧的 CDP 异步事件（广播语义，适用于短命状态等待）。
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<CdpEvent>> {
        self.inner.events.subscribe()
    }

    /// 建立可靠 CDP 事件订阅（包含 `Page.screencastFrame`）。
    pub fn subscribe_reliable(&self) -> ReliableEventSubscription {
        self.subscribe_reliable_inner(false)
    }

    /// 建立仅接收控制/网络/目标事件的可靠订阅（跳过高带宽 `Page.screencastFrame`）。
    pub fn subscribe_reliable_control(&self) -> ReliableEventSubscription {
        self.subscribe_reliable_inner(true)
    }

    fn subscribe_reliable_inner(&self, skip_screencast: bool) -> ReliableEventSubscription {
        let id = self.inner.next_sub_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(EVENT_SLOTS);
        {
            // 持锁期间再检查 alive，避免与连接关闭清空 reliable_subs 竞态导致泄漏未关闭通道。
            let mut subs = self.inner.reliable_subs.lock();
            if self.is_alive() {
                subs.push(ReliableSub {
                    id,
                    tx,
                    skip_screencast,
                });
            }
        }
        ReliableEventSubscription {
            id,
            rx,
            subs: Arc::downgrade(&self.inner.reliable_subs),
        }
    }

    /// 浏览器级 CDP 调用（不带 `sessionId`）。
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        self.call_inner(None, method, params, DEFAULT_CDP_TIMEOUT)
            .await
    }

    /// 带显式超时的浏览器级 CDP 调用（不带 `sessionId`）。
    pub async fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        self.call_inner(None, method, params, timeout).await
    }

    /// Target 级扁平化 CDP 调用（携带 `sessionId`）。
    pub async fn call_session(
        &self,
        session_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        self.call_inner(Some(session_id), method, params, DEFAULT_CDP_TIMEOUT)
            .await
    }

    /// 带显式超时的 Target 级 CDP 调用。
    pub async fn call_session_timeout(
        &self,
        session_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        self.call_inner(Some(session_id), method, params, timeout)
            .await
    }

    async fn call_inner(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        if !self.is_alive() {
            return Err(BrowserError::Transport("CDP connection is closed".into()));
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        let encoded = serde_json::to_string(&payload)
            .map_err(|err| BrowserError::Transport(err.to_string()))?;

        if encoded.len() > crate::transport::MAX_CDP_FRAME_BYTES {
            return Err(BrowserError::InvalidArgument(
                "CDP command exceeds frame size limit".into(),
            ));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let slot = tokio::time::timeout_at(deadline, self.inner.tx.reserve())
            .await
            .map_err(|_| BrowserError::Timeout(format!("CDP `{method}` send timed out")))?
            .map_err(|_| BrowserError::Transport("CDP outbound channel closed".into()))?;
        let (tx, rx) = oneshot::channel();
        {
            // 持 pending 锁复检 alive，与 reader_task / disconnect 的清理严格线性化，消除断连 TOCTOU。
            let mut pending = self.inner.pending.lock();
            if !self.is_alive() {
                return Err(BrowserError::Transport("CDP connection is closed".into()));
            }
            pending.insert(id, tx);
        }
        let _pending = PendingCall {
            map: &self.inner.pending,
            id,
        };
        slot.send(encoded);
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(BrowserError::Transport(
                "CDP response channel closed".into(),
            )),
            Err(_) => Err(BrowserError::Timeout(format!(
                "CDP `{method}` timed out after {}ms",
                timeout.as_millis()
            ))),
        }
    }

    /// 仅断开本地 CDP 传输与全部订阅/挂起请求，不向外部浏览器发送 `Browser.close`。
    pub fn disconnect(&self) {
        self.inner.alive.store(false, Ordering::Release);
        *self.inner._transport_guard.lock() = None;
        self.inner.reliable_subs.lock().clear();
        let mut pending = self.inner.pending.lock();
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err(BrowserError::Transport("CDP connection closed".into())));
        }
    }

    /// 优雅通知托管浏览器关闭并停止本地读写任务。
    pub async fn close(&self) {
        if self.is_alive() {
            let _ = self
                .call_inner(None, "Browser.close", json!({}), Duration::from_secs(2))
                .await;
        }
        self.disconnect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    #[tokio::test]
    async fn reliable_backpressure_preserves_order_and_releases_on_drop() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);
        let client = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
        let server = CdpTransport::from_nul_pipe(sr, sw);
        let mut reader = client.subscribe_reliable();
        let slow = client.subscribe_reliable_control();
        let send = tokio::spawn(async move {
            for i in 0..=EVENT_SLOTS {
                server
                    .tx
                    .send(json!({"method":"Fetch.requestPaused","params":{"i":i}}).to_string())
                    .await
                    .unwrap();
            }
            server
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            for i in 0..EVENT_SLOTS {
                assert_eq!(reader.recv().await.unwrap().params["i"], i);
            }
            let _server = send.await.unwrap();
            assert!(reader.rx.is_empty());
            drop(slow);
            assert_eq!(reader.recv().await.unwrap().params["i"], EVENT_SLOTS);
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn cdp_client_multiplexes_requests_sessions_and_events_over_pipe() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);

        let client = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
        let mut server = CdpTransport::from_nul_pipe(sr, sw);
        let mut events = client.subscribe();

        let mock_server = tokio::spawn(async move {
            while let Some(Ok(raw)) = server.rx.recv().await {
                let req: Value = serde_json::from_str(&raw).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap();
                let sid = req.get("sessionId").and_then(Value::as_str);
                match (method, sid) {
                    ("Browser.getVersion", None) => {
                        server
                            .tx
                            .try_send(
                                json!({"id": id, "result": {"product": "MockChrome/136"}})
                                    .to_string(),
                            )
                            .unwrap();
                    }
                    ("Page.navigate", Some("sess-1")) => {
                        server
                            .tx
                            .try_send(
                                json!({
                                    "method": "Page.loadEventFired",
                                    "sessionId": "sess-1",
                                    "params": {"timestamp": 42.0}
                                })
                                .to_string(),
                            )
                            .unwrap();
                        server
                            .tx
                            .try_send(json!({"id": id, "result": {"frameId": "F1"}}).to_string())
                            .unwrap();
                    }
                    _ => {
                        server
                            .tx
                            .try_send(
                                json!({"id": id, "error": {"code": -32601, "message": "not found"}})
                                    .to_string(),
                            )
                            .unwrap();
                    }
                }
            }
        });

        let ver = client.call("Browser.getVersion", json!({})).await.unwrap();
        assert_eq!(ver["product"], "MockChrome/136");

        let nav = client
            .call_session(
                "sess-1",
                "Page.navigate",
                json!({"url": "https://example.com"}),
            )
            .await
            .unwrap();
        assert_eq!(nav["frameId"], "F1");

        let ev = events.recv().await.unwrap();
        assert_eq!(ev.method, "Page.loadEventFired");
        assert_eq!(ev.session_id.as_deref(), Some("sess-1"));

        let err = client.call("Unknown.method", json!({})).await.unwrap_err();
        assert!(matches!(err, BrowserError::Cdp { code: -32601, .. }));

        drop(client);
        let _ = mock_server.await;
    }

    #[tokio::test]
    async fn cdp_client_round_trip_over_real_websocket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(raw))) = ws.next().await {
                let req: Value = serde_json::from_str(&raw).unwrap();
                let id = req["id"].as_u64().unwrap();
                ws.send(Message::Text(
                    json!({"id": id, "result": {"ok": true}}).to_string().into(),
                ))
                .await
                .unwrap();
            }
        });

        let transport = CdpTransport::connect_websocket(&format!("ws://{addr}"))
            .await
            .unwrap();
        let client = CdpClient::new(transport);
        let res = client.call("Runtime.enable", json!({})).await.unwrap();
        assert_eq!(res["ok"], true);
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn reliable_control_subscription_skips_screencast_frames_and_shares_arc() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);

        let client = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
        let server = CdpTransport::from_nul_pipe(sr, sw);
        let mut full = client.subscribe_reliable();
        let mut control = client.subscribe_reliable_control();
        let mut broadcast = client.subscribe();

        server
            .tx
            .try_send(
                json!({
                    "method": "Page.screencastFrame",
                    "sessionId": "cdp-1",
                    "params": {"sessionId": 1, "data": "AAAA"}
                })
                .to_string(),
            )
            .unwrap();
        server
            .tx
            .try_send(
                json!({
                    "method": "Fetch.requestPaused",
                    "sessionId": "cdp-1",
                    "params": {"requestId": "req-1"}
                })
                .to_string(),
            )
            .unwrap();

        let first_full = full.recv().await.unwrap();
        assert_eq!(first_full.method, "Page.screencastFrame");
        let second_full = full.recv().await.unwrap();
        assert_eq!(second_full.method, "Fetch.requestPaused");

        // 控制类可靠订阅与普通广播均跳过 Page.screencastFrame，且控制事件共享同一 Arc。
        let first_ctrl = control.recv().await.unwrap();
        assert_eq!(first_ctrl.method, "Fetch.requestPaused");
        assert!(Arc::ptr_eq(&second_full, &first_ctrl));
        let first_bcast = broadcast.recv().await.unwrap();
        assert_eq!(first_bcast.method, "Fetch.requestPaused");
        assert!(Arc::ptr_eq(&second_full, &first_bcast));
    }
}
