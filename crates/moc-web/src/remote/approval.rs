//! 六位码只供两端核对。领取授权必须出示同一入口、同一源下的短期 HttpOnly Cookie。

use std::net::IpAddr;
use std::time::Duration;

use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::Instant;

use super::{Error, auth};
use crate::{constant_time_eq, generate_token};

const LIFETIME: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 8;
const WINDOW: Duration = Duration::from_secs(60);
const PER_SOURCE: usize = 3;
const PER_TUNNEL: usize = 8;

#[derive(Clone, Serialize)]
pub(super) struct Approval {
    id: String,
    code: String,
    origin: String,
    name: String,
}

struct Pending {
    info: Approval,
    digest: String,
    deadline: Instant,
    allowed: Option<bool>,
}

enum Channel {
    Direct {
        plain: String,
        secure: String,
    },
    Tunnel {
        recent: Vec<(Instant, Option<IpAddr>)>,
    },
}

pub(super) struct Approvals {
    channel: Channel,
    requests: Vec<Pending>,
    changes: watch::Sender<()>,
}

impl Approvals {
    pub fn direct(changes: &watch::Sender<()>, cookie: &str) -> Self {
        Self {
            channel: Channel::Direct {
                plain: format!("{cookie}-request"),
                secure: format!("__Host-{cookie}-request"),
            },
            requests: Vec::new(),
            changes: changes.clone(),
        }
    }

    pub fn tunnel(changes: &watch::Sender<()>) -> Self {
        Self {
            channel: Channel::Tunnel { recent: Vec::new() },
            requests: Vec::new(),
            changes: changes.clone(),
        }
    }

    pub fn pending(&self) -> Vec<Approval> {
        let now = Instant::now();
        self.requests
            .iter()
            .filter(|p| p.allowed.is_none() && p.deadline > now)
            .map(|p| p.info.clone())
            .collect()
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.requests.first().map(|p| p.deadline)
    }

    pub fn expire(&mut self) {
        self.expire_at(Instant::now());
    }

    pub fn expire_at(&mut self, now: Instant) {
        if let Channel::Tunnel { recent } = &mut self.channel {
            recent.retain(|(time, _)| now.duration_since(*time) < WINDOW);
        }
        let before = self.requests.len();
        self.requests.retain(|p| p.deadline > now);
        if before != self.requests.len() {
            self.changes.send_replace(());
        }
    }

    pub fn clear(&mut self) {
        self.requests.clear();
    }

    fn key(&self, origin: &str) -> &str {
        match &self.channel {
            Channel::Direct { plain, secure } => {
                if origin.starts_with("https://") {
                    secure
                } else {
                    plain
                }
            }
            Channel::Tunnel { .. } => "__Host-moc-device-request",
        }
    }

    fn receipt(&self, origin: &str, headers: &HeaderMap) -> Option<usize> {
        let digest = auth::digest(auth::named_cookie(headers, self.key(origin))?);
        self.requests.iter().position(|p| {
            p.info.origin == origin && constant_time_eq(p.digest.as_bytes(), digest.as_bytes())
        })
    }

    pub fn request(&mut self, origin: &str, headers: &HeaderMap) -> Response {
        self.expire();
        if let Some(index) = self.receipt(origin, headers) {
            return Json(&self.requests[index].info.code).into_response();
        }
        if self.requests.len() >= MAX_PENDING {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        if let Channel::Tunnel { recent } = &mut self.channel {
            // 仅用 Cloudflare 的来源提示做限流，缺失时共用一组。换地址、取消或拒绝都不返还隧道额度。
            let source = headers
                .get("cf-connecting-ip")
                .and_then(|value| value.to_str().ok()?.parse::<IpAddr>().ok())
                .map(|ip| ip.to_canonical());
            if recent.len() >= PER_TUNNEL
                || recent.iter().filter(|(_, ip)| *ip == source).count() >= PER_SOURCE
            {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            recent.push((Instant::now(), source));
        }
        let code = loop {
            let n = uuid::Uuid::new_v4().as_u128() % 1_000_000;
            let code = format!("{n:06}");
            if !self.requests.iter().any(|p| p.info.code == code) {
                break code;
            }
        };
        let secret = auth::secret();
        let cookie = auth::device_cookie(
            self.key(origin),
            &secret,
            origin.starts_with("https://"),
            Some(LIFETIME.as_secs()),
        );
        self.requests.push(Pending {
            info: Approval {
                id: generate_token(),
                code: code.clone(),
                origin: origin.to_owned(),
                name: auth::browser_name(headers),
            },
            digest: auth::digest(&secret),
            deadline: Instant::now() + LIFETIME,
            allowed: None,
        });
        self.changes.send_replace(());
        ([(header::SET_COOKIE, cookie)], Json(code)).into_response()
    }

    pub fn decide(&mut self, id: &str, allow: bool) -> Result<(), Error> {
        self.expire();
        let pending = self
            .requests
            .iter_mut()
            .find(|p| p.info.id == id && p.allowed.is_none())
            .ok_or(Error::Invalid)?;
        pending.allowed = Some(allow);
        self.changes.send_replace(());
        Ok(())
    }

    pub fn cancel(&mut self, origin: &str, headers: &HeaderMap) {
        if let Some(index) = self.receipt(origin, headers) {
            self.requests.remove(index);
            self.changes.send_replace(());
        }
    }

    /// 调用方持锁签发设备 Cookie，成功后再移除申请，写入失败仍可凭原 Cookie 重试。
    pub fn approved_name(
        &mut self,
        origin: &str,
        headers: &HeaderMap,
    ) -> Result<String, StatusCode> {
        self.expire();
        let index = self.receipt(origin, headers).ok_or(StatusCode::GONE)?;
        match self.requests[index].allowed {
            None => Err(StatusCode::ACCEPTED),
            Some(false) => {
                self.requests.remove(index);
                Err(StatusCode::FORBIDDEN)
            }
            Some(true) => Ok(self.requests[index].info.name.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_expires_even_after_allow_and_cannot_cross_origins_or_tunnels() {
        let changes = watch::channel(()).0;
        let mut approvals = Approvals::tunnel(&changes);
        let origin = "https://demo.example.org";
        let request = approvals.request(origin, &HeaderMap::new());
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            request.headers()[header::SET_COOKIE].clone(),
        );
        let id = approvals.pending()[0].id.clone();
        approvals.decide(&id, true).unwrap();
        let mut restarted = Approvals::tunnel(&changes);
        assert_eq!(
            restarted.approved_name(origin, &headers),
            Err(StatusCode::GONE)
        );
        assert_eq!(
            approvals.approved_name("https://other.example.org", &headers),
            Err(StatusCode::GONE)
        );
        approvals.expire_at(approvals.next_deadline().unwrap());
        assert_eq!(
            approvals.approved_name(origin, &headers),
            Err(StatusCode::GONE)
        );
    }

    #[test]
    fn tunnel_limits_new_requests_not_refreshes_or_claims() {
        let changes = watch::channel(()).0;
        let mut approvals = Approvals::tunnel(&changes);
        let origin = "https://demo.example.org";
        let mut headers = HeaderMap::new();
        let first = approvals.request(origin, &headers);
        let mut receipt = HeaderMap::new();
        receipt.insert(header::COOKIE, first.headers()[header::SET_COOKIE].clone());
        let id = approvals.pending()[0].id.clone();
        for _ in 1..PER_SOURCE {
            assert_eq!(approvals.request(origin, &headers).status(), StatusCode::OK);
        }
        assert_eq!(
            approvals.request(origin, &headers).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(approvals.request(origin, &receipt).status(), StatusCode::OK);
        approvals.decide(&id, false).unwrap();
        assert_eq!(
            approvals.approved_name(origin, &receipt),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            approvals.request(origin, &headers).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        for n in PER_SOURCE..PER_TUNNEL {
            headers.insert("cf-connecting-ip", format!("192.0.2.{n}").parse().unwrap());
            assert_eq!(approvals.request(origin, &headers).status(), StatusCode::OK);
        }
        assert_eq!(
            approvals.request(origin, &headers).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        approvals.expire_at(Instant::now() + WINDOW);
        assert_eq!(approvals.request(origin, &headers).status(), StatusCode::OK);
        assert_eq!(approvals.pending().len(), MAX_PENDING);
        assert_eq!(
            approvals.request(origin, &headers).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        let stale = approvals.pending()[0].id.clone();
        approvals.expire_at(Instant::now() + LIFETIME);
        assert_eq!(approvals.decide(&stale, true), Err(Error::Invalid));
    }
}
