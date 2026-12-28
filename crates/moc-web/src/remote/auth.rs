//! 配对票据和浏览器凭据分开生成。明文只在发起页、兑换请求及 Set-Cookie 中出现。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::gateway::Gateway;
use super::storage::Device;
use super::{Active, Error, Inner, Remote};
use crate::{constant_time_eq, generate_token};

const COOKIE: &str = "__Host-moc-device";
const PAIR_SECONDS: u64 = 300;
const TRUST_SECONDS: u64 = 90 * 86400;
const MAX_DEVICES: usize = 64;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn secret() -> String {
    format!("{}{}", generate_token(), generate_token())
}
fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

pub(super) fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|line| line.split(';'))
        .find_map(|item| {
            let (key, value) = item.trim().split_once('=')?;
            (key == COOKIE && value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(value)
        })
}

fn set_cookie(value: &str, remember: bool) -> HeaderValue {
    let mut text = format!("{COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Strict");
    if remember {
        text.push_str(&format!("; Max-Age={TRUST_SECONDS}"));
    }
    HeaderValue::from_str(&text).expect("凭据只含十六进制字符")
}

/// 空请求仅检查登录；后台重连不会续期。前台交互和扫码兑换分别发送 renew 和票据。
pub(super) async fn login(
    State(gate): State<Arc<Gateway>>,
    headers: HeaderMap,
    supplied: String,
) -> Response {
    let remote = &gate.remote;
    let result = match supplied.as_str() {
        "" | "renew" => {
            let Some(value) = cookie(&headers) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            remote.check(gate.id, value, !supplied.is_empty()).await
        }
        ticket => remote.exchange(gate.id, ticket).await.map(Some),
    };
    match result {
        Ok(Some(value)) => ([(header::SET_COOKIE, value)], Json(true)).into_response(),
        Ok(None) => Json(true).into_response(),
        Err(status) => status.into_response(),
    }
}

#[derive(Serialize)]
pub(super) struct Pairing {
    id: String,
    link: String,
    expires: u64,
}

struct Ticket {
    id: String,
    digest: String,
    expires: u64,
    remember: bool,
    attempts: u8,
    window: Instant,
}

#[derive(Serialize)]
pub(super) struct DeviceInfo {
    id: String,
    last_used: u64,
    remembered: bool,
}

impl Device {
    fn valid(&self, time: u64) -> bool {
        time.saturating_sub(self.last_used) < TRUST_SECONDS
    }

    fn info(&self, remembered: bool) -> DeviceInfo {
        DeviceInfo {
            id: self.id.clone(),
            last_used: self.last_used,
            remembered,
        }
    }
}

#[derive(Default)]
pub(super) struct Access {
    ticket: Option<Ticket>,
    temporary: Vec<Device>,
    connections: HashMap<String, CancellationToken>,
}

impl Access {
    pub fn ticket_id(&self) -> Option<String> {
        self.ticket.as_ref().map(|t| t.id.clone())
    }
    pub fn invalidate(&mut self) {
        self.ticket = None;
    }

    fn consume(&mut self, value: &str, time: u64) -> Result<bool, StatusCode> {
        let ticket = self.ticket.as_mut().ok_or(StatusCode::UNAUTHORIZED)?;
        if ticket.window.elapsed() >= Duration::from_secs(10) {
            ticket.attempts = 0;
            ticket.window = Instant::now();
        }
        if ticket.attempts >= 10 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if ticket.expires <= time
            || !constant_time_eq(ticket.digest.as_bytes(), digest(value).as_bytes())
        {
            ticket.attempts += 1;
            return Err(StatusCode::UNAUTHORIZED);
        }
        let remember = ticket.remember;
        self.ticket = None;
        Ok(remember)
    }

    fn disconnect(&mut self, id: &str) {
        if let Some(cancel) = self.connections.remove(id) {
            cancel.cancel();
        }
    }
}

impl Inner {
    pub(super) fn devices(&self) -> Vec<DeviceInfo> {
        let time = now();
        let mut devices: Vec<_> = self
            .saved
            .devices
            .iter()
            .filter(|d| d.valid(time))
            .map(|d| d.info(true))
            .collect();
        if let Some(active) = &self.active {
            devices.extend(active.access.temporary.iter().map(|d| d.info(false)));
        }
        devices
    }

    fn find(&self, id: u64, value: &str, time: u64) -> Option<(&Device, bool)> {
        let active = self
            .active
            .as_ref()
            .filter(|a| a.id == id && a.url.is_some() && !a.stop.is_cancelled())?;
        let hash = digest(value);
        let matches =
            |device: &&Device| constant_time_eq(device.digest.as_bytes(), hash.as_bytes());
        if let Some(device) = active.access.temporary.iter().find(matches) {
            return Some((device, false));
        }
        if !active.standard() {
            return None;
        }
        self.saved
            .devices
            .iter()
            .find(|d| d.valid(time) && matches(d))
            .map(|d| (d, true))
    }

    fn expire_devices(&mut self, time: u64) -> bool {
        let Some(active) = self.active.as_mut().filter(|a| a.standard()) else {
            return false;
        };
        let before = self.saved.devices.len();
        self.saved.devices.retain(|device| {
            if device.valid(time) {
                return true;
            }
            active.access.disconnect(&device.id);
            false
        });
        self.saved.devices.len() != before
    }
}

impl Remote {
    fn save_trust(&self, inner: &mut Inner, saved: super::Saved) -> Result<(), StatusCode> {
        if let Err(error) = self.store.save(&saved) {
            inner.error = Some(error);
            self.changed();
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        inner.saved = saved;
        inner.error = None;
        self.changed();
        Ok(())
    }
    pub(super) async fn pair(&self, id: u64, remember: bool) -> Result<Pairing, Error> {
        let mut inner = self.inner.lock().await;
        let time = now();
        let trusted = inner.saved.devices.iter().filter(|d| d.valid(time)).count();
        let active = inner.current(id)?;
        let url = active.url.as_ref().ok_or(Error::Busy)?;
        let remember = remember && active.standard();
        let count = if remember {
            trusted
        } else {
            active.access.temporary.len()
        };
        if count >= MAX_DEVICES {
            return Err(Error::Limit);
        }
        let value = secret();
        let expires = time + PAIR_SECONDS;
        let pairing = Pairing {
            id: generate_token(),
            link: format!("{url}#pair={value}"),
            expires,
        };
        active.access.ticket = Some(Ticket {
            id: pairing.id.clone(),
            digest: digest(&value),
            expires,
            remember,
            attempts: 0,
            window: Instant::now(),
        });
        self.changed();
        Ok(pairing)
    }

    async fn exchange(&self, id: u64, value: &str) -> Result<HeaderValue, StatusCode> {
        let mut inner = self.inner.lock().await;
        let time = now();
        let active = inner.current(id).map_err(|_| StatusCode::UNAUTHORIZED)?;
        let remember = active.access.consume(value, time)?;
        self.changed();
        let value = secret();
        let device = Device {
            id: generate_token(),
            digest: digest(&value),
            last_used: time,
        };
        if remember {
            inner.expire_devices(time);
            let mut saved = inner.saved.clone();
            saved.scope = inner.profile().map(|s| s.fingerprint());
            saved.devices.push(device);
            self.save_trust(&mut inner, saved)?;
        } else {
            active.access.temporary.push(device);
        }
        Ok(set_cookie(&value, remember))
    }

    pub(super) async fn authorize(&self, id: u64, value: &str) -> Option<CancellationToken> {
        let mut inner = self.inner.lock().await;
        let device = inner.find(id, value, now())?.0.id.clone();
        let active = inner.active.as_mut()?;
        Some(
            active
                .access
                .connections
                .entry(device)
                .or_insert_with(|| active.stop.child_token())
                .clone(),
        )
    }

    async fn check(
        &self,
        id: u64,
        value: &str,
        renew: bool,
    ) -> Result<Option<HeaderValue>, StatusCode> {
        let mut inner = self.inner.lock().await;
        let time = now();
        let (device, remembered) = inner
            .find(id, value, time)
            .ok_or(StatusCode::UNAUTHORIZED)?;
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
        self.save_trust(&mut inner, saved)?;
        Ok(Some(set_cookie(value, true)))
    }

    pub(super) async fn revoke(&self, id: Option<&str>) -> Result<(), Error> {
        let mut inner = self.inner.lock().await;
        let keep = |device: &Device| id.is_some_and(|id| id != device.id);
        // 临时设备只属于当前进程，不能被其他实例持有的固定隧道锁阻止撤销。
        let temporary_only = inner.active.as_ref().is_some_and(|active| {
            id.is_some_and(|id| active.access.temporary.iter().any(|d| d.id == id))
                || (id.is_none() && inner.saved.devices.is_empty())
        });
        if !temporary_only {
            let _lock = if inner.active.as_ref().is_some_and(Active::standard) {
                None
            } else {
                let lock = self.store.lock()?;
                inner.reload(&self.store)?;
                Some(lock)
            };
            let mut saved = inner.saved.clone();
            saved.devices.retain(keep);
            if saved != inner.saved {
                self.store.save(&saved)?;
                inner.saved = saved;
            }
        }
        if let Some(active) = &mut inner.active {
            let access = &mut active.access;
            access.temporary.retain(keep);
            if let Some(id) = id {
                access.disconnect(id);
            } else {
                access.invalidate();
                for (_, cancel) in access.connections.drain() {
                    cancel.cancel();
                }
            }
        }
        self.changed();
        Ok(())
    }

    pub(super) async fn expire(&self, id: u64) {
        let mut inner = self.inner.lock().await;
        let time = now();
        let Ok(active) = inner.current(id) else {
            return;
        };
        if active
            .access
            .ticket
            .as_ref()
            .is_some_and(|t| t.expires <= time)
        {
            active.access.invalidate();
            self.changed();
        }
        if inner.expire_devices(time) {
            self.changed();
        }
    }
}

#[cfg(test)]
mod tests;
