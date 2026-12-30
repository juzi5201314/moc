//! 连接和 HTTP 降级属于会话，粘性路由只属于当前提示。过期请求不能归还旧连接。
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::{Connection, EncodedRequest, LlmConfig, TURN_STATE};

const COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Default, Clone)]
pub struct ResponsesSession(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    key: Option<[u8; 32]>,
    idle: Option<Connection>,
    fallback: Option<HttpFallback>,
    generation: u64,
}

enum HttpFallback {
    Until(Instant),
    Session,
}

#[derive(Default, Clone)]
pub struct ResponsesTurn(Arc<Turn>);

impl std::fmt::Debug for ResponsesTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesTurn").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Turn {
    session: ResponsesSession,
    session_id: String,
    turn_id: String,
    route: Arc<OnceLock<HeaderValue>>,
    generation: Mutex<Option<u64>>,
}

pub(super) struct Lease {
    session: Weak<Mutex<State>>,
    key: [u8; 32],
    generation: u64,
}

impl Lease {
    pub(super) fn current(&self) -> bool {
        self.session.upgrade().is_some_and(|session| {
            let state = session.lock().expect("Responses 连接");
            state.generation == self.generation && state.fallback.is_none()
        })
    }

    pub(super) fn reject_upgrade(&self) {
        if let Some(session) = self.session.upgrade() {
            let mut state = session.lock().expect("Responses 连接");
            // 同一上游迟到的 426 仍优先于临时冷却，不能影响已切换的供应商或鉴权。
            if state.key == Some(self.key) {
                state.idle = None;
                state.fallback = Some(HttpFallback::Session);
            }
        }
    }

    pub(super) fn release(self, connection: Connection) {
        if let Some(session) = self.session.upgrade() {
            let mut state = session.lock().expect("Responses 连接");
            if state.generation == self.generation && state.fallback.is_none() {
                state.idle = Some(connection);
            }
        }
    }
}

impl ResponsesSession {
    pub fn turn(&self, session_id: &str, turn_id: &str) -> ResponsesTurn {
        let turn = ResponsesTurn(Arc::new(Turn {
            session: self.clone(),
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            ..Default::default()
        }));
        turn.start_request();
        turn
    }
}

impl ResponsesTurn {
    pub(super) fn session_id(&self) -> &str {
        &self.0.session_id
    }

    /// 只在下一次前台请求开始时重试 WS，不在一次 HTTP 重试期间来回切换。
    pub(crate) fn start_request(&self) {
        let mut state = self.0.session.0.lock().expect("Responses 连接");
        if let Some(HttpFallback::Until(deadline)) = state.fallback
            && Instant::now() >= deadline
        {
            state.generation += 1;
            state.fallback = None;
        }
    }

    pub(super) fn checkout(
        &self,
        cfg: &LlmConfig,
        encoded: &EncodedRequest,
        route: &moc_network::Route,
        warmup: bool,
    ) -> Option<(Lease, Option<Connection>)> {
        // 握手和缓存键使用同一份网络策略快照，键中不存储鉴权头和代理密钥原文。
        let mut hash = Sha256::new();
        for part in route
            .env()
            .map(|(_, value)| value.unwrap_or_default())
            .chain([cfg.provider_id.as_str(), &encoded.url, self.session_id()])
            .chain(
                encoded
                    .headers
                    .iter()
                    .flat_map(|(name, value)| [name.as_str(), value.as_str()]),
            )
        {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        let key = hash.finalize().into();
        let mut state = self.0.session.0.lock().expect("Responses 连接");
        if state.key != Some(key) {
            *state = State {
                key: Some(key),
                generation: state.generation + 1,
                ..State::default()
            };
        } else if warmup {
            // 启动预热只做一次。断流后的重连直接以完整输入发起正式请求。
            return None;
        }
        let generation = state.fallback.is_none().then_some(state.generation);
        *self.0.generation.lock().expect("Responses 请求") = generation;
        let lease = Lease {
            session: Arc::downgrade(&self.0.session.0),
            key,
            generation: generation?,
        };
        let connection = state.idle.take().filter(|c| !c.socket.is_closed());
        Some((lease, connection))
    }

    pub(crate) fn websocket_active(&self) -> bool {
        let state = self.0.session.0.lock().expect("Responses 连接");
        state.fallback.is_none()
            && *self.0.generation.lock().expect("Responses 请求") == Some(state.generation)
    }

    pub(crate) fn fallback(&self, retry_after: Duration) -> bool {
        let now = Instant::now();
        let Some(deadline) = now.checked_add(COOLDOWN.max(retry_after)) else {
            return false;
        };
        let mut state = self.0.session.0.lock().expect("Responses 连接");
        if state.fallback.is_some()
            || *self.0.generation.lock().expect("Responses 请求") != Some(state.generation)
        {
            return false;
        }
        state.idle = None;
        state.fallback = Some(HttpFallback::Until(deadline));
        true
    }

    pub(in crate::client) fn disable_websocket(&self) {
        let mut state = self.0.session.0.lock().expect("Responses 连接");
        state.idle = None;
        state.generation += 1;
        *self.0.generation.lock().expect("Responses 请求") = None;
    }

    pub(in crate::client) fn route(&self) -> Option<&HeaderValue> {
        self.0.route.get()
    }

    pub(super) fn routing(&self) -> Arc<OnceLock<HeaderValue>> {
        Arc::clone(&self.0.route)
    }

    pub(in crate::client) fn remember(&self, headers: &HeaderMap) {
        remember_route(&self.0.route, headers);
    }

    pub(super) fn metadata(&self, encoded: &EncodedRequest) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::new();
        if !self.0.session_id.is_empty() {
            metadata.insert("session_id".into(), self.0.session_id.clone());
            metadata.insert("thread_id".into(), self.0.session_id.clone());
            metadata.insert("turn_id".into(), self.0.turn_id.clone());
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

pub(super) fn remember_route(route: &OnceLock<HeaderValue>, headers: &HeaderMap) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn cooldown_expires_at_request_boundary_but_late_426_wins() {
        let cfg = LlmConfig::default();
        let route = moc_network::Route::direct();
        let encoded = EncodedRequest {
            url: "https://example.invalid/responses".into(),
            headers: vec![],
            body: Default::default(),
        };
        for advice in [Duration::ZERO, Duration::from_secs(420)] {
            let session = ResponsesSession::default();
            let old = session.turn("s", "old");
            let (lease, _) = old.checkout(&cfg, &encoded, &route, false).unwrap();
            assert!(old.fallback(advice));
            assert!(!lease.current());
            tokio::time::advance(advice.max(COOLDOWN) - Duration::from_secs(1)).await;
            let http = session.turn("s", "http");
            assert!(http.checkout(&cfg, &encoded, &route, false).is_none());
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(http.checkout(&cfg, &encoded, &route, false).is_none());
            let next = session.turn("s", "next");
            let (active, _) = next.checkout(&cfg, &encoded, &route, false).unwrap();
            assert!(!old.fallback(advice));
            assert!(active.current());
            lease.reject_upgrade();
            tokio::time::advance(COOLDOWN * 2).await;
            assert!(
                session
                    .turn("s", "last")
                    .checkout(&cfg, &encoded, &route, false)
                    .is_none()
            );
        }
    }
}
