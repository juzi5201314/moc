//! 审批号和六位码可以展示，领取凭据只写入申请浏览器的短期 HttpOnly Cookie。

use std::time::Duration;

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tokio::time::Instant;

use super::{Direct, Error, Route, auth};
use crate::{constant_time_eq, generate_token};

const LIFETIME: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 8;

#[derive(Clone, Serialize)]
pub(super) struct Approval {
    id: String,
    code: String,
    origin: String,
    name: String,
}

pub(super) struct Pending {
    info: Approval,
    digest: String,
    pub(super) deadline: Instant,
    allowed: Option<bool>,
}

impl Direct {
    pub(super) fn pending(&self) -> Vec<Approval> {
        self.requests
            .iter()
            .filter(|p| p.allowed.is_none() && p.deadline > Instant::now())
            .map(|p| p.info.clone())
            .collect()
    }

    pub(super) fn expire(&mut self) {
        let before = self.requests.len();
        self.requests.retain(|p| p.deadline > Instant::now());
        if before != self.requests.len() {
            self.changed();
        }
    }

    fn receipt(&self, route: &Route, headers: &HeaderMap) -> Option<usize> {
        let key = format!("{}-request", self.cookie_name(route));
        let digest = auth::digest(auth::named_cookie(headers, &key)?);
        self.requests.iter().position(|p| {
            p.info.origin == route.origin
                && constant_time_eq(p.digest.as_bytes(), digest.as_bytes())
        })
    }

    pub(super) fn request(&mut self, route: &Route, headers: &HeaderMap) -> Response {
        if let Some(index) = self.receipt(route, headers) {
            return Json(&self.requests[index].info.code).into_response();
        }
        if self.requests.len() >= MAX_PENDING {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let code = loop {
            let n = uuid::Uuid::new_v4().as_u128() % 1_000_000;
            let code = format!("{n:06}");
            if !self.requests.iter().any(|p| p.info.code == code) {
                break code;
            }
        };
        let secret = auth::secret();
        let key = format!("{}-request", self.cookie_name(route));
        let cookie = auth::device_cookie(&key, &secret, route.secure, Some(LIFETIME.as_secs()));
        let deadline = Instant::now() + LIFETIME;
        self.requests.push(Pending {
            info: Approval {
                id: generate_token(),
                code: code.clone(),
                origin: route.origin.clone(),
                name: auth::browser_name(headers),
            },
            digest: auth::digest(&secret),
            deadline,
            allowed: None,
        });
        self.changed();
        ([(header::SET_COOKIE, cookie)], Json(code)).into_response()
    }

    pub(in crate::remote) fn decide(&mut self, id: &str, allow: bool) -> Result<(), Error> {
        self.expire();
        let pending = self
            .requests
            .iter_mut()
            .find(|p| p.info.id == id && p.allowed.is_none())
            .ok_or(Error::Invalid)?;
        pending.allowed = Some(allow);
        self.changed();
        Ok(())
    }

    pub(super) fn cancel_request(&mut self, route: &Route, headers: &HeaderMap) {
        if let Some(index) = self.receipt(route, headers) {
            self.requests.remove(index);
            self.changed();
        }
    }

    pub(super) fn claim(
        &mut self,
        route: &Route,
        headers: &HeaderMap,
    ) -> Result<HeaderValue, StatusCode> {
        let index = self.receipt(route, headers).ok_or(StatusCode::GONE)?;
        match self.requests[index].allowed {
            None => Err(StatusCode::ACCEPTED),
            Some(false) => {
                self.requests.remove(index);
                Err(StatusCode::FORBIDDEN)
            }
            Some(true) => {
                let name = self.requests[index].info.name.clone();
                let cookie = self.issue(route, name)?;
                self.requests.remove(index);
                Ok(cookie)
            }
        }
    }
}

impl crate::remote::Remote {
    pub(in crate::remote) async fn direct_login(
        &self,
        route: &Route,
        path: &str,
        headers: &HeaderMap,
        supplied: &str,
    ) -> Response {
        let mut direct = self.direct.lock().await;
        direct.expire();
        let result = direct.login(route, path, headers, supplied);
        if !direct.timer_active && !direct.requests.is_empty() {
            direct.timer_active = true;
            // 同一轮申请共用定时器；等待期间不持有实例租约。
            let state = std::sync::Arc::downgrade(&self.direct);
            let stop = route.stop.clone();
            moc_shared::task::spawn(async move {
                loop {
                    let Some(direct) = state.upgrade() else {
                        return;
                    };
                    let next = {
                        let mut direct = direct.lock().await;
                        if stop.is_cancelled() {
                            return;
                        }
                        direct.expire();
                        let next = direct.requests.first().map(|p| p.deadline);
                        direct.timer_active = next.is_some();
                        next
                    };
                    drop(direct);
                    let Some(deadline) = next else { return };
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            });
        }
        result
    }
}
