//! 隧道登录在同一把锁内校验入口、消费领取凭据并签发设备 Cookie。

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::{
    Active, Device, Inner, MAX_DEVICES, Remote, browser_name, cookie, now, secret, set_cookie,
};
use crate::constant_time_eq;

impl Remote {
    pub(in crate::remote) async fn tunnel_login(
        &self,
        id: u64,
        path: &str,
        headers: &HeaderMap,
        supplied: &str,
    ) -> Response {
        let mut inner = self.inner.lock().await;
        let result = self.login(&mut inner, id, path, headers, supplied);
        result.unwrap_or_else(IntoResponse::into_response)
    }

    fn login(
        &self,
        inner: &mut Inner,
        id: u64,
        path: &str,
        headers: &HeaderMap,
        supplied: &str,
    ) -> Result<Response, StatusCode> {
        let remember = inner.active.as_ref().is_some_and(Active::standard);
        let link = path == "/auth" && !matches!(supplied, "" | "renew");
        // Standard 书签和审批轮询复用已有设备。Quick 显式打开的新链接仍只兑换一次。
        if (!link || remember)
            && let Some(value) = cookie(headers)
        {
            match self.check(inner, id, value, !supplied.is_empty()) {
                Ok(renewed) => return Ok(signed_in(inner, headers, renewed)),
                Err(StatusCode::UNAUTHORIZED) => {}
                Err(status) => return Err(status),
            }
        }
        if path == "/auth" && !link {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let saved_count = inner.saved.devices.len();
        let active = inner.current(id).map_err(|_| StatusCode::UNAUTHORIZED)?;
        let origin = active
            .url
            .as_deref()
            .ok_or(StatusCode::UNAUTHORIZED)?
            .trim_end_matches('/');
        let count = if remember {
            saved_count
        } else {
            active.access.temporary.len()
        };
        if count >= MAX_DEVICES {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let name = match path {
            "/auth/request" => return Ok(active.approvals.request(origin, headers)),
            "/auth/claim" => active.approvals.approved_name(origin, headers)?,
            "/auth" if link => {
                if remember {
                    let token = inner.private_token().ok_or(StatusCode::UNAUTHORIZED)?;
                    if !constant_time_eq(token.as_bytes(), supplied.as_bytes()) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                } else {
                    active.access.consume(supplied, now())?;
                }
                browser_name(headers)
            }
            _ => return Err(StatusCode::UNAUTHORIZED),
        };
        let cookie = self.issue(inner, id, name)?;
        Ok(signed_in(inner, headers, Some(cookie)))
    }

    fn issue(&self, inner: &mut Inner, id: u64, name: String) -> Result<HeaderValue, StatusCode> {
        let active = inner.current(id).map_err(|_| StatusCode::UNAUTHORIZED)?;
        let remember = active.standard();
        let value = secret();
        let device = Device::new(&value, name, None);
        if remember {
            let mut saved = inner.saved.clone();
            saved.devices.push(device);
            self.save_trust(inner, saved)?;
        } else {
            active.access.temporary.push(device);
            self.changed();
        }
        Ok(set_cookie(&value, remember))
    }

    pub(super) fn check(
        &self,
        inner: &mut Inner,
        id: u64,
        value: &str,
        renew: bool,
    ) -> Result<Option<HeaderValue>, StatusCode> {
        let time = now();
        let (device, remembered) = inner.find(id, value).ok_or(StatusCode::UNAUTHORIZED)?;
        if !renew || !remembered || time.saturating_sub(device.last_used) < 3600 {
            return Ok(None);
        }
        let mut saved = inner.saved.clone();
        let record = saved
            .devices
            .iter_mut()
            .find(|d| d.id == device.id)
            .expect("受信设备已匹配");
        record.last_used = time;
        self.save_trust(inner, saved)?;
        Ok(Some(set_cookie(value, true)))
    }

    #[cfg(test)]
    pub(super) async fn exchange(&self, id: u64, value: &str) -> Result<HeaderValue, StatusCode> {
        let mut inner = self.inner.lock().await;
        let response = self.login(&mut inner, id, "/auth", &HeaderMap::new(), value)?;
        Ok(response.headers()[header::SET_COOKIE].clone())
    }
}

fn signed_in(inner: &mut Inner, headers: &HeaderMap, cookie: Option<HeaderValue>) -> Response {
    let active = inner.active.as_mut().expect("已校验当前隧道");
    let url = active.url.as_deref().expect("已校验隧道地址");
    active.approvals.cancel(url.trim_end_matches('/'), headers);
    match cookie {
        Some(cookie) => ([(header::SET_COOKIE, cookie)], Json(true)).into_response(),
        None => Json(true).into_response(),
    }
}
