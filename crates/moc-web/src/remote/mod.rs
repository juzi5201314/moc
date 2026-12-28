//! 每个 Web 进程至多运行一个连接器。只把本机管理路由挂到原监听器。

mod auth;
mod connector;
mod gateway;
mod management;
mod probe;
mod storage;

use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::AppState;
use connector::Connector;
use gateway::Gateway;
pub(crate) use management::management;
use storage::{Saved, Standard, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Error {
    Invalid,
    Busy,
    Missing,
    Domain,
    Token,
    Port,
    Origin,
    Disconnected,
    Storage,
    Locked,
    Limit,
}

enum Start {
    Quick,
    Standard {
        domain: String,
        port: u16,
        token: Option<String>,
        remember: bool,
    },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Serialize)]
struct Snapshot {
    platform: &'static str,
    installed: Option<bool>,
    phase: Phase,
    id: Option<u64>,
    url: Option<String>,
    standard: bool,
    profile: Option<Profile>,
    ticket: Option<String>,
    devices: Vec<auth::DeviceInfo>,
    error: Option<Error>,
}

#[derive(Serialize)]
struct Profile {
    domain: String,
    port: u16,
    saved: bool,
}

struct Active {
    id: u64,
    stop: CancellationToken,
    url: Option<String>,
    access: auth::Access,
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
    store: Store,
    inner: Arc<Mutex<Inner>>,
    changes: watch::Sender<()>,
    pub(crate) shutdown: CancellationToken,
}

impl Remote {
    pub fn new(home: PathBuf) -> Self {
        Self {
            store: Store::new(home),
            inner: Arc::default(),
            changes: watch::channel(()).0,
            shutdown: CancellationToken::new(),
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
        let inner = self.inner.lock().await;
        let active = inner.active.as_ref();
        Snapshot {
            platform: std::env::consts::OS,
            installed: inner.installed,
            phase: active.map_or(Phase::Stopped, Active::phase),
            id: active.map(|a| a.id),
            url: active.and_then(|a| a.url.clone()),
            standard: active.is_some_and(Active::standard),
            profile: inner.profile().map(|profile| Profile {
                domain: profile.domain.clone(),
                port: profile.port,
                saved: inner.saved.standard.is_some(),
            }),
            ticket: active.and_then(|a| a.access.ticket_id()),
            devices: inner.devices(),
            error: inner.error,
        }
    }

    async fn start(&self, app: AppState, request: Start) -> Result<u64, Error> {
        self.launch(request, connector::executable(), move |gate, listener| async move {
            gate.remote.serve(gate.clone(), app, listener).await
        }).await
    }

    async fn launch<F>(
        &self,
        request: Start,
        path: Option<PathBuf>,
        serve: impl FnOnce(Arc<Gateway>, TcpListener) -> F + Send + 'static,
    ) -> Result<u64, Error>
    where
        F: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let mut inner = self.inner.lock().await;
        if self.shutdown.is_cancelled() || inner.active.is_some() {
            return Err(Error::Busy);
        }
        inner.installed = Some(path.is_some());
        self.changed();
        let path = path.ok_or(Error::Missing)?;
        let (settings, lock, remember) = match request {
            Start::Quick => (None, None, false),
            Start::Standard {
                domain,
                port,
                token,
                remember,
            } => {
                let domain = probe::domain(&domain)?;
                if port == 0 {
                    return Err(Error::Port);
                }
                let lock = self.store.lock()?;
                inner.reload(&self.store)?;
                let token = token
                    .or_else(|| inner.profile().map(|s| s.token.clone()))
                    .ok_or(Error::Token)?;
                if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err(Error::Token);
                }
                (
                    Some(Standard {
                        domain,
                        port,
                        token,
                    }),
                    Some(lock),
                    remember,
                )
            }
        };
        let port = settings.as_ref().map_or(0, |s| s.port);
        let (listener, _) = crate::listen(port, false).await.map_err(|_| Error::Port)?;
        let port = listener.local_addr().map_err(|_| Error::Port)?.port();
        if let Some(profile) = &settings {
            let saved = inner.saved.configure(profile, remember);
            if saved != inner.saved {
                self.store.save(&saved)?;
            }
            inner.saved = saved;
            inner.memory = (!remember).then(|| profile.clone());
        }
        let connector = Connector {
            path,
            port,
            standard: settings,
        };
        inner.sequence += 1;
        let id = inner.sequence;
        let stop = self.shutdown.child_token();
        inner.active = Some(Active {
            id,
            stop: stop.clone(),
            url: None,
            access: auth::Access::default(),
            standard_lock: lock,
        });
        inner.error = None;
        self.changed();
        let remote = self.clone();
        moc_shared::task::spawn(async move {
            let result = connector
                .run(stop.clone(), async |domain| {
                    let gate = Gateway::new(remote.clone(), id, stop.clone(), domain);
                    serve(gate, listener).await
                })
                .await;
            stop.cancel();
            let mut inner = remote.inner.lock().await;
            if inner.active.as_ref().is_some_and(|a| a.id == id) {
                inner.active = None;
                inner.error = result.err();
                remote.changed();
            }
        });
        Ok(id)
    }

    async fn serve(
        &self,
        gate: Arc<Gateway>,
        app: AppState,
        listener: TcpListener,
    ) -> Result<(), Error> {
        let server = axum::serve(listener, gate.router(app));
        tokio::select! {
            _ = std::future::IntoFuture::into_future(server) => Err(Error::Disconnected),
            result = async {
                probe::verify(&gate.domain, &gate.challenge).await?;
                {
                    let mut inner = self.inner.lock().await;
                    inner.current(gate.id)?.url = Some(format!("https://{}/", gate.domain));
                    gate.ready.store(true, Ordering::Release);
                    self.changed();
                }
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    self.expire(gate.id).await;
                }
            } => result,
        }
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
