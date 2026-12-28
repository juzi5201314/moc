//! Responses WebSocket v2。一次请求独占连接；中断、超时和解码失败都会直接丢弃它。
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use moc_i18n::t;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tokio::time::{Instant, Sleep};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::{Client, TURN_STATE};
use crate::codec::responses::ResponsesStreamDecoder;
use crate::codec::responses::websocket::{Prefix, Previous, create};
use crate::codec::{EncodedRequest, StreamDecoder};
use crate::error::{RequestContext, RequestStage};
use crate::images::PreparedRequest;
use crate::{
    ChatRequest, ChatResponse, ChatStream, LlmConfig, LlmError, Role, StreamEvent, record_rx,
    record_tx,
};

mod handshake;

const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// 会话只保留一条空闲连接，不进入会话文件或请求快照。
#[derive(Default, Clone)]
pub struct ResponsesSession(Arc<Mutex<Option<Idle>>>);

/// 路由状态只属于一个用户提示，与可跨提示复用的连接分开。
#[derive(Default)]
pub struct ResponsesTurn {
    session: ResponsesSession,
    session_id: String,
    turn_id: String,
    route: Arc<OnceLock<HeaderValue>>,
    http_only: AtomicBool,
}

impl ResponsesSession {
    pub fn turn(&self, session_id: &str, turn_id: &str) -> ResponsesTurn {
        ResponsesTurn {
            session: self.clone(),
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            route: Arc::default(),
            http_only: AtomicBool::new(false),
        }
    }

    async fn take(&self, key: &[u8; 32]) -> Option<Connection> {
        let idle = self.0.lock().expect("Responses 连接").take()?;
        if &idle.key != key {
            return None;
        }
        idle.checkout.send(()).ok()?;
        idle.task.await.ok()?
    }
}

impl ResponsesTurn {
    /// 连续断线时将最后一次重试留给 SSE，不另开一份预算。上游业务拒绝不切换协议。
    pub fn on_retry(&self, cfg: &LlmConfig, next_attempt: u32, error: &LlmError) {
        if cfg.websocket
            && cfg.protocol == crate::Protocol::OpenAiResponses
            && next_attempt > 2
            && next_attempt == cfg.retry.max_attempts
            && matches!(error, LlmError::Stream(_) | LlmError::Transport(_))
            && !self.http_only.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(model = %cfg.model, "WebSocket 重连失败，本次提示改用 SSE");
        }
    }
    pub(super) fn route(&self) -> Option<&HeaderValue> {
        self.route.get()
    }

    pub(super) fn remember(&self, headers: &HeaderMap) {
        remember_route(&self.route, headers);
    }

    pub(super) fn disable_websocket(&self) {
        self.session.0.lock().expect("Responses 连接").take();
        self.http_only.store(false, Ordering::Relaxed);
    }

    fn metadata(&self, encoded: &EncodedRequest) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::new();
        if !self.session_id.is_empty() {
            metadata.insert("session_id".into(), self.session_id.clone());
            metadata.insert("thread_id".into(), self.session_id.clone());
            metadata.insert("turn_id".into(), self.turn_id.clone());
        }
        let explicit = encoded.headers.iter().find(|(name, _)| name == TURN_STATE);
        if let Some(route) = explicit
            .map(|(_, value)| value.as_str())
            .or_else(|| self.route()?.to_str().ok())
        {
            metadata.insert(TURN_STATE.into(), route.to_owned());
        }
        metadata.insert(
            "x-codex-ws-stream-request-start-ms".into(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .to_string(),
        );
        metadata
    }
}

fn remember_route(route: &OnceLock<HeaderValue>, headers: &HeaderMap) {
    if let Some(value) = headers.get(TURN_STATE)
        && value.to_str().is_ok_and(|text| !text.trim().is_empty())
    {
        route.get_or_init(|| {
            let mut value = value.clone();
            value.set_sensitive(true);
            value
        });
    }
}

struct Connection {
    socket: WebSocketStream<reqwest::Upgraded>,
    context: RequestContext,
    headers: HeaderMap,
    previous: Option<Previous>,
}

struct Idle {
    key: [u8; 32],
    checkout: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Option<Connection>>,
}

impl Idle {
    fn park(key: [u8; 32], mut connection: Connection) -> Self {
        // 工具运行期间仍需处理 Ping 和远端关闭。会话被卸载或切换传输时，发送端随之释放。
        let (checkout, mut requested) = oneshot::channel();
        let task = tokio::spawn(async move {
            let expires = Instant::now() + IDLE_TIMEOUT;
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(expires) => return None,
                    message = connection.socket.next() => match message {
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        _ => return None,
                    },
                    result = &mut requested => return result.ok().map(|_| connection),
                }
            }
        });
        Self {
            key,
            checkout,
            task,
        }
    }
}

impl Client {
    pub(super) async fn websocket_stream(
        &self,
        cfg: &LlmConfig,
        req: &ChatRequest,
        prepared: &PreparedRequest,
        turn: &ResponsesTurn,
    ) -> Result<Option<ChatStream>, LlmError> {
        if turn.http_only.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let encoded = &prepared.encoded;
        // URL、供应商、模型、鉴权或自定义头变化都必须重握手，不在缓存键里保留密钥原文。
        let mut hash = Sha256::new();
        // 闲置套接字不能跨出口复用；握手和键使用同一份策略快照。
        let route = self.proxy();
        for (_, value) in route.env() {
            let value = value.unwrap_or_default();
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }
        for part in [&cfg.provider_id, &cfg.model, &encoded.url, &turn.session_id]
            .into_iter()
            .chain(
                encoded
                    .headers
                    .iter()
                    .flat_map(|(name, value)| [name, value]),
            )
        {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        let key = hash.finalize().into();
        let mut connection = match turn.session.take(&key).await {
            Some(connection) => connection,
            None => match self.upgrade(cfg, encoded, turn, &route).await? {
                Some(connection) => connection,
                None => {
                    // Codex 用 426 明确拒绝升级。此时还没有发送 response.create。
                    turn.http_only.store(true, Ordering::Relaxed);
                    tracing::warn!(model = %cfg.model, "上游拒绝 WebSocket 升级，本次提示改用 SSE");
                    return Ok(None);
                }
            },
        };
        let body = encoded.body.clone();
        let metadata = turn.metadata(encoded);
        let instructions = req
            .messages
            .first()
            .filter(|m| m.role == Role::System)
            .map(|m| m.instruction_text());
        let auto_tool_choice =
            cfg.wire.tool_choice_dialect != crate::ToolChoiceDialect::Unsupported;
        let previous = connection.previous.take();
        let (text, prefix) = tokio::task::spawn_blocking(move || {
            create(
                &body,
                instructions.as_deref(),
                auto_tool_choice,
                metadata,
                previous.as_ref(),
            )
        })
        .await
        .map_err(|err| LlmError::Encode(err.to_string()))?
        .map_err(|error| {
            LlmError::Encode(
                t!(
                    "llm.err.body_serialize",
                    protocol = "WebSocket",
                    error = error
                )
                .into_owned(),
            )
        })?;
        let bytes = text.len();
        let max = prepared.diagnostics.max_request_bytes;
        if bytes > max {
            return Err(LlmError::RequestTooLarge(
                t!("llm.err.ws_limit", bytes = bytes, max = max).into_owned(),
            ));
        }
        tracing::debug!(model = %cfg.model, bytes, "发送 Responses WebSocket 请求");
        connection
            .socket
            .send(Message::Text(text.into()))
            .await
            .map_err(|err| {
                LlmError::Stream(err.to_string()).with_context(connection.context.clone())
            })?;
        record_tx(bytes as u64);
        let timeout = self.inner.options.read_timeout.unwrap_or(IDLE_TIMEOUT);
        let headers = std::mem::take(&mut connection.headers);
        let context = connection.context.clone();
        let mut stream = ChatStream::websocket(
            ResponseStream {
                connection,
                cache: Arc::downgrade(&turn.session.0),
                key,
                route: Arc::clone(&turn.route),
                prefix,
                completed_id: None,
                decoder: ResponsesStreamDecoder::new(cfg, req),
                timeout,
                idle: Box::pin(tokio::time::sleep(timeout)),
            },
            cfg,
            req,
        );
        stream.set_response_headers(&headers, context);
        Ok(Some(stream))
    }
}

pub(crate) struct ResponseStream {
    connection: Connection,
    cache: Weak<Mutex<Option<Idle>>>,
    key: [u8; 32],
    route: Arc<OnceLock<HeaderValue>>,
    prefix: Prefix,
    completed_id: Option<String>,
    decoder: ResponsesStreamDecoder,
    timeout: Duration,
    idle: Pin<Box<Sleep>>,
}

impl ResponseStream {
    pub(crate) fn poll_decode(
        &mut self,
        cx: &mut Context<'_>,
        out: &mut Vec<Result<StreamEvent, LlmError>>,
    ) -> Poll<Result<bool, LlmError>> {
        let text = loop {
            if self.idle.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(LlmError::Stream(
                    t!("llm.err.ws_idle", secs = self.timeout.as_secs_f64()).into_owned(),
                )));
            }
            match ready!(self.connection.socket.poll_next_unpin(cx)) {
                Some(Ok(Message::Text(text))) => break text,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Close(_))) | None => {
                    return Poll::Ready(Err(LlmError::Stream(
                        t!("llm.err.incomplete").into_owned(),
                    )));
                }
                Some(Ok(_)) => {
                    return Poll::Ready(Err(LlmError::Stream(t!("llm.err.ws_frame").into_owned())));
                }
                Some(Err(err)) => return Poll::Ready(Err(LlmError::Stream(err.to_string()))),
            }
        };
        self.idle.as_mut().reset(Instant::now() + self.timeout);
        record_rx(text.len() as u64);
        let value: Value = serde_json::from_str(&text).map_err(|err| {
            LlmError::Stream(t!("llm.err.resp_stream_json", err = err).into_owned())
        })?;
        match value["type"].as_str() {
            Some("response.metadata") => remember_route(&self.route, &event_headers(&value)),
            Some("response.completed") => {
                self.completed_id = value["response"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
            }
            Some("error") => {
                let error = &value["error"];
                if let Some(
                    code @ ("previous_response_not_found" | "websocket_connection_limit_reached"),
                ) = error["code"].as_str()
                {
                    // 交给已有重试预算；本连接不归还，下一次必定以完整上下文重连。
                    return Poll::Ready(Err(LlmError::Stream(
                        error["message"].as_str().unwrap_or(code).to_owned(),
                    )));
                }
                if let Some(status) = value["status"]
                    .as_u64()
                    .or_else(|| value["status_code"].as_u64())
                    && (400..600).contains(&status)
                {
                    let api = crate::codec::decode_protocol_error(
                        crate::Protocol::OpenAiResponses,
                        status as u16,
                        &event_headers(&value),
                        text.as_bytes(),
                    );
                    return Poll::Ready(Err(LlmError::Api(Box::new(api))));
                }
            }
            _ => {}
        }
        self.decoder.decode_payload(&value, out);
        Poll::Ready(Ok(self.decoder.is_terminated()))
    }

    pub(crate) fn complete(mut self, response: &ChatResponse) {
        let Some(cache) = self.cache.upgrade() else {
            return;
        };
        self.connection.previous = self
            .completed_id
            .and_then(|id| self.prefix.complete(id, &response.message));
        *cache.lock().expect("Responses 连接") = Some(Idle::park(self.key, self.connection));
    }
}

fn event_headers(value: &Value) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(map) = value["headers"].as_object() {
        for (name, value) in map {
            let value = value.get(0).unwrap_or(value);
            let value = match value {
                Value::String(s) => HeaderValue::from_str(s),
                Value::Number(_) | Value::Bool(_) => HeaderValue::from_str(&value.to_string()),
                _ => continue,
            };
            if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), value) {
                headers.insert(name, value);
            }
        }
    }
    headers
}
