//! 登录令牌只用于换取设备 Cookie。授权按工作台、协议和主机隔离，不依赖监听端口。

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio_util::sync::CancellationToken;

use super::{Config, Device, Direct, Error, Route, auth};
use crate::constant_time_eq;

impl Route {
    fn site(&self) -> &str {
        // 入口已限定为 IPv4 或域名；仅移除主机后的端口。
        self.origin
            .rsplit_once(':')
            .filter(|(_, port)| !port.starts_with("//"))
            .map_or(&self.origin, |(site, _)| site)
    }
}

impl Direct {
    pub(super) fn cookie_name(&self, route: &Route) -> String {
        if route.secure {
            format!("__Host-{}", self.cookie)
        } else {
            self.cookie.clone()
        }
    }

    fn cookie_header(&self, route: &Route, secret: &str) -> HeaderValue {
        auth::device_cookie(
            &self.cookie_name(route),
            secret,
            route.secure,
            Some(auth::COOKIE_SECONDS),
        )
    }

    fn device<'a>(&self, route: &Route, headers: &'a HeaderMap) -> Option<(usize, &'a str)> {
        if route.stop.is_cancelled() {
            return None;
        }
        let value = auth::named_cookie(headers, &self.cookie_name(route))?;
        let hash = auth::digest(value);
        let index = self.config.devices.iter().position(|d| {
            d.site.as_deref() == Some(route.site())
                && constant_time_eq(d.digest.as_bytes(), hash.as_bytes())
        })?;
        Some((index, value))
    }

    pub(in crate::remote) fn authorize(
        &mut self,
        route: &Route,
        headers: &HeaderMap,
    ) -> Option<CancellationToken> {
        let (index, _) = self.device(route, headers)?;
        let id = self.config.devices[index].id.clone();
        let access = if route.lan {
            &mut self.lan_access
        } else {
            &mut self.access
        };
        Some(access.connect(id, &route.stop))
    }

    fn remember(&self, route: &Route, next: &mut Config) {
        if !next.manual && next.address.is_none() {
            next.address = Some(route.origin.clone());
        }
        if next.address.as_deref() == Some(&route.origin) {
            next.confirmed_port = Some(self.port);
        }
    }

    pub(super) fn issue(&mut self, route: &Route, name: String) -> Result<HeaderValue, StatusCode> {
        if self.config.devices.len() >= auth::MAX_DEVICES {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let secret = auth::secret();
        let mut next = self.config.clone();
        self.remember(route, &mut next);
        next.devices
            .push(Device::new(&secret, name, Some(route.site().into())));
        self.save(next)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(self.cookie_header(route, &secret))
    }

    fn check(&mut self, route: &Route, index: usize, value: &str, renew: bool) -> Response {
        let time = auth::now();
        let renew = renew && time.saturating_sub(self.config.devices[index].last_used) >= 3600;
        let confirm = !self.confirmed()
            && self
                .config
                .address
                .as_ref()
                .is_none_or(|url| url == &route.origin);
        if renew || confirm {
            let mut next = self.config.clone();
            self.remember(route, &mut next);
            if renew {
                next.devices[index].last_used = time;
            }
            if let Err(error) = self.save(next) {
                return error.into_response();
            }
        }
        if renew {
            (
                [(header::SET_COOKIE, self.cookie_header(route, value))],
                Json(true),
            )
                .into_response()
        } else {
            Json(true).into_response()
        }
    }

    pub(super) fn login(
        &mut self,
        route: &Route,
        path: &str,
        headers: &HeaderMap,
        supplied: &str,
    ) -> Response {
        if route.stop.is_cancelled() || !self.config.enabled {
            return StatusCode::GONE.into_response();
        }
        if let Some((index, value)) = self.device(route, headers) {
            self.approvals.cancel(&route.origin, headers);
            return self.check(route, index, value, !supplied.is_empty());
        }
        let name = match path {
            "/auth/request" => return self.approvals.request(&route.origin, headers),
            "/auth/claim" => self.approvals.approved_name(&route.origin, headers),
            "/auth" if constant_time_eq(self.token().as_bytes(), supplied.as_bytes()) => {
                Ok(auth::browser_name(headers))
            }
            _ => Err(StatusCode::UNAUTHORIZED),
        };
        match name.and_then(|name| self.issue(route, name)) {
            Ok(cookie) => {
                self.approvals.cancel(&route.origin, headers);
                ([(header::SET_COOKIE, cookie)], Json(true)).into_response()
            }
            Err(status) => status.into_response(),
        }
    }

    pub(in crate::remote) fn rename(&mut self, id: &str, name: &str) -> Result<(), Error> {
        let mut next = self.config.clone();
        auth::rename(&mut next.devices, id, name)?;
        self.save(next)
    }

    pub(in crate::remote) fn revoke(&mut self, id: Option<&str>) -> Result<(), Error> {
        let mut next = self.config.clone();
        next.devices
            .retain(|device| id.is_some_and(|id| device.id != id));
        if id.is_some() && next.devices.len() == self.config.devices.len() {
            return Err(Error::Invalid);
        }
        next.login_seed = auth::secret();
        self.save(next)?;
        if let Some(id) = id {
            self.access.disconnect(id);
            self.lan_access.disconnect(id);
        } else {
            self.disconnect();
        }
        Ok(())
    }
}
