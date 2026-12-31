//! 服务端：路由器、握手门禁、读循环同步准入与连接生命周期。
//!
//! 路由用**显式 `match`**（不用宏、不做字符串反射）：方法表就是 crate 文档里那张表，
//! 新增方法时读代码的人能一眼看全所有分支。
//!
//! 每个请求的处理顺序：
//!
//! 1. 通道分流与并发门禁：控制/取消类与长驻等待操作不占用常规短请求槽位；
//!    常规请求受 [`ServerOptions::max_in_flight`] 约束，用尽时立即回 `-32000`，
//!    拒绝响应入队失败则关闭连接。
//! 2. 握手门禁：除 `initialize` / `ping` 外的请求在握手完成前 → `-32002`；
//!    重复 `initialize` → `-32600`；major 版本不一致 → `-32003`（附 `server_version`）。
//! 3. 读循环同步准入：已握手连接调用 [`AgentService::admit_operation`]，由 Core 同步登记
//!    操作身份与取消令牌，避免紧随其后的取消报文因调度顺序落空；占位冲突立即回 `-32011`。
//! 4. params 反序列化失败 → `-32602`，准入凭据随上下文 drop 自动释放占位，**不调用 core**。
//! 5. 分发：`ping` 由协议层自答；其余全部（含取消方法）进 [`AgentService`]。
//! 6. 结果序列化失败 → `-32603`。

use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::connection::{
    BoxFuture, BoxedReader, BoxedWriter, Connection, ConnectionOptions, FinishGuard, Inbound,
    now_ms, params_from_value, value_from,
};
use crate::error::{RpcError, RpcErrorCode};
use crate::frame::{DEFAULT_MAX_FRAME_BYTES, Framing};
use crate::message::{Notification, Request};
use crate::method::Method;
use crate::methods::{ClientInfo, Initialize, Ping, PingResult, SessionAttach};
use crate::service::{Admission, AdmittedOperation, AgentService, RequestContext};
use crate::transport::Transport;
use crate::{PROTOCOL_VERSION, major_version};

/// 服务端参数。
#[derive(Debug, Clone, Copy)]
pub struct ServerOptions {
    /// 分帧方式；必须与前端一致（不参与握手）。
    pub framing: Framing,
    /// 单条报文体上限。
    pub max_frame_bytes: usize,
    /// 常规短请求的连接内并发上限；控制/取消类与长驻等待操作不受此槽位约束。
    /// 超出时尝试回复 `-32000`，入队失败则关闭连接，不等待。
    pub max_in_flight: usize,
    /// 出站队列容量：更新通知的最大积压量，也是背压的起点。
    pub outbound_capacity: usize,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            framing: Framing::ContentLength,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_in_flight: 256,
            outbound_capacity: 256,
        }
    }
}

impl ServerOptions {
    fn connection_options(self) -> ConnectionOptions {
        ConnectionOptions {
            framing: self.framing,
            max_frame_bytes: self.max_frame_bytes,
            outbound_capacity: self.outbound_capacity,
        }
    }
}

/// 服务端：一个 core 进程一个实例，一个实例服务一个前端。
pub struct Server {
    service: Arc<dyn AgentService>,
    options: ServerOptions,
    shutdown: CancellationToken,
    next_connection: AtomicU64,
}

impl Server {
    /// 用默认参数建立服务端；返回 `Arc` 便于跨任务共享。
    pub fn new<S: AgentService>(service: S) -> Arc<Self> {
        Self::with_options(service, ServerOptions::default())
    }

    /// 用指定参数建立服务端。
    pub fn with_options<S: AgentService>(service: S, options: ServerOptions) -> Arc<Self> {
        Arc::new(Self {
            service: Arc::new(service),
            options,
            shutdown: CancellationToken::new(),
            next_connection: AtomicU64::new(0),
        })
    }

    /// 关闭服务端：取消全部连接的令牌，进行中的提示与请求随之结束。
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// 服务端是否已关闭。
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.is_cancelled()
    }

    /// 服务一条连接。
    pub fn spawn<T: Transport>(self: &Arc<Self>, stream: T) -> ServerConnection {
        self.launch(stream, self.shutdown.child_token())
    }

    /// 服务标准输入输出：前端以子进程方式拉起的接法。
    pub fn spawn_stdio(self: &Arc<Self>) -> ServerConnection {
        self.spawn(crate::transport::stdio())
    }

    /// 顺序 accept 单个 TCP 前端：断线后继续等待下一个连接（不支持多连接同时在线）。
    ///
    /// 传输层不做鉴权，`listener` 只应绑定回环地址。
    pub fn spawn_tcp(self: &Arc<Self>, listener: TcpListener) -> ServerConnection {
        let token = self.shutdown.child_token();
        let server = Arc::clone(self);
        let accept_token = token.clone();
        let finished = CancellationToken::new();
        let finished_signal = finished.clone();
        let task_closed = token.clone();
        tokio::spawn(async move {
            let _finish = FinishGuard::new(task_closed, finished_signal);
            loop {
                let stream = tokio::select! {
                    biased;
                    () = accept_token.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, peer)) => {
                            tracing::info!(%peer, "接受前端连接");
                            stream
                        }
                        Err(error) => {
                            tracing::warn!("accept 失败：{error}");
                            continue;
                        }
                    },
                };
                server
                    .launch(stream, accept_token.child_token())
                    .wait()
                    .await;
            }
        });
        ServerConnection {
            closed: token,
            finished,
        }
    }

    /// 顺序 accept 一个 Unix socket 前端。
    #[cfg(unix)]
    pub fn spawn_unix(self: &Arc<Self>, listener: tokio::net::UnixListener) -> ServerConnection {
        let token = self.shutdown.child_token();
        let server = Arc::clone(self);
        let accept_token = token.clone();
        let finished = CancellationToken::new();
        let finished_signal = finished.clone();
        let task_closed = token.clone();
        tokio::spawn(async move {
            let _finish = FinishGuard::new(task_closed, finished_signal);
            loop {
                let stream = tokio::select! {
                    biased;
                    () = accept_token.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => stream,
                        Err(error) => {
                            tracing::warn!("accept 失败：{error}");
                            continue;
                        }
                    },
                };
                server
                    .launch(stream, accept_token.child_token())
                    .wait()
                    .await;
            }
        });
        ServerConnection {
            closed: token,
            finished,
        }
    }

    /// 建立一条连接：拆读写半边、建连接对象、起主循环任务。
    fn launch<T: Transport>(
        self: &Arc<Self>,
        stream: T,
        token: CancellationToken,
    ) -> ServerConnection {
        let (reader, writer) = tokio::io::split(stream);
        self.launch_boxed(Box::new(reader), Box::new(writer), token)
    }

    #[inline(never)]
    fn launch_boxed(
        self: &Arc<Self>,
        reader: BoxedReader,
        writer: BoxedWriter,
        token: CancellationToken,
    ) -> ServerConnection {
        let id = self
            .service
            .alloc_connection_id()
            .unwrap_or_else(|| self.next_connection.fetch_add(1, Ordering::Relaxed) + 1);
        let (connection, outbound) =
            Connection::new(id, self.options.connection_options(), token.clone());
        let dispatch = Arc::new(ServerDispatch::new(
            Arc::clone(self),
            Arc::clone(&connection),
        ));
        let finished = CancellationToken::new();
        let finished_signal = finished.clone();
        let task_closed = token.clone();
        let server_for_close = Arc::clone(self);
        tokio::spawn(async move {
            struct CloseNotify {
                server: Arc<Server>,
                id: u64,
            }
            impl Drop for CloseNotify {
                fn drop(&mut self) {
                    self.server.service.on_connection_closed(self.id);
                }
            }
            // 守卫先建立：无论正常退出还是 panic，先触发连接关闭清理再发完成信号。
            let _finish = FinishGuard::new(task_closed, finished_signal);
            let _notify = CloseNotify {
                server: server_for_close,
                id,
            };
            connection.run(reader, writer, outbound, dispatch).await;
        });
        ServerConnection {
            closed: token,
            finished,
        }
    }
}

/// 一条服务端连接的句柄。
///
/// 完成信号用令牌而不是 `JoinHandle`：句柄需要能被多次 `wait`（accept 循环里
/// 一个前端断线后等下一位），而 `JoinHandle` 只能被 await 一次。
pub struct ServerConnection {
    closed: CancellationToken,
    finished: CancellationToken,
}

impl ServerConnection {
    /// 外部传输适配器，共享与内嵌连接相同的关闭和排空语义。
    pub fn bridge(task: impl Future<Output = ()> + Send + 'static) -> Self {
        let closed = CancellationToken::new();
        let finished = CancellationToken::new();
        let stop = closed.clone();
        let done = finished.clone().drop_guard();
        tokio::spawn(async move {
            let _done = done;
            tokio::select! { _ = stop.cancelled() => (), _ = task => stop.cancel() }
        });
        Self { closed, finished }
    }
    /// 关闭这条连接。
    pub fn close(&self) {
        self.closed.cancel();
    }

    /// 连接是否已关闭。
    pub fn is_closed(&self) -> bool {
        self.closed.is_cancelled()
    }

    /// 等待连接彻底收尾（读任务退出、在飞任务 abort、出站排空、写半边关闭）。
    pub async fn wait(&self) {
        self.finished.cancelled().await;
    }
}

/// 连接内的服务端状态：握手与并发门禁；长操作登记全部委托给 Core 共享状态。
struct ServerDispatch {
    server: Arc<Server>,
    connection: Arc<Connection>,
    handshake: Mutex<Handshake>,
    in_flight: Arc<Semaphore>,
}

/// 握手状态机。
///
/// `InProgress` 挡的是并发重复 `initialize`（两个前端请求同时到达时只有一个能
/// 真正握手）；版本不兼容或 core 拒绝时退回 `Fresh`，允许改正后重试。
enum Handshake {
    /// 尚未握手。
    Fresh,
    /// 正在处理 `initialize`。
    InProgress,
    /// 已握手，记录前端信息。
    Ready(ClientInfo),
}

mod routing;

impl ServerDispatch {
    fn new(server: Arc<Server>, connection: Arc<Connection>) -> Self {
        let in_flight = Arc::new(Semaphore::new(server.options.max_in_flight));
        Self {
            server,
            connection,
            handshake: Mutex::new(Handshake::Fresh),
            in_flight,
        }
    }

    fn handshake(&self) -> std::sync::MutexGuard<'_, Handshake> {
        self.handshake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// 已完成握手时取出前端信息。
    fn ready_client(&self) -> Option<ClientInfo> {
        match &*self.handshake() {
            Handshake::Ready(client) => Some(client.clone()),
            _ => None,
        }
    }

    fn context(
        &self,
        client: ClientInfo,
        cancel: CancellationToken,
        admitted: Option<AdmittedOperation>,
    ) -> RequestContext {
        RequestContext::new(
            self.connection.id(),
            client,
            Arc::clone(self.connection.traffic()),
            cancel,
            admitted,
        )
    }

    /// 分发一个已获许可的请求。
    async fn dispatch(
        self: &Arc<Self>,
        request: Request,
        cancel: CancellationToken,
        admitted: Option<AdmittedOperation>,
    ) {
        let Request { id, method, params } = request;
        let payload = match method.as_ref() {
            <Initialize as Method>::NAME => self.initialize(params).await,
            <Ping as Method>::NAME => value_from(PingResult {
                server_time_ms: now_ms(),
            }),
            _ => match self.ready_client() {
                Some(client) => {
                    let ctx = self.context(client, cancel, admitted);
                    if method == SessionAttach::NAME {
                        let result = match params_from_value::<SessionAttach>(params) {
                            // 与路由表中的处理器一样，隔离大快照的异步状态机。
                            Ok(params) => {
                                self.server.service.session_attach_wire(ctx, params).await
                            }
                            Err(error) => Err(error),
                        };
                        self.connection.respond_attach(id, result).await;
                        return;
                    }
                    self.route(ctx, method.as_ref(), params).await
                }
                None => Err(RpcError::of(RpcErrorCode::ServerNotInitialized)),
            },
        };
        self.connection.respond(Some(id), payload).await;
    }

    /// 握手：版本协商 + 能力登记。
    async fn initialize(self: &Arc<Self>, params: Option<Value>) -> Result<Value, RpcError> {
        let params = params_from_value::<Initialize>(params)?;
        {
            let mut handshake = self.handshake();
            match *handshake {
                Handshake::Fresh => *handshake = Handshake::InProgress,
                _ => {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest.code(),
                        moc_i18n::t!("protocol.err.dup_initialize").into_owned(),
                    ));
                }
            }
        }
        if !version_compatible(&params.protocol_version) {
            *self.handshake() = Handshake::Fresh;
            return Err(RpcError::of(RpcErrorCode::UnsupportedProtocolVersion)
                .with_data(serde_json::json!({ "server_version": PROTOCOL_VERSION })));
        }
        let client = params.client.clone();
        let cancel = self.connection.closed().child_token();
        let outcome = self
            .server
            .service
            .initialize(self.context(params.client.clone(), cancel, None), params)
            .await;
        match outcome {
            Ok(result) => {
                *self.handshake() = Handshake::Ready(client);
                value_from(result)
            }
            Err(error) => {
                *self.handshake() = Handshake::Fresh;
                Err(error)
            }
        }
    }
}

/// 连接内请求并发门禁分流通道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestLane {
    /// 控制与取消通道：豁免 `max_in_flight`，保证高负载下仍可握手、保活、取消与答复交互。
    Control,
    /// 长驻等待操作：由 Core `admit_operation` 按会话/全局互斥治理，不占用常规短请求槽位。
    LongOp,
    /// 常规短请求：受 `ServerOptions::max_in_flight` 约束。
    Normal,
}

fn classify_request_lane(method: &str) -> RequestLane {
    use crate::methods::{
        AgentStop, AgentWait, JobKill, PluginRunCommand, SessionBash, SessionBtw, SessionBtwCancel,
        SessionCancel, SessionCompact, SessionContinuationHold, SessionDetach,
        SessionInteractionReply, SessionPause, SessionPlanApprove, SessionPlanRevise,
        SessionPrompt, SessionReask, SessionRetry, SessionUnsteer, SkillsCancel, SkillsCompact,
        SwarmStart,
    };
    match method {
        <Initialize as Method>::NAME
        | <Ping as Method>::NAME
        | <SessionCancel as Method>::NAME
        | <crate::BoostAbandon as Method>::NAME
        | <crate::TurboControl as Method>::NAME
        | <SessionBtwCancel as Method>::NAME
        | <SessionPause as Method>::NAME
        | <SessionInteractionReply as Method>::NAME
        | <SessionDetach as Method>::NAME
        | <SessionUnsteer as Method>::NAME
        | <SessionContinuationHold as Method>::NAME
        | <SkillsCancel as Method>::NAME
        | <AgentStop as Method>::NAME
        | <JobKill as Method>::NAME => RequestLane::Control,
        <SessionPrompt as Method>::NAME
        | <SessionRetry as Method>::NAME
        | <SessionBash as Method>::NAME
        | <SessionBtw as Method>::NAME
        | <SessionCompact as Method>::NAME
        | <crate::SessionShakeMedia as Method>::NAME
        | <SwarmStart as Method>::NAME
        | <crate::BoostStart as Method>::NAME
        | <crate::TurboStart as Method>::NAME
        | <SessionPlanApprove as Method>::NAME
        | <SessionPlanRevise as Method>::NAME
        | <SessionReask as Method>::NAME
        | <PluginRunCommand as Method>::NAME
        | <SkillsCompact as Method>::NAME
        | <AgentWait as Method>::NAME => RequestLane::LongOp,
        _ => RequestLane::Normal,
    }
}

impl Inbound for ServerDispatch {
    fn on_request(self: Arc<Self>, request: Request, tasks: &mut JoinSet<()>) {
        let method = request.method.as_ref();
        let permit = match classify_request_lane(method) {
            RequestLane::Control | RequestLane::LongOp => None,
            RequestLane::Normal => {
                let Ok(permit) = Arc::clone(&self.in_flight).try_acquire_owned() else {
                    // 拒绝请求不能再起任务等待出站队列，否则突发请求会绕过并发上限。
                    self.connection.try_respond_error(
                        Some(request.id),
                        RpcError::of(RpcErrorCode::ServerBusy),
                    );
                    return;
                };
                Some(permit)
            }
        };
        let cancel = self.connection.closed().child_token();
        // 先校验握手门禁再向 Core 申请准入，防止未握手连接污染共享会话占位。
        // 准入在读循环同步完成，保证紧随其后的取消报文总能命中已登记的令牌。
        let admitted = if method != <Initialize as Method>::NAME
            && method != <Ping as Method>::NAME
            && self.ready_client().is_some()
        {
            match self.server.service.admit_operation(
                self.connection.id(),
                method,
                request.params.as_ref(),
            ) {
                Admission::NotOperation => None,
                Admission::Admitted(op) => Some(op),
                Admission::Rejected(error) => {
                    self.connection.try_respond_error(Some(request.id), error);
                    return;
                }
                Admission::Busy => {
                    self.connection.try_respond_error(
                        Some(request.id),
                        RpcError::of(RpcErrorCode::SessionBusy),
                    );
                    drop(permit);
                    return;
                }
            }
        } else {
            None
        };
        let dispatch = self.clone();
        // 只在移动 request 之前提取路由信息；不复制可能很大的提示正文。
        let service = self.server.service.clone();
        let route = request
            .params
            .as_ref()
            .and_then(|v| v.get("session_id"))
            .cloned();
        let method = request.method.clone();
        let task = Box::pin(async move {
            let _permit = permit;
            dispatch.dispatch(request, cancel, admitted).await;
        });
        tasks.spawn(service.scope_request(method.as_ref(), route.as_ref(), task));
    }

    fn on_notification(self: Arc<Self>, notification: Notification) -> BoxFuture<()> {
        // 当前协议未定义客户端到服务端的通知；通知不产生响应，直接记日志忽略。
        tracing::debug!(
            connection = self.connection.id(),
            method = %notification.method,
            "忽略客户端发来的通知"
        );
        Box::pin(std::future::ready(()))
    }
}

/// 版本是否兼容：比较第一个 `.` 之前的 major 段。
fn version_compatible(client_version: &str) -> bool {
    major_version(client_version) == major_version(PROTOCOL_VERSION)
}

#[cfg(test)]
mod tests;
