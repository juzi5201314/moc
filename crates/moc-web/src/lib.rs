//! `moc web`：把一个 core 进程的 JSON-RPC 服务桥到浏览器 WebSocket。
//!
//! 这里没有 daemon，也没有多路复用：`moc web` 自己就是一个 core 进程，和
//! `moc`（TUI）平级。多个浏览器标签共享同一个 core，同一会话的写互斥由 core
//! 内的提示锁负责；另一个 `moc` 进程同时打开同一会话时，由跨进程写租约裁决。
//!
//! 传输格式是 NDJSON（一行一个 JSON-RPC 报文），与 TUI 内嵌连接一致。前端由
//! pnpm 构建（`crates/moc-web/web`），产物经 `build.rs` 嵌入二进制，部署仍只需一个可执行文件。

mod api;
mod assets;
mod bridge;
mod browser;
mod browser_ws;
mod commands;
mod credentials;
mod fonts;
mod fsraw;
mod image_playground;
mod listener;
mod remote;
mod terminal;
mod updates;
mod uploads;
mod widget_host;

use std::net::Ipv4Addr;
use std::sync::Arc;

use anyhow::Context as _;
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
pub use credentials::local_token;
use listener::LocalListener;
pub use listener::{Rebind, WebListener};
use moc_i18n::t;
use moc_shared::host::CoreServerHandle;
use moc_web_host::WebHost;
use remote::gateway::{self, Entry};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// 未指定 `--port` 时优先尝试的端口。
pub const DEFAULT_PORT: u16 = 7432;

/// 生成随机凭据；传递给更新进程时使用固定长度的十六进制字符串。
pub fn generate_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `moc web` 的启动参数。
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct WebOptions {
    /// 优先监听端口；默认只绑定回环。`0` 表示由系统分配。
    pub port: u16,
    /// 端口被占用时是否退回系统分配的随机端口。
    /// 显式 `--port` 为 `false`：调用方指定了端口，换了就不算兑现。
    pub fallback: bool,
    /// 本机访问令牌。隧道请求不使用此凭据。
    pub token: String,
    /// 自动连接只适用于用户启用它的启动目录。
    pub cwd: std::path::PathBuf,
    /// 启动后用系统默认浏览器打开 WebUI。
    pub open_browser: bool,
    /// 后台运行日志文件路径；存在时启动横幅会提示日志保存位置。
    pub log_path: Option<std::path::PathBuf>,
}

/// 启动端持有实际监听套接字，客户地址由本机可信适配器提供。
pub async fn frontend_listener(
    home: &std::path::Path,
    options: &mut WebOptions,
) -> anyhow::Result<WebListener> {
    let direct = remote::Direct::prepare(home, &options.cwd);
    let (listener, _) = bind(direct.bind_ip(), options.port, options.fallback).await?;
    options.port = listener.local_addr()?.port();
    Ok(WebListener::new(listener)?)
}

pub fn announce(options: &WebOptions) {
    let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, options.port));
    let mut url = reqwest::Url::parse(&format!("http://{addr}/")).expect("回环地址");
    url.query_pairs_mut().append_pair("token", &options.token);
    let url = url.as_str();
    println!("{}", t!("web.err.started", url = url));
    if let Some(log_path) = &options.log_path {
        println!(
            "{}",
            t!("web.err.log_file", path = log_path.display().to_string())
        );
    }
    if options.open_browser
        && let Err(error) = browser::open(url)
    {
        tracing::warn!(%error, "自动打开浏览器失败");
    }
    println!("{}", t!("web.err.stop_hint"));
}

pub type Incoming = (tokio::io::DuplexStream, std::net::SocketAddr);
pub struct PrivateListener(
    pub tokio::sync::mpsc::Receiver<Incoming>,
    pub std::net::SocketAddr,
);
#[derive(Clone)]
struct Peer(std::net::SocketAddr);
impl axum::serve::Listener for PrivateListener {
    type Io = tokio::io::DuplexStream;
    type Addr = std::net::SocketAddr;
    async fn accept(&mut self) -> Incoming {
        match self.0.recv().await {
            Some(client) => client,
            None => std::future::pending().await,
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.1)
    }
}
impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, PrivateListener>>
    for Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, PrivateListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

pub async fn run_private(
    core: Arc<dyn WebHost>,
    options: WebOptions,
    service: Arc<dyn moc_shared::update::UpdateService>,
    shutdown: impl Future<Output = ()>,
    incoming: tokio::sync::mpsc::Receiver<Incoming>,
    changes: tokio::sync::mpsc::Sender<Rebind>,
) -> anyhow::Result<Option<u16>> {
    let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, options.port));
    let home = core.config_home();
    let mut direct = remote::Direct::prepare(&home, &options.cwd);
    // 启动端预绑定后，目录租约可能已由其他实例取得。以实际持有的租约为准。
    anyhow::ensure!(
        listener::request(&changes, direct.bind_ip().is_unspecified()).await,
        "无法应用 Web 监听范围"
    );
    direct.attach(changes);
    let remote = remote::Remote::bound(home, addr, options.cwd.clone(), direct);
    serve(
        core,
        options,
        service,
        shutdown,
        PrivateListener(incoming, addr),
        remote,
    )
    .await
}

async fn bind_standalone(
    home: std::path::PathBuf,
    options: &mut WebOptions,
) -> anyhow::Result<(LocalListener, remote::Remote)> {
    let mut direct = remote::Direct::prepare(&home, &options.cwd);
    let (listener, fell_back) = bind(direct.bind_ip(), options.port, options.fallback)
        .await
        .with_context(|| t!("web.err.bind_failed", port = options.port).into_owned())?;
    let bound = listener.local_addr()?;
    // 即使选择了局域网，本机链接和连接器也始终走回环。
    let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, bound.port()));
    if fell_back {
        println!(
            "{}",
            t!("web.err.port_fallback", port = options.port, addr = addr)
        );
    }
    tracing::info!(addr = %bound, "moc web 已启动");
    options.port = addr.port();
    // 选定监听地址时已取得目录锁，必须把同一个 Direct 交给服务。
    let (listener, changes) = LocalListener::new(listener)?;
    direct.attach(changes);
    let remote = remote::Remote::bound(home, addr, options.cwd.clone(), direct);
    Ok((listener, remote))
}

pub async fn run(
    core: Arc<dyn WebHost>,
    mut options: WebOptions,
    service: Arc<dyn moc_shared::update::UpdateService>,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<Option<u16>> {
    anyhow::ensure!(!options.token.is_empty(), "{}", t!("web.err.unauthorized"));
    let (listener, remote) = bind_standalone(core.config_home(), &mut options).await?;
    announce(&options);
    serve(core, options, service, shutdown, listener, remote).await
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, LocalListener>>
    for Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, LocalListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

async fn serve<L: axum::serve::Listener<Addr = std::net::SocketAddr>>(
    core: Arc<dyn WebHost>,
    options: WebOptions,
    service: Arc<dyn moc_shared::update::UpdateService>,
    shutdown: impl Future<Output = ()>,
    listener: L,
    remote: remote::Remote,
) -> anyhow::Result<Option<u16>>
where
    for<'a> Peer: axum::extract::connect_info::Connected<axum::serve::IncomingStream<'a, L>>,
{
    let server = core.server(bridge::options());
    let activity = Arc::new(tokio::sync::Notify::new());
    let restart = CancellationToken::new();
    let _remote_guard = remote.shutdown.clone().drop_guard();
    remote.resume().await;
    let terminals = terminal::Terminals::default();
    let state = AppState {
        core,
        server: server.clone(),
        updates: updates::Updates {
            service,
            restart: restart.clone(),
            writes: Arc::default(),
        },
        terminals: terminals.clone(),
        fonts: fonts::FontStore::default(),
        image_playground: image_playground::ImagePlaygroundService::default(),
        activity: Arc::clone(&activity),
    };
    let reclaim_task = spawn_idle_reclaim(activity);

    let serving = axum::serve(
        listener,
        routes(state, Arc::from(options.token), remote.clone())
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    if let Some(peer) = req
                        .extensions()
                        .get::<axum::extract::ConnectInfo<Peer>>()
                        .cloned()
                    {
                        req.extensions_mut()
                            .insert(axum::extract::ConnectInfo(peer.0.0));
                    }
                    next.run(req).await
                },
            ))
            .into_make_service_with_connect_info::<Peer>(),
    )
    .with_graceful_shutdown(restart.clone().cancelled_owned());
    // 先让重启请求收到响应。长时间占用的 HTTP 流不能阻止端口交接。
    let result = tokio::select! {
        biased;
        _ = shutdown => Ok(None),
        result = std::future::IntoFuture::into_future(serving) => result.map(|_| restart.is_cancelled().then_some(options.port)),
        _ = async { restart.cancelled().await; tokio::time::sleep(std::time::Duration::from_secs(2)).await; } => Ok(Some(options.port)),
    };
    remote.close().await;
    reclaim_task.abort();
    server.shutdown();
    terminals.shutdown();
    Ok(result?)
}

/// 空闲时归还 ELF 只读文件页（`.text`/`.rodata`，含内嵌前端归档与未用词表），
/// 避免 WebUI 启动或加载静态资源后文件页永久滞留 Linux `VmRSS`。
fn spawn_idle_reclaim(activity: Arc<tokio::sync::Notify>) -> tokio::task::JoinHandle<()> {
    moc_shared::task::spawn(async move {
        let mut reclaim = moc_shared::memory::IdleReclaim::new(std::time::Instant::now());
        loop {
            if let Some(deadline) = reclaim.deadline() {
                let target = tokio::time::Instant::from_std(deadline);
                tokio::select! {
                    _ = tokio::time::sleep_until(target) => {
                        reclaim.reclaim(std::time::Instant::now());
                    }
                    _ = activity.notified() => {
                        reclaim.activity(std::time::Instant::now());
                    }
                }
            } else {
                activity.notified().await;
                reclaim.activity(std::time::Instant::now());
            }
        }
    })
}

#[cfg(test)]
async fn listen(port: u16, fallback: bool) -> std::io::Result<(TcpListener, bool)> {
    bind(Ipv4Addr::LOCALHOST, port, fallback).await
}

/// 只在允许回退时改用系统分配的端口，不改变用户选定的监听范围。
async fn bind(ip: Ipv4Addr, port: u16, fallback: bool) -> std::io::Result<(TcpListener, bool)> {
    match TcpListener::bind((ip, port)).await {
        Err(error) if fallback && error.kind() == std::io::ErrorKind::AddrInUse => {
            let listener = TcpListener::bind((ip, 0)).await?;
            Ok((listener, true))
        }
        result => result.map(|listener| (listener, false)),
    }
}

#[derive(Clone)]
struct AppState {
    /// 进程内端点（`api` 模块）直读 core 数据：procstats、沙盒能力、特性开关。
    pub(crate) core: Arc<dyn WebHost>,
    server: CoreServerHandle,
    /// 终端分页的进程内 PTY 表；条目经 DELETE 显式杀进程，进程退出时
    /// master fd 关闭、shell 收 SIGHUP 结束。
    terminals: terminal::Terminals,
    /// 用户上传字体目录的写锁。
    fonts: fonts::FontStore,
    /// Image Playground 并发与取消协调器。
    pub(crate) image_playground: image_playground::ImagePlaygroundService,
    updates: updates::Updates,
    /// 收到非监控轮询请求时唤醒空闲页回收计时器。
    activity: Arc<tokio::sync::Notify>,
}

/// 入口由服务端决定，远端页面不读取本机登录令牌。
fn remote_page(direct: bool) -> bytes::Bytes {
    fn marked(marker: &str) -> bytes::Bytes {
        let html = assets::index().body();
        let html = std::str::from_utf8(&html).expect("入口页使用 UTF-8");
        bytes::Bytes::from(html.replacen("<head>", marker, 1))
    }
    static TUNNEL: std::sync::LazyLock<bytes::Bytes> =
        std::sync::LazyLock::new(|| marked(r#"<head><meta name="moc-remote">"#));
    static DIRECT: std::sync::LazyLock<bytes::Bytes> =
        std::sync::LazyLock::new(|| marked(r#"<head><meta name="moc-remote" content="direct">"#));
    if direct {
        DIRECT.clone()
    } else {
        TUNNEL.clone()
    }
}

/// 业务路由在读取请求体或升级 WebSocket 前统一鉴权。
fn business_routes() -> Router<AppState> {
    Router::new()
        .route("/ws", get(ws_handler))
        .route("/updates/ws", get(updates::subscribe))
        .route("/updates/notes", get(updates::notes))
        .route("/updates", post(updates::act))
        .route("/features.json", get(api::features))
        .route("/doctor.json", get(api::doctor))
        .route("/reports.json", get(api::reports))
        .route("/procstats.json", get(api::procstats))
        .route("/swarm/screenshot", get(api::swarm_screenshot))
        .route(
            "/fs/raw",
            get(fsraw::read)
                .put(fsraw::write)
                // 上传单独放宽 body 上限；超限在 handler 流式计数里拦截。
                .route_layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/uploads",
            get(uploads::lookup)
                .put(uploads::store)
                .route_layer(DefaultBodyLimit::max(uploads::UPLOAD_MAX_BYTES as usize)),
        )
        .route(
            "/fonts",
            get(fonts::list)
                .put(fonts::upload)
                .route_layer(DefaultBodyLimit::max(fonts::FONT_UPLOAD_MAX_BYTES as usize)),
        )
        .route("/fonts/{id}", delete(fonts::remove))
        .route("/pty", post(terminal::create))
        .route("/pty/list", get(terminal::list))
        .route("/pty/{id}", delete(terminal::remove))
        .route("/pty/{id}/ws", get(terminal::attach))
        .route("/browser/{session_id}/ws", get(browser_ws::attach))
        .route("/browser/{session_id}/personal", get(browser_ws::personal))
        .route(
            "/browser/{session_id}/downloads/{download_id}",
            get(browser_ws::download_file),
        )
        .merge(image_playground::router())
}

fn routes(state: AppState, token: Arc<str>, remote: remote::Remote) -> Router {
    let app = business_routes().merge(remote::management(remote.clone()));
    let metadata = Router::new()
        .route("/commands.json", get(commands_handler))
        .route("/fonts/file/{id}", get(fonts::serve_file));
    let app = gateway::protect(app, metadata)
        .fallback(get(static_handler))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            track_activity,
        ))
        .with_state(state);
    web_pages(app, token, remote)
}

fn web_pages(app: Router, token: Arc<str>, remote: remote::Remote) -> Router {
    let app = app.layer(axum::middleware::from_fn(security_headers));

    // `/widget-host` 使用自身专属响应头，不套主页面 `security_headers`（避免被 `frame-src 'self'` / `X-Frame-Options: DENY` 覆写）。
    Router::new()
        .route("/widget-host", get(widget_host::handler))
        .merge(app)
        .layer(axum::middleware::from_fn_with_state(
            (remote, token),
            gateway::ingress,
        ))
}

/// 记录非监控轮询请求，避免 1Hz `/procstats.json` 轮询阻止 `IdleReclaim` 触发。
async fn track_activity(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let _guard =
        if request.method() != axum::http::Method::GET && request.uri().path() != "/updates" {
            let Ok(guard) = state.updates.writes.try_read() else {
                return StatusCode::CONFLICT.into_response();
            };
            if state.updates.restart.is_cancelled() {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            Some(guard)
        } else {
            None
        };
    if request.uri().path() != "/procstats.json" {
        state.activity.notify_one();
    }
    next.run(request).await
}

/// 页面只加载自身资源；连接层显式放行回环 WebSocket（`'self'` 不覆盖 `ws://` 直连）。
/// IPv6 回环 `[::1]` 不写入主机源：CSP 主机名只允许字母、数字与连字符，写进去会被浏览器整条忽略并在控制台报错。
/// `frame-src 'self'` 仅允许内嵌同源 `/widget-host` 沙盒宿主页；`frame-ancestors 'none'` 禁止被外站嵌套。
const CSP_BASE: &str = concat!(
    "default-src 'self'",
    "; script-src 'self'",
    "; style-src 'self' 'unsafe-inline'",
    "; img-src 'self' data: blob: https: http:",
    "; font-src 'self' data:",
    "; object-src 'none'",
    "; frame-src 'self'",
    "; base-uri 'self'",
    "; form-action 'self'",
    "; frame-ancestors 'none'",
    "; connect-src 'self'",
);

const PERMISSIONS_POLICY: header::HeaderName =
    header::HeaderName::from_static("permissions-policy");
const NO_DEVICES: &str = "camera=(), microphone=(), geolocation=()";

/// 页面、静态资源、JSON 与错误页共用的安全头。
const SECURITY_HEADERS: [(header::HeaderName, &str); 3] = [
    // `frame-ancestors` 的旧式兼容头；现代浏览器以 CSP 为准。
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    // 页面会打开图片等外部链接；Referer 只泄本机源，不带任何路径信息。
    (header::REFERRER_POLICY, "same-origin"),
];

fn apply_security_headers(headers: &mut HeaderMap) {
    static LOCAL_CSP: std::sync::LazyLock<HeaderValue> = std::sync::LazyLock::new(|| {
        HeaderValue::from_str(&format!(
            "{CSP_BASE} ws://127.0.0.1:* ws://localhost:* wss://127.0.0.1:* wss://localhost:*"
        ))
        .expect("本机安全策略是固定值")
    });
    headers.insert(header::CONTENT_SECURITY_POLICY, LOCAL_CSP.clone());
    headers
        .entry(PERMISSIONS_POLICY)
        .or_insert(HeaderValue::from_static(NO_DEVICES));
    for (name, value) in SECURITY_HEADERS {
        headers.insert(name, HeaderValue::from_static(value));
    }
}

/// 挂在整棵路由树上的中间件；/ws 的拒绝响应、404 与 /commands.json 同样带头。
async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let mut response = next.run(request).await;
    apply_security_headers(response.headers_mut());
    response
}

/// 本机入口可直接读取内置命令元数据；隧道入口要求设备授权。
async fn commands_handler() -> Response {
    let body = serde_json::to_vec(&commands::command_metas()).expect("命令元数据可序列化");
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

/// 静态资源：精确命中嵌入表；`/assets/` 下的文件名带内容哈希，可永久缓存。
/// `/assets/` 下未命中回 404（旧版本的过期 chunk 不能拿到 HTML）；
/// 其余未命中回 `index.html`（SPA 回退），且不缓存，保证升级后拿到新入口。
async fn static_handler(
    axum::Extension(entry): axum::Extension<Entry>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let asset = match assets::lookup(uri.path()) {
        Some(asset) => asset,
        None if uri.path().starts_with("/assets/") => {
            return (
                StatusCode::NOT_FOUND,
                [(header::CACHE_CONTROL, "no-cache")],
                t!("web.err.not_found").into_owned(),
            )
                .into_response();
        }
        None => assets::index(),
    };
    let workbench = asset.path() == "/index.html";
    let mut response = if workbench && !matches!(entry, Entry::Local(_)) {
        (
            [(header::CACHE_CONTROL, "no-store")],
            axum::response::Html(remote_page(matches!(entry, Entry::Direct { .. }))),
        )
            .into_response()
    } else {
        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok());
        render(
            asset,
            cache_control(asset.path()),
            accepts_brotli(&headers),
            if_none_match,
        )
    };
    // 仅工作台入口可请求同源麦克风权限，浏览器仍需用户授权。
    if workbench {
        response.headers_mut().insert(
            PERMISSIONS_POLICY,
            HeaderValue::from_static("camera=(), microphone=(self), geolocation=()"),
        );
    }
    response
}

fn cache_control(path: &str) -> &'static str {
    if path == "/index.html" {
        // 首次打开的本机地址可能包含启动令牌。
        "no-store"
    } else if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if if_none_match.trim() == "*" {
        return true;
    }
    if_none_match.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        let normalized = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        normalized == etag
    })
}

/// 压缩响应直接引用构建期的独立 Brotli 帧；普通响应只解压当前文件。
/// `no-cache` 入口资源附带 `ETag`，命中 `If-None-Match` 直接回 304 避免重复解压传输。
/// `Vary` 让中间缓存按编码分开存。
fn render(
    asset: &'static assets::Asset,
    cache: &'static str,
    accept_br: bool,
    if_none_match: Option<&str>,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if cache == "no-cache" {
        let etag = format!("\"{:016x}\"", asset.etag());
        if let Ok(value) = HeaderValue::from_str(&etag) {
            headers.insert(header::ETAG, value);
        }
        if if_none_match.is_some_and(|raw| etag_matches(raw, &etag)) {
            return (StatusCode::NOT_MODIFIED, headers).into_response();
        }
    }
    let encoded = if accept_br { asset.encoded() } else { None };
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(asset.mime()));
    // `/widget-host` 运行在无 allow-same-origin 的沙盒 iframe（Origin: null）中，
    // 浏览器对 @font-face 强制走 CORS 校验；仅对公开字体资源放行跨源读取。
    if asset.mime().starts_with("font/") {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    if encoded.is_some() {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    let body = match encoded {
        Some(bytes) => axum::body::Body::from(bytes),
        None => match asset.body() {
            std::borrow::Cow::Borrowed(bytes) => axum::body::Body::from(bytes),
            std::borrow::Cow::Owned(bytes) => axum::body::Body::from(bytes),
        },
    };
    (headers, body).into_response()
}

/// `Accept-Encoding` 是可重复头，`br;q=0` 表示明确拒绝。
fn accepts_brotli(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| {
            let mut parts = token.split(';');
            let name = parts.next().unwrap_or_default().trim();
            let weight = parts.find_map(|part| {
                part.trim()
                    .strip_prefix("q=")
                    .and_then(|weight| weight.parse::<f32>().ok())
            });
            name.eq_ignore_ascii_case("br") && weight != Some(0.0)
        })
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    axum::Extension(cancel): axum::Extension<CancellationToken>,
) -> Response {
    ws.on_upgrade(move |socket| bridge::serve(socket, state.server, cancel))
}

/// 定长比较，避免按字节提前返回泄露令牌前缀。
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in left.iter().zip(right) {
        diff |= left ^ right;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_remote_pages_carry_the_device_login_marker() {
        let marker = r#"<meta name="moc-remote">"#;
        assert!(
            std::str::from_utf8(&remote_page(false))
                .unwrap()
                .contains(marker)
        );
        assert!(
            !std::str::from_utf8(&assets::index().body())
                .unwrap()
                .contains(marker)
        );
    }
    fn accept_encoding(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, value.parse().unwrap());
        headers
    }

    #[test]
    fn brotli_is_sent_only_when_the_client_accepts_it() {
        assert!(!accepts_brotli(&HeaderMap::new()));
        assert!(!accepts_brotli(&accept_encoding("gzip, zstd")));
        assert!(accepts_brotli(&accept_encoding("gzip, br")));
        assert!(accepts_brotli(&accept_encoding("BR;q=1")));
        assert!(!accepts_brotli(&accept_encoding("br;q=0")));
    }

    #[tokio::test]
    async fn only_workbench_pages_allow_microphone_access() {
        let allowed = "camera=(), microphone=(self), geolocation=()";
        for (path, expected) in [
            ("/", allowed),
            ("/session/example", allowed),
            ("/assets/missing.js", NO_DEVICES),
        ] {
            let mut response = static_handler(
                axum::Extension(Entry::Local(Arc::from("test"))),
                Uri::from_static(path),
                HeaderMap::new(),
            )
            .await;
            apply_security_headers(response.headers_mut());
            assert_eq!(response.headers()[PERMISSIONS_POLICY], expected, "{path}");
        }
    }

    #[test]
    fn security_headers_close_framing_and_sniffing() {
        let mut headers = HeaderMap::new();
        apply_security_headers(&mut headers);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-ancestors 'none'",
            "frame-src 'self'",
            "object-src 'none'",
        ] {
            assert!(csp.contains(directive), "CSP 缺少 {directive}");
        }
    }

    #[tokio::test]
    async fn widget_host_sets_isolated_framing_headers_without_script_csp() {
        let response = widget_host::handler().await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
        assert_eq!(headers[PERMISSIONS_POLICY], NO_DEVICES);
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "frame-ancestors 'self'"
        );
    }

    #[test]
    fn embedded_font_assets_allow_cors_for_sandboxed_widgets() {
        let font = assets::all()
            .iter()
            .find(|asset| asset.mime().starts_with("font/"))
            .expect("前端构建产物包含内嵌字体");
        let response = render(font, cache_control(font.path()), false, None);
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let index = assets::index();
        let initial = render(index, "no-cache", true, None);
        let etag = initial.headers()[header::ETAG].to_str().unwrap().to_owned();
        let cached = render(index, "no-cache", true, Some(&etag));
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn occupied_port_falls_back_to_an_ephemeral_one_only_when_allowed() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = occupied.local_addr().unwrap().port();

        let (listener, fell_back) = listen(port, true).await.unwrap();
        assert!(fell_back);
        assert_ne!(listener.local_addr().unwrap().port(), port);

        let error = listen(port, false).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    }
}
