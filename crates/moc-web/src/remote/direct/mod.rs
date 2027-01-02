//! 直连与 Cloudflare 共用监听器，独立管理设备、登录申请和启动目录租约。

mod approval;
mod devices;
mod route;

pub(crate) use route::Route;

use std::fs::File;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::approval::{Approval, Approvals};
use super::storage::{Device, Store};
use super::{Error, auth};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    enabled: bool,
    lan: bool,
    login_seed: String,
    address: Option<String>,
    manual: bool,
    proxy: Option<Ipv4Addr>,
    confirmed_port: Option<u16>,
    devices: Vec<Device>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            lan: false,
            login_seed: auth::secret(),
            address: None,
            manual: false,
            proxy: None,
            confirmed_port: None,
            devices: Vec::new(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Status {
    enabled: bool,
    lan: bool,
    listening_lan: bool,
    address: Option<String>,
    manual: bool,
    proxy: Option<Ipv4Addr>,
    confirmed: bool,
    ticket: Option<String>,
    devices: Vec<auth::DeviceInfo>,
    pending: Vec<Approval>,
    error: Option<Error>,
}

#[derive(Serialize)]
pub(super) struct Credentials {
    id: String,
    token: String,
    link: Option<String>,
}

pub(crate) struct Direct {
    store: Store,
    lease: Result<File, Error>,
    config: Config,
    port: u16,
    listening_lan: bool,
    listener: Option<tokio::sync::mpsc::Sender<crate::Rebind>>,
    lan_stop: CancellationToken,
    lan_access: auth::Access,
    cookie: String,
    stop: CancellationToken,
    access: auth::Access,
    pub(super) approvals: Approvals,
    timer_active: bool,
    pub(super) shutdown: CancellationToken,
    pub(super) changes: watch::Sender<()>,
}

/// 只保存浏览器实际会发送的规范化源，不接受路径、用户名、通配符或回环别名。
fn origin(input: &str) -> Result<String, Error> {
    let url = reqwest::Url::parse(input).map_err(|_| Error::Invalid)?;
    let host = url.host_str().ok_or(Error::Invalid)?;
    if input.len() > 300
        || !matches!(url.scheme(), "http" | "https")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || host == "localhost"
        || host.ends_with('.')
        || url.port() == Some(0)
        || host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
        || input.contains(['@', '?', '#', '\\'])
        || input.chars().any(char::is_whitespace)
        || input
            .trim_end_matches('/')
            .split_once("://")
            .is_none_or(|(_, rest)| rest.contains('/'))
    {
        return Err(Error::Invalid);
    }
    Ok(url.origin().ascii_serialization())
}

impl Direct {
    /// cwd 来自 core 的规范化启动目录。必须在决定绑定地址前取得独占租约。
    pub(crate) fn prepare(home: &Path, cwd: &Path) -> Self {
        let scope = format!("{:x}", Sha256::digest(cwd.as_os_str().as_encoded_bytes()));
        let store = Store::direct(home, &scope);
        let mut config = Config::default();
        let lease = store.lock().and_then(|file| {
            let saved: Config = store.read()?;
            if saved.login_seed.len() != 64
                || !saved.login_seed.bytes().all(|b| b.is_ascii_hexdigit())
                || saved
                    .address
                    .as_ref()
                    .is_some_and(|url| origin(url).as_ref() != Ok(url))
            {
                return Err(Error::Storage);
            }
            config = saved;
            Ok(file)
        });
        let shutdown = CancellationToken::new();
        let changes = watch::channel(()).0;
        let cookie = format!("moc-direct-{}", &scope[..24]);
        let stop = shutdown.child_token();
        Self {
            store,
            lease,
            listening_lan: config.enabled && config.lan,
            listener: None,
            lan_stop: stop.child_token(),
            lan_access: auth::Access::default(),
            config,
            port: 0,
            approvals: Approvals::direct(&changes, &cookie),
            cookie,
            stop,
            access: auth::Access::default(),
            changes,
            timer_active: false,
            shutdown,
        }
    }

    pub(crate) fn bind_ip(&self) -> Ipv4Addr {
        if self.listening_lan {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        }
    }

    pub(crate) fn attach(&mut self, tx: tokio::sync::mpsc::Sender<crate::Rebind>) {
        self.listener = Some(tx);
    }
    pub(super) fn bound(&mut self, port: u16) {
        self.port = port;
        if !self.config.manual
            && let Some(address) = &mut self.config.address
        {
            let mut url = reqwest::Url::parse(address).expect("已校验的直连地址");
            url.set_port(Some(port)).expect("直连使用 HTTP");
            *address = url.origin().ascii_serialization();
        }
    }

    fn changed(&self) {
        self.changes.send_replace(());
    }

    fn save(&mut self, next: Config) -> Result<(), Error> {
        self.lease.as_ref().map_err(|e| *e)?;
        self.store.write(&next)?;
        self.config = next;
        self.changed();
        Ok(())
    }

    fn disconnect(&mut self) {
        self.stop.cancel();
        self.stop = self.shutdown.child_token();
        self.lan_stop = self.stop.child_token();
        self.lan_access = auth::Access::default();
        self.approvals.clear();
        self.timer_active = false;
        self.access = auth::Access::default();
        self.changed();
    }

    async fn rebind(&mut self, lan: bool) -> Result<(), Error> {
        let listener = self.listener.as_ref().ok_or(Error::Bind)?;
        if !crate::listener::request(listener, lan).await {
            return Err(Error::Bind);
        }
        self.listening_lan = lan;
        self.changed();
        Ok(())
    }

    async fn network(&mut self, next: Config) -> Result<(), Error> {
        self.lease.as_ref().map_err(|e| *e)?;
        let lan = next.enabled && next.lan;
        let switching = lan != self.listening_lan;
        if switching {
            self.rebind(lan).await?;
        }
        // 关闭入口即使写盘失败也在当前实例生效；局域网与回环转发的设备连接分开取消。
        if !next.enabled {
            self.config.enabled = false;
            self.disconnect();
        } else if switching && !lan {
            self.config.lan = false;
            self.lan_stop.cancel();
            self.lan_stop = self.stop.child_token();
            self.lan_access = auth::Access::default();
            self.approvals.clear();
        }
        let result = self.save(next);
        if result.is_err() && switching && lan {
            self.rebind(false).await?;
        }
        result
    }

    pub(super) fn address(
        &mut self,
        address: Option<&str>,
        proxy: Option<Ipv4Addr>,
    ) -> Result<(), Error> {
        let address = address.map(origin).transpose()?;
        if proxy.is_some() && !address.as_ref().is_some_and(|s| s.starts_with("https://")) {
            return Err(Error::Invalid);
        }
        let changed = self.config.address != address || self.config.proxy != proxy;
        self.save(Config {
            manual: address.is_some(),
            address,
            proxy,
            confirmed_port: Some(self.port),
            ..self.config.clone()
        })?;
        if changed {
            self.disconnect();
        }
        Ok(())
    }

    pub(super) fn confirm(&mut self, address: &str) -> Result<(), Error> {
        if self.config.address.as_deref() != Some(address) {
            return Err(Error::Invalid);
        }
        self.save(Config {
            confirmed_port: Some(self.port),
            ..self.config.clone()
        })
    }

    fn confirmed(&self) -> bool {
        self.config.address.is_some() && self.config.confirmed_port == Some(self.port)
    }

    fn token(&self) -> String {
        auth::digest(&self.config.login_seed)
    }

    fn ticket(&self) -> String {
        let target = self.config.address.as_deref().unwrap_or_default();
        auth::digest(&format!("{}:{target}:{}", self.token(), self.confirmed()))
    }

    pub(super) fn credentials(&self) -> Result<Credentials, Error> {
        if !self.config.enabled {
            return Err(Error::Busy);
        }
        let token = self.token();
        let link = self
            .config
            .address
            .as_ref()
            .filter(|_| self.confirmed())
            .map(|url| format!("{url}/#token={token}"));
        Ok(Credentials {
            id: self.ticket(),
            token,
            link,
        })
    }

    pub(super) fn status(&self) -> Status {
        Status {
            enabled: self.config.enabled,
            lan: self.config.lan,
            listening_lan: self.listening_lan,
            address: self.config.address.clone(),
            manual: self.config.manual,
            proxy: self.config.proxy,
            confirmed: self.confirmed(),
            ticket: self.config.enabled.then(|| self.ticket()),
            devices: self
                .config
                .devices
                .iter()
                .map(|device| device.info(true))
                .collect(),
            pending: self.approvals.pending(),
            error: self.lease.as_ref().err().copied(),
        }
    }
}

impl super::Remote {
    pub(super) async fn set_network(
        &self,
        enabled: Option<bool>,
        lan: Option<bool>,
    ) -> Result<(), Error> {
        // 提交和回滚不能跟随发起请求的浏览器断开而中止。
        let direct = self.direct.clone();
        moc_shared::task::spawn_result(async move {
            let mut direct = direct.lock().await;
            let mut next = direct.config.clone();
            next.enabled = enabled.unwrap_or(next.enabled);
            next.lan = lan.unwrap_or(next.lan);
            direct.network(next).await
        })
        .await
        .map_err(|_| Error::Bind)?
    }
}
#[cfg(test)]
mod tests;
