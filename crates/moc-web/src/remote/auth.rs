//! Quick 兑换一次性票据。Standard 和 Direct 使用可重置的私人链接，分别签发设备 Cookie。

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::storage::Device;
use super::{Active, Error, Inner, Remote};
use crate::{constant_time_eq, generate_token};

const COOKIE: &str = "__Host-moc-device";
const PAIR_SECONDS: u64 = 300;
// 浏览器对持久 Cookie 的有效期有上限，常用设备在前台交互时续期。
pub(super) const COOKIE_SECONDS: u64 = 400 * 86400;
pub(super) const MAX_DEVICES: usize = 64;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn secret() -> String {
    format!("{}{}", generate_token(), generate_token())
}
pub(super) fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

pub(super) fn cookie(headers: &HeaderMap) -> Option<&str> {
    named_cookie(headers, COOKIE)
}

pub(super) fn named_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|line| line.split(';'))
        .find_map(|item| {
            let (key, value) = item.trim().split_once('=')?;
            (key == name && value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(value)
        })
}

fn set_cookie(value: &str, remember: bool) -> HeaderValue {
    device_cookie(COOKIE, value, true, remember.then_some(COOKIE_SECONDS))
}

pub(super) fn device_cookie(
    name: &str,
    value: &str,
    secure: bool,
    max_age: Option<u64>,
) -> HeaderValue {
    let mut text = format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict");
    if secure {
        text.push_str("; Secure");
    }
    if let Some(seconds) = max_age {
        text.push_str(&format!("; Max-Age={seconds}"));
    }
    HeaderValue::from_str(&text).expect("凭据只含十六进制字符")
}

/// 已登录浏览器重开私人书签时复用设备，避免重复创建设备记录。
pub(super) async fn login(
    remote: &Remote,
    id: u64,
    headers: &HeaderMap,
    supplied: &str,
) -> Response {
    let current = cookie(headers);
    let check_cookie = matches!(supplied, "" | "renew")
        || (current.is_some()
            && remote
                .inner
                .lock()
                .await
                .active
                .as_ref()
                .is_some_and(Active::standard));
    if check_cookie && let Some(value) = current {
        match remote.check(id, value, !supplied.is_empty()).await {
            Ok(Some(value)) => return ([(header::SET_COOKIE, value)], Json(true)).into_response(),
            Ok(None) => return Json(true).into_response(),
            Err(StatusCode::UNAUTHORIZED) => {}
            Err(status) => return status.into_response(),
        }
    }
    if matches!(supplied, "" | "renew") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match remote.issue(id, supplied, browser_name(headers)).await {
        Ok(value) => ([(header::SET_COOKIE, value)], Json(true)).into_response(),
        Err(status) => status.into_response(),
    }
}

#[derive(Serialize)]
pub(super) struct Pairing {
    id: String,
    link: String,
    expires: Option<u64>,
}

struct Ticket {
    id: String,
    digest: String,
    expires: u64,
    attempts: u8,
    window: Instant,
}

#[derive(Serialize)]
pub(super) struct DeviceInfo {
    id: String,
    last_used: u64,
    name: String,
    remembered: bool,
}

impl Device {
    pub(super) fn new(value: &str, name: String, site: Option<String>) -> Self {
        Self {
            id: generate_token(),
            digest: digest(value),
            last_used: now(),
            name,
            site,
        }
    }

    pub(super) fn info(&self, remembered: bool) -> DeviceInfo {
        DeviceInfo {
            id: self.id.clone(),
            last_used: self.last_used,
            name: self.name.clone(),
            remembered,
        }
    }
}

/// 只使用已知标签作为初始名字，不把完整 User-Agent 写入配置或展示给用户。
pub(super) fn browser_name(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let browser = [
        ("Edg", "Edge"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("CriOS/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .into_iter()
    .find_map(|(pattern, name)| ua.contains(pattern).then_some(name))
    .unwrap_or("Web");
    match ["iPhone", "iPad", "Android", "Windows", "Mac", "Linux"]
        .into_iter()
        .find(|os| ua.contains(os))
    {
        Some(os) => format!("{browser} · {os}"),
        None => browser.into(),
    }
}

pub(super) fn rename(devices: &mut [Device], id: &str, name: &str) -> Result<(), Error> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let device = devices
        .iter_mut()
        .find(|d| d.id == id)
        .ok_or(Error::Invalid)?;
    device.name = name.to_owned();
    Ok(())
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

    fn consume(&mut self, value: &str, time: u64) -> Result<(), StatusCode> {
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
        self.ticket = None;
        Ok(())
    }

    pub(super) fn connect(&mut self, id: String, stop: &CancellationToken) -> CancellationToken {
        self.connections
            .entry(id)
            .or_insert_with(|| stop.child_token())
            .clone()
    }

    pub(super) fn disconnect(&mut self, id: &str) {
        if let Some(cancel) = self.connections.remove(id) {
            cancel.cancel();
        }
    }
}

impl Inner {
    pub(super) fn devices(&self) -> Vec<DeviceInfo> {
        let mut devices: Vec<_> = self.saved.devices.iter().map(|d| d.info(true)).collect();
        if let Some(active) = &self.active {
            devices.extend(active.access.temporary.iter().map(|d| d.info(false)));
        }
        devices
    }

    fn find(&self, id: u64, value: &str) -> Option<(&Device, bool)> {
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
        self.saved.devices.iter().find(matches).map(|d| (d, true))
    }

    fn private_token(&self) -> Option<String> {
        self.saved.login_seed.as_deref().map(digest)
    }

    // 订阅仅发送版本标识。链接本身只通过本机面板的 POST 返回。
    pub(super) fn link_id(&self) -> Option<String> {
        let active = self.active.as_ref()?;
        active.url.as_ref()?;
        if active.standard() {
            self.private_token().map(|token| digest(&token))
        } else {
            active.access.ticket_id()
        }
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
    pub(super) async fn pair(&self, id: u64) -> Result<Pairing, Error> {
        let mut inner = self.inner.lock().await;
        let active = inner.current(id)?;
        let url = active.url.as_ref().ok_or(Error::Busy)?.clone();
        if active.standard() {
            let token = inner.private_token().ok_or(Error::Storage)?;
            return Ok(Pairing {
                id: digest(&token),
                link: format!("{url}#token={token}"),
                expires: None,
            });
        }
        if active.access.temporary.len() >= MAX_DEVICES {
            return Err(Error::Limit);
        }
        let value = secret();
        let expires = now() + PAIR_SECONDS;
        let pairing = Pairing {
            id: generate_token(),
            link: format!("{url}#pair={value}"),
            expires: Some(expires),
        };
        active.access.ticket = Some(Ticket {
            id: pairing.id.clone(),
            digest: digest(&value),
            expires,
            attempts: 0,
            window: Instant::now(),
        });
        self.changed();
        Ok(pairing)
    }

    #[cfg(test)]
    async fn exchange(&self, id: u64, value: &str) -> Result<HeaderValue, StatusCode> {
        self.issue(id, value, "Web".into()).await
    }

    async fn issue(&self, id: u64, value: &str, name: String) -> Result<HeaderValue, StatusCode> {
        let mut inner = self.inner.lock().await;
        let time = now();
        let active = inner.current(id).map_err(|_| StatusCode::UNAUTHORIZED)?;
        if active.url.is_none() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let remember = active.standard();
        if remember {
            let token = inner.private_token().ok_or(StatusCode::UNAUTHORIZED)?;
            if !constant_time_eq(token.as_bytes(), value.as_bytes()) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            if inner.saved.devices.len() >= MAX_DEVICES {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
        } else {
            active.access.consume(value, time)?;
        }
        let value = secret();
        let device = Device::new(&value, name, None);
        if remember {
            let mut saved = inner.saved.clone();
            saved.devices.push(device);
            self.save_trust(&mut inner, saved)?;
        } else {
            inner
                .current(id)
                .map_err(|_| StatusCode::UNAUTHORIZED)?
                .access
                .temporary
                .push(device);
            self.changed();
        }
        Ok(set_cookie(&value, remember))
    }

    pub(super) async fn authorize(&self, id: u64, value: &str) -> Option<CancellationToken> {
        let mut inner = self.inner.lock().await;
        let device = inner.find(id, value)?.0.id.clone();
        let active = inner.active.as_mut()?;
        Some(active.access.connect(device, &active.stop))
    }

    async fn check(
        &self,
        id: u64,
        value: &str,
        renew: bool,
    ) -> Result<Option<HeaderValue>, StatusCode> {
        let mut inner = self.inner.lock().await;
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
        self.save_trust(&mut inner, saved)?;
        Ok(Some(set_cookie(value, true)))
    }

    pub(super) async fn rename(&self, id: &str, name: &str) -> Result<(), Error> {
        let mut inner = self.inner.lock().await;
        if let Some(active) = inner
            .active
            .as_mut()
            .filter(|a| a.access.temporary.iter().any(|d| d.id == id))
        {
            rename(&mut active.access.temporary, id, name)?;
        } else {
            let _lock = if inner.active.as_ref().is_some_and(Active::standard) {
                None
            } else {
                let lock = self.store.lock()?;
                inner.reload(&self.store)?;
                Some(lock)
            };
            let mut saved = inner.saved.clone();
            rename(&mut saved.devices, id, name)?;
            self.store.save(&saved)?;
            inner.saved = saved;
        }
        self.changed();
        Ok(())
    }
    pub(super) async fn revoke(&self, id: Option<&str>) -> Result<(), Error> {
        let mut inner = self.inner.lock().await;
        let keep = |device: &Device| id.is_some_and(|id| id != device.id);
        // 临时设备只属于当前进程，不能被其他实例持有的固定隧道锁阻止撤销。
        let temporary_only = inner.active.as_ref().is_some_and(|active| {
            id.is_some_and(|id| active.access.temporary.iter().any(|d| d.id == id))
                || (id.is_none() && !active.standard() && inner.saved.devices.is_empty())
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
            // 持有旧书签的设备不能在撤销后重新登录。其他已登录设备仍沿用自己的 Cookie。
            if saved.login_seed.is_some()
                && (id.is_none() || saved.devices.len() != inner.saved.devices.len())
            {
                saved.login_seed = Some(secret());
            }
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
    }
}

#[cfg(test)]
mod tests;
