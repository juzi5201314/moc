use super::*;
use moc_shared::host::{CoreServerHandle, CoreServerOps, TuiHost};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct Client {
    endpoint: PathBuf,
    instance: String,
    control: Arc<Mutex<platform::Client>>,
    ready: Arc<Ready>,
    home: PathBuf,
    closed: CancellationToken,
}

impl Client {
    pub(crate) async fn start(
        config: &CoreConfig,
        #[cfg(feature = "web")] web: Option<moc_web::WebOptions>,
    ) -> anyhow::Result<Self> {
        let identity = Identity::new(config);
        let endpoint = identity.endpoint()?;
        let end = Instant::now() + TIMEOUT;
        let mut launched = false;
        loop {
            let result = platform::connect(&endpoint).await;
            match result {
                Ok(mut stream) => {
                    send(&mut stream, &Hello::Register(identity.clone())).await?;
                    let reply =
                        timeout(TIMEOUT, recv::<Result<String, String>>(&mut stream)).await?;
                    if let Ok(reply) = reply {
                        let instance = reply.map_err(anyhow::Error::msg)?;
                        let proof = std::fs::read_to_string(endpoint.with_extension("ready"))?;
                        ensure!(proof == instance, "Core 身份校验失败");
                        let registration = Registration {
                            instance: instance.clone(),
                            cwd: config.cwd.clone(),
                            vars: std::env::vars_os()
                                .map(|(name, value)| (encode(name), encode(value)))
                                .collect(),
                            #[cfg(feature = "web")]
                            web,
                        };
                        send(&mut stream, &registration).await?;
                        let ready = timeout(TIMEOUT, recv::<Result<Ready, String>>(&mut stream))
                            .await??
                            .map_err(anyhow::Error::msg)?;
                        moc_shared::i18n::init(&ready.language);
                        return Ok(Self {
                            endpoint,
                            instance,
                            control: Arc::new(Mutex::new(stream)),
                            ready: Arc::new(ready),
                            home: identity.home,
                            closed: CancellationToken::new(),
                        });
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    if !launched {
                        let lock = std::fs::File::options()
                            .read(true)
                            .write(true)
                            .create(true)
                            .truncate(false)
                            .open(endpoint.with_extension("lock"))?;
                        if lock.try_lock().is_ok() {
                            drop(lock);
                            identity.spawn()?;
                            launched = true;
                        }
                    }
                }
                Err(e) if cfg!(windows) && e.raw_os_error() == Some(231) => (),
                Err(e) => return Err(e.into()),
            }
            ensure!(
                Instant::now() < end,
                "独立 Core 无法就绪，请检查配置、进程权限和宿主限制"
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    async fn open(&self, kind: Open) -> anyhow::Result<platform::Client> {
        let ticket: String = {
            let mut control = self.control.lock().await;
            send(&mut *control, &kind).await?;
            recv(&mut *control).await?
        };
        let mut stream = platform::connect(&self.endpoint).await?;
        send(
            &mut stream,
            &Hello::Stream {
                instance: self.instance.clone(),
                ticket,
            },
        )
        .await?;
        ensure!(stream.read_u8().await? == 1, "Core 未接受业务连接");
        Ok(stream)
    }

    async fn forward(
        &self,
        kind: Open,
        mut local: impl AsyncRead + AsyncWrite + Unpin,
    ) -> anyhow::Result<()> {
        let mut stream = timeout(TIMEOUT, self.open(kind)).await??;
        tokio::select! {
            _ = self.closed.cancelled() => (),
            result = tokio::io::copy_bidirectional(&mut local, &mut stream) => { result?; }
        }
        Ok(())
    }

    #[cfg(feature = "web")]
    pub(crate) async fn web(
        self,
        mut listener: moc_web::WebListener,
        shutdown: impl Future<Output = ()>,
    ) -> anyhow::Result<Option<crate::update::Staged>> {
        let mut restart = timeout(TIMEOUT, self.open(Open::Restart)).await??;
        let staged = recv(&mut restart);
        tokio::pin!(staged);
        let mut scope = timeout(TIMEOUT, self.open(Open::Listen)).await??;
        let _close = self.closed.clone().drop_guard();
        let mut connections = tokio::task::JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => return Ok(None),
                result = &mut staged => return result,
                request = scope.read_u8() => {
                    let ok = listener.rebind(request? == 1).await;
                    scope.write_u8(u8::from(ok)).await?;
                }
                Some(_) = connections.join_next() => (),
                (tcp, addr) = listener.accept() => {
                    let client = self.clone();
                    connections.spawn(async move { client.forward(Open::Http(addr), tcp).await });
                }
            }
        }
    }
}

impl CoreServerOps for Client {
    fn connect(
        &self,
        capacity: usize,
    ) -> (tokio::io::DuplexStream, moc_protocol::ServerConnection) {
        let (local, proxy) = tokio::io::duplex(capacity);
        let client = self.clone();
        let handle = moc_protocol::ServerConnection::bridge(async move {
            if let Err(error) = client.forward(Open::Rpc, proxy).await {
                tracing::warn!(%error, "Core 连接中断");
            }
        });
        (local, handle)
    }
    fn shutdown(&self) {
        self.closed.cancel();
    }
}

impl TuiHost for Client {
    fn config_home(&self) -> PathBuf {
        self.home.clone()
    }
    fn sandbox_support(&self) -> moc_shared::sandbox::SandboxSupport {
        self.ready.support.clone()
    }
    fn probe_browser(&self) -> moc_protocol::methods::BrowserProbeResult {
        self.ready.browser.clone()
    }
    fn personal_browser(
        &self,
        session: String,
        input: tokio::sync::mpsc::Receiver<serde_json::Value>,
        output: tokio::sync::mpsc::Sender<serde_json::Value>,
    ) -> bool {
        let client = self.clone();
        moc_shared::task::spawn(async move {
            let Ok(Ok(mut stream)) = timeout(TIMEOUT, client.open(Open::Personal)).await else {
                return;
            };
            if send(&mut stream, &session).await.is_err() {
                return;
            }
            let _ = client
                .closed
                .run_until_cancelled(super::personal_stream(stream, input, output))
                .await;
        });
        true
    }
    fn server(&self, _: moc_protocol::ServerOptions) -> CoreServerHandle {
        CoreServerHandle::new(Arc::new(self.clone()))
    }
}
