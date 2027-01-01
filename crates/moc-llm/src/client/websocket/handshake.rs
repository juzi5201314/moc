//! reqwest 负责网络、代理和 TLS，tungstenite 校验 Upgrade 响应并协商压缩。
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use moc_i18n::t;
use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tungstenite::client::IntoClientRequest;
use tungstenite::extensions::compression::deflate::DeflateConfig;
use tungstenite::handshake::server::write_response;
use tungstenite::protocol::WebSocketConfig;

use super::pump::Socket;
use super::{Client, Connection, EncodedRequest, LlmConfig, LlmError, RequestStage, ResponsesTurn};

const BETA: &str = "responses_websockets=2026-02-06";

impl Client {
    pub(super) async fn upgrade(
        &self,
        cfg: &LlmConfig,
        encoded: &EncodedRequest,
        turn: &ResponsesTurn,
        route: &moc_network::Route,
    ) -> Result<Option<Connection>, LlmError> {
        let timeout = cfg.websocket_connect_timeout();
        tokio::time::timeout(timeout, self.handshake(cfg, encoded, turn, route))
            .await
            .map_err(|_| {
                LlmError::timeout(
                    t!("llm.err.ws_connect_timeout", secs = timeout.as_secs_f64()).into_owned(),
                )
                .with_request_url(RequestStage::WebSocket, cfg, &encoded.url)
            })?
    }

    async fn handshake(
        &self,
        cfg: &LlmConfig,
        encoded: &EncodedRequest,
        turn: &ResponsesTurn,
        route: &moc_network::Route,
    ) -> Result<Option<Connection>, LlmError> {
        // HTTP/2 的 ALPN 会阻止传统 Upgrade；也不能把供应商的附加头重定向到别处。
        let mut builder = self
            .inner
            .options
            .http_builder(route)
            .http1_only()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(secs) = cfg.connect_timeout_secs {
            builder =
                builder.connect_timeout(Duration::try_from_secs_f64(secs).map_err(|error| {
                    LlmError::Encode(t!("llm.err.timeout_cfg", error = error).into_owned())
                })?);
        }
        let mut url =
            reqwest::Url::parse(&encoded.url).map_err(|e| LlmError::Encode(e.to_string()))?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| LlmError::Encode(t!("llm.err.ws_url").into_owned()))?;
        let handshake = url
            .as_str()
            .into_client_request()
            .map_err(|e| LlmError::Encode(e.to_string()))?;
        let mut request = builder
            .build()?
            .get(&encoded.url)
            .headers(handshake.headers().clone())
            // 与锁定版本的 DeflateConfig::default() 发出的协商提议一致。
            .header(
                header::SEC_WEBSOCKET_EXTENSIONS,
                "permessage-deflate; client_max_window_bits",
            )
            .header("openai-beta", BETA);
        for (name, value) in &encoded.headers {
            if !matches!(
                name.as_str(),
                "connection"
                    | "upgrade"
                    | "host"
                    | "content-length"
                    | "content-type"
                    | "transfer-encoding"
                    | "openai-beta"
            ) && !name.starts_with("sec-websocket-")
            {
                request = request.header(name, value);
            }
        }
        for (name, value) in [
            ("originator", "moc"),
            ("session-id", turn.session_id()),
            ("thread-id", turn.session_id()),
            ("x-client-request-id", turn.session_id()),
        ] {
            if !value.is_empty() && !encoded.headers.iter().any(|(key, _)| key == name) {
                request = request.header(name, value);
            }
        }
        if let Some(secs) = cfg.timeout_secs {
            request = request.timeout(Duration::try_from_secs_f64(secs).map_err(|error| {
                LlmError::Encode(t!("llm.err.timeout_cfg", error = error).into_owned())
            })?);
        }
        let stage = RequestStage::WebSocket;
        let response = request
            .send()
            .await
            .map_err(|err| LlmError::Transport(stage.transport(cfg, err)))?;
        let status = response.status();
        if status == StatusCode::UPGRADE_REQUIRED {
            return Ok(None);
        }
        if status.is_client_error() || status.is_server_error() {
            return Err(LlmError::Api(Box::new(
                stage.responses_http_error(cfg, response).await,
            )));
        }
        let context = stage.context(cfg, response.url());
        let invalid = || {
            LlmError::Stream(t!("llm.err.ws_upgrade", status = status.as_u16()).into_owned())
                .with_context(context.clone())
        };
        if status != StatusCode::SWITCHING_PROTOCOLS {
            return Err(invalid());
        }
        let headers = response.headers().clone();
        let head = handshake_response(&headers).map_err(|_| invalid())?;
        let io = response
            .upgrade()
            .await
            .map_err(|err| LlmError::Transport(stage.transport(cfg, err)))?;
        let mut config = WebSocketConfig::default()
            .max_message_size(Some(crate::codec::sse::MAX_BUFFERED_BYTES));
        config.extensions.permessage_deflate = Some(DeflateConfig::default());
        let (stream, _) = tokio_tungstenite::client_async_with_config(
            handshake,
            Upgrade { head, io },
            Some(config),
        )
        .await
        .map_err(|_| invalid())?;
        turn.remember(&headers);
        let max_message_bytes = headers
            .get("x-codex-websocket-max-message-bytes")
            .and_then(|v| v.to_str().ok()?.parse().ok());
        Ok(Some(Connection {
            socket: Socket::new(stream),
            context,
            headers,
            max_message_bytes,
            previous: None,
        }))
    }
}

// from_raw_socket 不接收已协商的扩展。让库用同一把握手钥匙解析真实的 101 头，
// 不重复发送 GET；头读完后直接读写 reqwest 的原连接，不中转数据帧。
fn handshake_response(headers: &HeaderMap) -> tungstenite::Result<Bytes> {
    let mut response = tungstenite::http::Response::new(());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    for key in [
        header::UPGRADE,
        header::CONNECTION,
        header::SEC_WEBSOCKET_ACCEPT,
        header::SEC_WEBSOCKET_EXTENSIONS,
        header::SEC_WEBSOCKET_PROTOCOL,
    ] {
        for value in headers.get_all(&key) {
            response.headers_mut().append(&key, value.clone());
        }
    }
    let mut buf = Vec::new();
    write_response(&mut buf, &response)?;
    Ok(buf.into())
}

struct Upgrade {
    head: Bytes,
    io: reqwest::Upgraded,
}

impl AsyncRead for Upgrade {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.head.is_empty() {
            let len = buf.remaining().min(self.head.len());
            buf.put_slice(&self.head.split_to(len));
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Upgrade {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.head.is_empty() {
            return Poll::Ready(Ok(data.len()));
        }
        Pin::new(&mut self.io).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
