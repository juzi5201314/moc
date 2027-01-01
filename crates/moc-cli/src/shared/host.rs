use super::*;
use moc_core::Core;
use moc_shared::{
    environment::{Environment, run},
    host::TuiHost,
};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const GRACE: Duration = Duration::from_secs(30);

struct Frontend {
    core: Arc<Core>,
    stop: CancellationToken,
    #[cfg(feature = "web")]
    web: Option<mpsc::Sender<moc_web::Incoming>>,
    #[cfg(feature = "web")]
    restart: tokio::sync::watch::Sender<Option<crate::update::Staged>>,
    #[cfg(feature = "web")]
    listen: parking_lot::Mutex<Option<mpsc::Receiver<moc_web::Rebind>>>,
}

impl Frontend {
    async fn relay(&self, mut stream: platform::Stream, kind: Open) -> anyhow::Result<()> {
        ensure!(!self.stop.is_cancelled(), "登记已失效");
        let (mut bridge, end) = tokio::io::duplex(256 * 1024);
        let connection = match kind {
            Open::Rpc => Some(self.core.server(Default::default()).spawn(end)),
            Open::Personal => {
                stream.write_u8(1).await?;
                let session: String = timeout(TIMEOUT, recv(&mut stream)).await??;
                let (tx, input) = tokio::sync::mpsc::channel(4);
                let (output, rx) = tokio::sync::mpsc::channel(4);
                ensure!(
                    self.core.personal_browser(session, input, output),
                    "本机标签页控制不可用"
                );
                return self
                    .stop
                    .run_until_cancelled(super::personal_stream(stream, rx, tx))
                    .await
                    .unwrap_or(Ok(()));
            }
            #[cfg(feature = "web")]
            Open::Restart => {
                let mut rx = self.restart.subscribe();
                stream.write_u8(1).await?;
                let staged = tokio::select! {
                    _ = self.stop.cancelled() => return Ok(()),
                    result = rx.wait_for(|stage| stage.is_some()) => result?.clone(),
                };
                return send(&mut stream, &staged).await;
            }
            #[cfg(feature = "web")]
            Open::Listen => {
                let mut changes = self.listen.lock().take().context("监听控制流已连接")?;
                stream.write_u8(1).await?;
                loop {
                    // Web 退出时仍需等重启流交接完更新，不能先关闭监听控制流。
                    tokio::select! {
                        _ = self.stop.cancelled() => return Ok(()),
                        Some((lan, reply)) = changes.recv() => {
                            stream.write_u8(u8::from(lan)).await?;
                            let ok = timeout(TIMEOUT, stream.read_u8()).await?? == 1;
                            let _ = reply.send(ok);
                        }
                    }
                }
            }
            #[cfg(feature = "web")]
            Open::Http(peer) => {
                self.web
                    .as_ref()
                    .context("非 Web 登记")?
                    .send((end, peer))
                    .await
                    .map_err(|_| anyhow::anyhow!("Web 已退出"))?;
                None
            }
        };
        stream.write_u8(1).await?;
        tokio::select! {
            _ = self.stop.cancelled() => (),
            _ = tokio::io::copy_bidirectional(&mut bridge, &mut stream) => (),
        }
        if let Some(connection) = connection {
            connection.close();
        }
        Ok(())
    }
}

struct Ticket {
    owner: Arc<Frontend>,
    kind: Open,
    expires: Instant,
}
struct Host {
    identity: Identity,
    instance: String,
    core: Arc<Core>,
    tickets: parking_lot::Mutex<HashMap<String, Ticket>>,
    state: parking_lot::Mutex<Lifetime>,
    changed: tokio::sync::Notify,
}

struct Lifetime {
    count: usize,
    deadline: Option<Instant>,
    closing: bool,
    generation: u64,
}
impl Lifetime {
    fn register(&mut self) -> anyhow::Result<u64> {
        ensure!(!self.closing, "Core 正在收尾");
        self.count += 1;
        self.generation += 1;
        self.deadline = None;
        Ok(self.generation)
    }
    fn disconnect(&mut self) {
        self.count -= 1;
        if self.count == 0 && self.deadline.is_none() {
            self.deadline = Some(Instant::now() + GRACE);
        }
    }
    fn expire(&mut self, now: Instant) -> bool {
        if !self.closing && self.deadline.is_some_and(|d| now >= d) {
            self.closing = true;
            return true;
        }
        false
    }
}

struct Guard<'a>(&'a Host, Arc<Frontend>);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.1.core.revoke_frontend();
        self.1.stop.cancel();
        self.0
            .tickets
            .lock()
            .retain(|_, t| !Arc::ptr_eq(&self.1, &t.owner));
        let mut state = self.0.state.lock();
        state.disconnect();
        if state.count == 0 {
            self.0.core.set_absent(true);
        }
        #[cfg(feature = "web")]
        if state.count == 0 && self.1.restart.borrow().is_some() {
            state.deadline = Some(Instant::now());
        }
        self.0.changed.notify_one();
    }
}

impl Host {
    async fn handle(&self, mut stream: platform::Stream) -> anyhow::Result<()> {
        match timeout(TIMEOUT, recv::<Hello>(&mut stream)).await?? {
            Hello::Register(identity) if identity == self.identity => (),
            Hello::Register(_) => {
                return send(
                    &mut stream,
                    &Err::<String, _>("Core 构建或身份不兼容，请先关闭旧实例"),
                )
                .await;
            }
            Hello::Stream { instance, ticket } => {
                ensure!(instance == self.instance, "实例已更换");
                let ticket = self.tickets.lock().remove(&ticket).context("无效票据")?;
                ensure!(ticket.expires > Instant::now(), "过期票据");
                return ticket.owner.relay(stream, ticket.kind).await;
            }
        }
        send(&mut stream, &Ok::<_, String>(&self.instance)).await?;
        let request = timeout(TIMEOUT, recv::<Registration>(&mut stream)).await??;
        ensure!(request.instance == self.instance, "实例已更换");
        let kind = "tui";
        #[cfg(feature = "web")]
        let kind = if request.web.is_some() { "webui" } else { kind };
        let id = {
            let mut state = self.state.lock();
            state.generation += 1;
            state.generation
        };
        let env = Environment::new(
            id,
            request.cwd.canonicalize()?,
            request
                .vars
                .into_iter()
                .map(|(k, v)| (decode(k), decode(v)))
                .collect(),
        );
        let core = self.core.clone();
        let snapshot = env.clone();
        let core = match tokio::task::spawn_blocking(move || core.register_frontend(snapshot, kind))
            .await?
        {
            Ok(core) => core,
            Err(error) => return send(&mut stream, &Err::<Ready, _>(error.to_string())).await,
        };
        let stop = CancellationToken::new();
        #[cfg(feature = "web")]
        let (http, incoming) = mpsc::channel(64);
        #[cfg(feature = "web")]
        let (changes, listen) = mpsc::channel(1);
        let frontend = Arc::new(Frontend {
            core: core.clone(),
            stop: stop.clone(),
            #[cfg(feature = "web")]
            web: request.web.as_ref().map(|_| http),
            #[cfg(feature = "web")]
            restart: tokio::sync::watch::channel(None).0,
            #[cfg(feature = "web")]
            listen: parking_lot::Mutex::new(request.web.as_ref().map(|_| listen)),
        });
        let ready = Ready {
            support: core.sandbox_support(),
            browser: core.probe_browser(),
            language: core.language(),
        };
        {
            let mut state = self.state.lock();
            state.register()?;
            self.core.set_absent(false);
        }
        let _guard = Guard(self, frontend.clone());
        self.changed.notify_one();
        send(&mut stream, &Ok::<_, String>(ready)).await?;
        #[cfg(feature = "web")]
        if let Some(options) = request.web {
            let updates = Arc::new(crate::update::Service::start(
                core.config_home(),
                std::env::current_exe()?,
            ));
            let restart = frontend.restart.clone();
            tokio::spawn(run(Some(env), async move {
                let outcome = moc_web::run_private(
                    core,
                    options,
                    updates.clone(),
                    stop.cancelled(),
                    incoming,
                    changes,
                )
                .await;
                if let Ok(Some(_)) = outcome
                    && let Some(staged) = updates.staged.lock().take()
                {
                    restart.send_replace(Some(staged));
                } else {
                    stop.cancel();
                }
            }));
        }
        loop {
            let open = tokio::select! {
                _ = frontend.stop.cancelled() => return Ok(()),
                result = recv::<Open>(&mut stream) => result?,
            };
            ensure!(
                matches!(open, Open::Rpc) == (kind == "tui"),
                "业务流类型不匹配"
            );
            let ticket = Uuid::new_v4().to_string();
            {
                let mut tickets = self.tickets.lock();
                tickets.retain(|_, t| t.expires > Instant::now());
                tickets.insert(
                    ticket.clone(),
                    Ticket {
                        owner: frontend.clone(),
                        kind: open,
                        expires: Instant::now() + TIMEOUT,
                    },
                );
            }
            send(&mut stream, &ticket).await?;
        }
    }
}

pub(super) async fn serve(
    identity: Identity,
    mut listener: platform::Listener,
    config: CoreConfig,
) -> anyhow::Result<()> {
    let instance = Uuid::new_v4().to_string();
    let ready = identity.endpoint()?.with_extension("ready");
    std::fs::write(&ready, instance.as_bytes())?;
    let bootstrap = Environment::new(0, config.cwd.clone(), std::env::vars_os().collect());
    let core = run(Some(bootstrap), crate::repl::start_core(config)).await?;
    let host = Arc::new(Host {
        identity,
        instance,
        core,
        tickets: Default::default(),
        changed: Default::default(),
        state: parking_lot::Mutex::new(Lifetime {
            count: 0,
            deadline: Some(Instant::now() + TIMEOUT),
            closing: false,
            generation: 0,
        }),
    });
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let deadline = host.state.lock().deadline;
        tokio::select! {
            _ = host.changed.notified() => (),
            _ = async { if let Some(time) = deadline { tokio::time::sleep_until(time).await } else { std::future::pending().await } } => {
                if host.state.lock().expire(Instant::now()) { break; }
            },
            Some(_) = tasks.join_next() => (),
            client = platform::accept(&mut listener) => {
                let stream = client?;
                let host = host.clone();
                tasks.spawn(async move { let _ = host.handle(stream).await; });
            }
        }
    }
    drop(listener);
    tasks.shutdown().await;
    host.core.shutdown().await;
    let _ = std::fs::remove_file(ready);
    Ok(())
}

#[cfg(all(test, target_os = "linux", feature = "web"))]
async fn web_listener_switch(config: &CoreConfig) -> anyhow::Result<()> {
    moc_llm::ensure_tls_provider();
    let mut options = moc_web::WebOptions {
        port: 0,
        fallback: false,
        token: moc_web::generate_token(),
        cwd: config.cwd.clone(),
        open_browser: false,
        log_path: None,
    };
    let listener = moc_web::frontend_listener(&config.home, &mut options).await?;
    let frontend = Client::start(config, Some(options.clone())).await?;
    let stop = CancellationToken::new();
    let task = tokio::spawn(frontend.web(listener, stop.clone().cancelled_owned()));
    let client = reqwest::Client::builder().no_proxy().build()?;
    let origin = format!("http://127.0.0.1:{}", options.port);
    let manage = async |action: &str| -> anyhow::Result<()> {
        let response = client
            .post(format!("{origin}/remote?token={}", options.token))
            .header("origin", &origin)
            .header("content-type", "application/json")
            .body(action.to_owned())
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        Ok(())
    };
    let probe =
        || tokio::net::TcpStream::connect((std::net::Ipv4Addr::new(127, 0, 0, 2), options.port));
    manage(r#"{"action":"direct_enable","enabled":true}"#).await?;
    assert!(probe().await.is_err());
    manage(r#"{"action":"direct_lan","lan":true}"#).await?;
    assert!(probe().await.is_ok());
    manage(r#"{"action":"direct_lan","lan":false}"#).await?;
    assert!(probe().await.is_err());
    stop.cancel();
    task.await??;
    Ok(())
}

#[cfg(all(test, unix, feature = "web"))]
#[tokio::test]
async fn two_launchers_and_replayed_ticket() -> anyhow::Result<()> {
    use moc_protocol::{ClientBuilder, ClientInfo, SessionList, SessionListParams};
    let tmp = tempfile::tempdir()?;
    let config = CoreConfig {
        home: tmp.path().to_owned(),
        cwd: tmp.path().to_owned(),
        user_home: Some(tmp.path().to_owned()),
        ..Default::default()
    };
    let identity = Identity::new(&config);
    let endpoint = identity.endpoint()?;
    let mut listener = platform::listen(&endpoint)?;
    let instance = Uuid::new_v4().to_string();
    std::fs::write(endpoint.with_extension("ready"), &instance)?;
    let core = Core::new_with_sandbox_support(
        config.clone(),
        moc_shared::sandbox::SandboxSupport::full_only(),
    )?;
    let host = Arc::new(Host {
        identity,
        instance,
        core,
        tickets: Default::default(),
        changed: Default::default(),
        state: parking_lot::Mutex::new(Lifetime {
            count: 0,
            deadline: None,
            closing: false,
            generation: 0,
        }),
    });
    let owner = host.clone();
    let server = tokio::spawn(async move {
        while let Ok(stream) = platform::accept(&mut listener).await {
            let host = owner.clone();
            tokio::spawn(async move {
                let _ = host.handle(stream).await;
            });
        }
    });
    let mut other = config.clone();
    other.cwd.push("other");
    std::fs::create_dir_all(&other.cwd)?;
    let (first, second) =
        tokio::try_join!(Client::start(&config, None), Client::start(&other, None))?;
    assert_eq!(host.state.lock().count, 2);
    let handle = second.server(Default::default());
    let (side, connection) = handle.connect(65536);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "test".into(),
        version: "1".into(),
        frontend: "webui".into(),
    })
    .connect(side)
    .await?;
    drop(first);
    timeout(Duration::from_secs(3), async {
        while host.state.lock().count != 1 {
            host.changed.notified().await;
        }
    })
    .await?;
    client.call::<SessionList>(SessionListParams {}).await?;
    #[cfg(target_os = "linux")]
    timeout(TIMEOUT, web_listener_switch(&config)).await??;
    let mut stream = platform::connect(&endpoint).await?;
    send(
        &mut stream,
        &Hello::Stream {
            instance: host.instance.clone(),
            ticket: "expired".into(),
        },
    )
    .await?;
    assert!(stream.read_u8().await.is_err());
    connection.close();
    handle.shutdown();
    server.abort();
    host.core.shutdown().await;
    std::fs::remove_file(endpoint.with_extension("ready"))?;
    std::fs::remove_file(endpoint)?;
    Ok(())
}

#[test]
fn registration_wins_before_expiry_but_never_after_closing() {
    let mut state = Lifetime {
        count: 0,
        deadline: None,
        closing: false,
        generation: 0,
    };
    state.register().unwrap();
    state.register().unwrap();
    state.disconnect();
    assert!(state.deadline.is_none());
    state.disconnect();
    let deadline = state.deadline.unwrap();
    assert!(!state.expire(deadline - Duration::from_secs(1)));
    state.register().unwrap();
    assert!(!state.expire(deadline));
    state.disconnect();
    assert!(state.expire(state.deadline.unwrap()));
    assert!(state.register().is_err());
    assert!(!state.expire(deadline));
}
