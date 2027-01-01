//! 每个 Web 进程至多运行一个连接器，回源到已经绑定的工作台地址。

mod approval;
mod auth;
mod connector;
mod direct;
pub(crate) mod gateway;
mod management;
mod probe;
mod storage;
mod tunnel;

use std::fs::File;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::{Mutex, oneshot, watch};
use tokio_util::sync::CancellationToken;

use approval::{Approval, Approvals};
pub(crate) use direct::Direct;
use gateway::Gateway;
pub(crate) use management::management;
use storage::{Saved, Standard, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Error {
    Invalid,
    Busy,
    Bind,
    Missing,
    Domain,
    Token,
    Origin,
    Disconnected,
    Storage,
    Locked,
    Limit,
}

enum Start {
    Quick,
    Resume,
    Standard {
        domain: Option<String>,
        token: Option<String>,
        auto_start: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Stopped,
    Starting,
    AwaitingRoute,
    Verifying,
    Running,
    Stopping,
}

#[derive(Serialize)]
struct Snapshot {
    platform: &'static str,
    installed: Option<bool>,
    phase: Phase,
    id: Option<u64>,
    origin_url: String,
    url: Option<String>,
    standard: bool,
    profile: Option<Profile>,
    route: Option<Profile>,
    ticket: Option<String>,
    devices: Vec<auth::DeviceInfo>,
    pending: Vec<Approval>,
    direct: direct::Status,
    error: Option<Error>,
}

#[derive(Clone, Serialize)]
struct Profile {
    domain: String,
    auto_start: bool,
}

struct Active {
    id: u64,
    stop: CancellationToken,
    /// 未通过验证的路由只供面板回填，不参与设备授权。
    route: Option<Profile>,
    submit: Option<oneshot::Sender<Profile>>,
    /// 登记域名后可以响应探测；只有验证通过后才发布 url。
    gateway: Option<Arc<Gateway>>,
    url: Option<String>,
    access: auth::Access,
    approvals: Approvals,
    /// 固定域名运行期间独占配置，避免另一个进程覆盖已撤销的授权。
    standard_lock: Option<File>,
}

impl Active {
    fn standard(&self) -> bool {
        self.standard_lock.is_some()
    }

    fn phase(&self) -> Phase {
        if self.stop.is_cancelled() {
            Phase::Stopping
        } else if self.url.is_some() {
            Phase::Running
        } else if self.submit.is_some() {
            Phase::AwaitingRoute
        } else if self.route.is_some() {
            Phase::Verifying
        } else {
            Phase::Starting
        }
    }
}

#[derive(Default)]
struct Inner {
    installed: Option<bool>,
    sequence: u64,
    active: Option<Active>,
    error: Option<Error>,
    memory: Option<Standard>,
    saved: Saved,
}

impl Inner {
    fn profile(&self) -> Option<&Standard> {
        self.memory.as_ref().or(self.saved.standard.as_ref())
    }

    fn current(&mut self, id: u64) -> Result<&mut Active, Error> {
        self.active
            .as_mut()
            .filter(|a| a.id == id && !a.stop.is_cancelled())
            .ok_or(Error::Busy)
    }

    fn reload(&mut self, store: &Store) -> Result<(), Error> {
        self.saved = store.load()?;
        if self.saved.standard.is_some() {
            self.memory = None;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Remote {
    addr: SocketAddr,
    cwd: Arc<PathBuf>,
    store: Store,
    inner: Arc<Mutex<Inner>>,
    direct: Arc<Mutex<Direct>>,
    changes: watch::Sender<()>,
    pub(crate) shutdown: CancellationToken,
}

impl Remote {
    #[cfg(test)]
    pub fn new(home: PathBuf, addr: SocketAddr, cwd: PathBuf) -> Self {
        let direct = Direct::prepare(&home, &cwd);
        Self::bound(home, addr, cwd, direct)
    }

    pub(crate) fn bound(home: PathBuf, addr: SocketAddr, cwd: PathBuf, mut direct: Direct) -> Self {
        direct.bound(addr.port());
        Self {
            addr,
            cwd: Arc::new(cwd),
            store: Store::new(home),
            inner: Arc::default(),
            changes: direct.changes.clone(),
            shutdown: direct.shutdown.clone(),
            direct: Arc::new(Mutex::new(direct)),
        }
    }

    fn changed(&self) {
        self.changes.send_replace(());
    }

    async fn inspect(&self) -> Result<(), Error> {
        let installed = connector::executable().is_some();
        let mut inner = self.inner.lock().await;
        inner.installed = Some(installed);
        let result = if inner.active.as_ref().is_some_and(Active::standard) {
            Ok(())
        } else {
            inner.reload(&self.store)
        };
        self.changed();
        result
    }

    async fn snapshot(&self) -> Snapshot {
        let direct = self.direct.lock().await.status();
        let inner = self.inner.lock().await;
        let active = inner.active.as_ref();
        Snapshot {
            platform: std::env::consts::OS,
            installed: inner.installed,
            phase: active.map_or(Phase::Stopped, Active::phase),
            id: active.map(|a| a.id),
            origin_url: self.origin_url(),
            url: active.and_then(|a| a.url.clone()),
            standard: active.is_some_and(Active::standard),
            profile: inner.profile().map(|profile| Profile {
                domain: profile.domain.clone(),
                auto_start: inner.saved.auto_start.as_ref() == Some(&*self.cwd),
            }),
            route: active.and_then(|a| a.route.clone()),
            ticket: inner.link_id(),
            devices: inner.devices(),
            pending: active.map(|a| a.approvals.pending()).unwrap_or_default(),
            direct,
            error: inner.error,
        }
    }

    pub(crate) async fn resume(&self) {
        let result = match self.store.load() {
            Ok(saved) if saved.auto_start.as_ref() == Some(&*self.cwd) => {
                self.start(Start::Resume).await
            }
            Ok(_) => return,
            Err(err) => Err(err),
        };
        if let Err(error) = result {
            self.inner.lock().await.error = Some(error);
            self.changed();
        }
    }

    fn origin_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn stop(&self, id: u64) -> Result<(), Error> {
        let mut changes = self.changes.subscribe();
        {
            let mut inner = self.inner.lock().await;
            let active = inner
                .active
                .as_mut()
                .filter(|a| a.id == id)
                .ok_or(Error::Busy)?;
            active.stop.cancel();
            active.access.invalidate();
            active.approvals.clear();
            // 显式 Stop 取消下次启动；关闭进程或更新重启不改变用户的选择。
            if active.standard()
                && !self.shutdown.is_cancelled()
                && inner.saved.auto_start.is_some()
            {
                inner.saved.auto_start = None;
                if let Err(err) = self.store.save(&inner.saved) {
                    self.changed();
                    return Err(err);
                }
            }
            self.changed();
        }
        while self
            .inner
            .lock()
            .await
            .active
            .as_ref()
            .is_some_and(|a| a.id == id)
        {
            let _ = changes.changed().await;
        }
        Ok(())
    }

    pub async fn close(&self) {
        self.shutdown.cancel();
        let id = self.inner.lock().await.active.as_ref().map(|a| a.id);
        if let Some(id) = id {
            let _ = self.stop(id).await;
        }
    }

    async fn forget(&self) -> Result<(), Error> {
        let mut inner = self.inner.lock().await;
        if inner.active.is_some() {
            return Err(Error::Busy);
        }
        let _lock = self.store.lock()?;
        self.store.clear()?;
        inner.saved = Saved::default();
        inner.memory = None;
        inner.error = None;
        self.changed();
        Ok(())
    }
}
