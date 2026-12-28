//! 通过 reqwest 发起 HTTP/1.1 Upgrade，沿用已有代理、证书校验和 TLS 提供者。
use std::time::Duration;

use moc_i18n::t;
use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::{client::generate_key, derive_accept_key};
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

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
        let key = generate_key();
        let mut request = builder
            .build()?
            .get(&encoded.url)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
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
            ("session-id", turn.session_id.as_str()),
            ("thread-id", turn.session_id.as_str()),
            ("x-client-request-id", turn.session_id.as_str()),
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
                stage.http_error(cfg, response).await,
            )));
        }
        let context = stage.context(cfg, response.url());
        if status != StatusCode::SWITCHING_PROTOCOLS || !valid_upgrade(response.headers(), &key) {
            return Err(LlmError::Stream(
                t!("llm.err.ws_upgrade", status = status.as_u16()).into_owned(),
            )
            .with_context(context));
        }
        let headers = response.headers().clone();
        let upgraded = response
            .upgrade()
            .await
            .map_err(|err| LlmError::Transport(stage.transport(cfg, err)))?;
        turn.remember(&headers);
        let config = WebSocketConfig::default()
            .max_message_size(Some(crate::codec::sse::MAX_BUFFERED_BYTES));
        let socket = WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await;
        Ok(Some(Connection {
            socket,
            context,
            headers,
            previous: None,
        }))
    }
}

fn valid_upgrade(headers: &HeaderMap, key: &str) -> bool {
    headers
        .get(header::UPGRADE)
        .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"))
        && headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(','))
            .any(|s| s.trim().eq_ignore_ascii_case("upgrade"))
        && headers
            .get(header::SEC_WEBSOCKET_ACCEPT)
            .is_some_and(|value| value == &derive_accept_key(key.as_bytes()))
        && !headers.contains_key(header::SEC_WEBSOCKET_EXTENSIONS)
        && !headers.contains_key(header::SEC_WEBSOCKET_PROTOCOL)
}
