//! Responses WebSocket v2。一次请求独占连接；中断、超时和解码失败都会直接丢弃它。
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use moc_i18n::t;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;
use tungstenite::Message;
use tungstenite::protocol::frame::coding::CloseCode;

use super::{Client, TURN_STATE};
use crate::codec::responses::websocket::{Prefix, Previous, create};
use crate::codec::responses::{ResponsesStreamDecoder, event_headers};
use crate::codec::{EncodedRequest, StreamDecoder};
use crate::error::{RequestContext, RequestStage};
use crate::images::PreparedRequest;
use crate::{
    ChatRequest, ChatResponse, ChatStream, LlmConfig, LlmError, StreamEvent, record_rx, record_tx,
};

mod handshake;
mod pump;
mod session;
use session::{Lease, remember_route};
pub use session::{ResponsesSession, ResponsesTurn};

struct Connection {
    socket: pump::Socket,
    max_message_bytes: Option<usize>,
    context: RequestContext,
    headers: HeaderMap,
    previous: Option<Previous>,
}

impl Client {
    /// 主会话首次请求在供应商许可内预热。预热不计为生成，失败也不消耗正式请求预算。
    pub async fn prewarm_websocket(
        &self,
        cfg: &LlmConfig,
        req: &ChatRequest,
        prepared: &super::PreparedStream,
        turn: &ResponsesTurn,
    ) {
        if !cfg.uses_websocket() {
            return;
        }
        let warmup = async {
            if let Some(stream) = self
                .websocket_stream(cfg, req, &prepared.prepared, turn, true)
                .await?
            {
                stream.finish().await?;
            }
            Ok::<_, LlmError>(())
        };
        match tokio::time::timeout(cfg.websocket_connect_timeout(), warmup).await {
            Ok(Ok(())) => {}
            Ok(Err(LlmError::WebsocketMessageTooLarge)) => {
                turn.fallback(Duration::ZERO);
            }
            Ok(Err(err)) => {
                tracing::debug!(model = %cfg.model, error = %err.summary(), "WebSocket 预热失败")
            }
            Err(_) => tracing::debug!(model = %cfg.model, "WebSocket 预热超时"),
        }
    }

    pub(super) async fn websocket_stream(
        &self,
        cfg: &LlmConfig,
        req: &ChatRequest,
        prepared: &PreparedRequest,
        turn: &ResponsesTurn,
        warmup: bool,
    ) -> Result<Option<ChatStream>, LlmError> {
        let encoded = &prepared.encoded;
        let route = self.proxy();
        let Some((lease, cached)) = turn.checkout(cfg, encoded, &route, warmup) else {
            return Ok(None);
        };
        let mut connection = match cached {
            Some(connection) => connection,
            None => match self.upgrade(cfg, encoded, turn, &route).await? {
                Some(connection) => connection,
                None => {
                    // Codex 用 426 明确拒绝升级。此时还没有发送 response.create。
                    lease.reject_upgrade();
                    tracing::warn!(model = %cfg.model, "上游拒绝 WebSocket 升级，本会话改用 SSE");
                    return Ok(None);
                }
            },
        };
        let body = encoded.body.clone();
        let metadata = turn.metadata(encoded);
        let previous = connection.previous.take();
        let (text, prefix) =
            tokio::task::spawn_blocking(move || create(&body, metadata, previous.as_ref(), warmup))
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
        // 正式请求已在等待。没有历史时只预连，不为首轮引入空预热的续接 ID。
        if warmup && prefix.is_empty() {
            lease.release(connection);
            return Ok(None);
        }
        let bytes = text.len();
        let max = prepared.diagnostics.max_request_bytes;
        if bytes > max {
            return Err(LlmError::RequestTooLarge(
                t!("llm.err.ws_limit", bytes = bytes, max = max).into_owned(),
            ));
        }
        // 握手或编码期间，另一个请求可能已让该连接失效。
        if !lease.current() {
            return Ok(None);
        }
        if connection
            .max_message_bytes
            .is_some_and(|limit| bytes > limit)
        {
            return Err(LlmError::WebsocketMessageTooLarge);
        }
        let timeout = self.responses_idle_timeout(cfg);
        tracing::debug!(model = %cfg.model, bytes, "发送 Responses WebSocket 请求");
        connection
            .socket
            .send(text, timeout)
            .await
            .map_err(|err| err.with_context(connection.context.clone()))?;
        record_tx(bytes as u64);
        let headers = std::mem::take(&mut connection.headers);
        let context = connection.context.clone();
        let mut stream = ChatStream::websocket(
            ResponseStream {
                connection,
                lease,
                warmup,
                route: turn.routing(),
                prefix,
                completed_id: None,
                received_text: false,
                // 预热不生成内容，不能要求服务端回显正式推理的持续模式确认。
                decoder: if warmup {
                    ResponsesStreamDecoder::new(cfg, &ChatRequest::default())
                } else {
                    ResponsesStreamDecoder::new(cfg, req)
                },
            },
            cfg,
            req,
        );
        stream.set_response_headers(&headers, context);
        stream.set_idle_timeout(timeout);
        Ok(Some(stream))
    }
}

pub(crate) struct ResponseStream {
    connection: Connection,
    lease: Lease,
    warmup: bool,
    route: Arc<OnceLock<HeaderValue>>,
    prefix: Prefix,
    completed_id: Option<String>,
    received_text: bool,
    decoder: ResponsesStreamDecoder,
}

impl ResponseStream {
    pub(crate) fn poll_decode(
        &mut self,
        cx: &mut Context<'_>,
        out: &mut Vec<Result<StreamEvent, LlmError>>,
    ) -> Poll<Result<bool, LlmError>> {
        let text = match self.connection.socket.poll_next(cx) {
            Poll::Ready(Some(Ok(Message::Text(text)))) => text,
            Poll::Ready(Some(Ok(Message::Close(Some(frame)))))
                if frame.code == CloseCode::Size && !self.received_text =>
            {
                return Poll::Ready(Err(LlmError::WebsocketMessageTooLarge));
            }
            Poll::Ready(Some(Ok(Message::Close(_))) | None) => {
                return Poll::Ready(Err(LlmError::Stream(t!("llm.err.incomplete").into_owned())));
            }
            Poll::Ready(Some(Ok(_))) => {
                return Poll::Ready(Err(LlmError::Stream(t!("llm.err.ws_frame").into_owned())));
            }
            Poll::Ready(Some(Err(err))) => return Poll::Ready(Err(err)),
            Poll::Pending => return Poll::Pending,
        };
        self.received_text = true;
        record_rx(text.len() as u64);
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(err) => {
                tracing::debug!(%err, bytes = text.len(), "忽略无法解析的 WebSocket 事件");
                return Poll::Ready(Ok(false));
            }
        };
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
                    // 这些错误即使随 400 返回，也应丢弃连接、带完整上下文重连。
                    let mut api = crate::ApiError::new(
                        None,
                        crate::ApiErrorKind::Unknown,
                        error["message"].as_str().unwrap_or(code),
                        text.as_str(),
                    );
                    api.code = Some(code.to_owned());
                    api.set_responses_event_advice(&value);
                    return Poll::Ready(Err(LlmError::Api(Box::new(api))));
                }
                if let Some(status) = value["status"]
                    .as_u64()
                    .or_else(|| value["status_code"].as_u64())
                    && (400..600).contains(&status)
                {
                    let mut api = crate::codec::decode_protocol_error(
                        crate::Protocol::OpenAiResponses,
                        status as u16,
                        &event_headers(&value),
                        text.as_bytes(),
                    );
                    api.set_responses_event_advice(&value);
                    return Poll::Ready(Err(LlmError::Api(Box::new(api))));
                }
            }
            _ => {}
        }
        self.decoder.decode_payload(&value, out);
        Poll::Ready(Ok(self.decoder.is_terminated()))
    }

    pub(crate) fn complete(mut self, response: &ChatResponse) {
        self.connection.previous = self
            .completed_id
            .and_then(|id| self.prefix.complete(id, &response.message, self.warmup));
        self.lease.release(self.connection);
    }
}
