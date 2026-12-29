//! 同一条网络策略同时生成 HTTP 客户端、子进程环境和 Chromium 启动参数。
//! 不改进程环境；运行中的请求和子进程保留启动时的策略。

#![forbid(unsafe_code)]

mod public_ip;
mod system;

use std::fmt;
use std::hash::{Hash, Hasher};
use std::process::Command;
use std::sync::{Arc, LazyLock, OnceLock, RwLock};

use moc_workspace_hack as _; // 只统一工作区依赖特性。
use reqwest::{Client, ClientBuilder, NoProxy, Proxy, Url};

pub use public_ip::is_public_ip;

const LOOPBACK: &str = "localhost,127.0.0.1,127.0.0.0/8,::1";

#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Endpoints {
    http: Option<String>,
    https: Option<String>,
    all: Option<String>,
    bypass: String,
    // 未设置静态代理时 Chromium 仍可使用操作系统的 PAC 等原生配置。
    system: bool,
}

/// 系统代理按需探测。同一份快照由全部继承组件共享，更新时保留在途请求的快照。
static SYSTEM: LazyLock<RwLock<Route>> =
    LazyLock::new(|| RwLock::new(Route(Arc::new(Source::System(OnceLock::new())))));

#[derive(Clone)]
pub struct Route(Arc<Source>);

enum Source {
    System(OnceLock<Endpoints>),
    Configured(Endpoints),
}

impl Default for Route {
    fn default() -> Self {
        SYSTEM.read().unwrap().clone()
    }
}

// 浏览器用路由作启动缓存键；首次探测不能改变相等关系或哈希值。
impl PartialEq for Route {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || matches!((&*self.0, &*other.0),
            (Source::Configured(a), Source::Configured(b)) if a == b)
    }
}

impl Eq for Route {}

impl Hash for Route {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &*self.0 {
            Source::System(_) => Arc::as_ptr(&self.0).hash(state),
            Source::Configured(proxy) => proxy.hash(state),
        }
    }
}

// 系统环境可能含代理凭据，不能随客户端或浏览器启动指纹输出。
impl fmt::Debug for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Route").finish_non_exhaustive()
    }
}

impl Route {
    fn endpoints(&self) -> &Endpoints {
        match &*self.0 {
            Source::System(snapshot) => snapshot.get_or_init(system::detect),
            Source::Configured(proxy) => proxy,
        }
    }

    /// 在保存网络设置的阻塞线程重查已使用的系统代理；不持锁等待桌面服务。
    pub fn refresh_system() {
        let current = Self::default();
        if let Source::System(snapshot) = &*current.0
            && let Some(previous) = snapshot.get()
        {
            let next = system::detect();
            if &next != previous {
                *SYSTEM.write().unwrap() = Self(Arc::new(Source::System(OnceLock::from(next))));
            }
        }
    }

    pub fn direct() -> Self {
        Self(Arc::new(Source::Configured(Endpoints::default())))
    }

    /// 固定代理不接受内嵌用户信息，以免设置回执、子进程参数等暴露凭据。
    pub fn parse(value: &str, bypass: &str) -> Option<Self> {
        match value.trim() {
            "direct" => Some(Self::direct()),
            "system" if bypass.is_empty() => Some(Self::default()),
            "system" => {
                let mut proxy = Self::default().endpoints().clone();
                append_bypass(&mut proxy.bypass, bypass);
                Some(Self(Arc::new(Source::Configured(proxy))))
            }
            raw => Self::fixed(raw, system::bypass(), bypass),
        }
    }

    fn fixed(raw: &str, mut bypass: String, extra: &str) -> Option<Self> {
        let address = endpoint(raw, false)?;
        append_bypass(&mut bypass, extra);
        Some(Self(Arc::new(Source::Configured(Endpoints {
            http: Some(address.clone()),
            https: Some(address.clone()),
            all: Some(address),
            bypass,
            system: false,
        }))))
    }

    pub fn client_builder(&self) -> ClientBuilder {
        // 先清掉 reqwest 的自动代理，保证直连和分协议设置不会被宿主变量覆盖。
        let mut builder = Client::builder().no_proxy();
        let proxy = self.endpoints();
        if proxy.bypass == "*" {
            return builder;
        }
        let no_proxy = NoProxy::from_string(&proxy.bypass);
        if let Some(url) = &proxy.http {
            builder = builder.proxy(
                Proxy::http(url)
                    .expect("已校验代理地址")
                    .no_proxy(no_proxy.clone()),
            );
        }
        if let Some(url) = &proxy.https {
            builder = builder.proxy(
                Proxy::https(url)
                    .expect("已校验代理地址")
                    .no_proxy(no_proxy),
            );
        }
        builder
    }

    /// 同时处理大小写；未选中的协议必须移除旧变量，不能让 ALL_PROXY 抢回直连流量。
    pub fn env(&self) -> impl Iterator<Item = (&'static str, Option<&str>)> {
        let p = self.endpoints();
        [
            (["HTTP_PROXY", "http_proxy"], p.http.as_deref()),
            (["HTTPS_PROXY", "https_proxy"], p.https.as_deref()),
            (["ALL_PROXY", "all_proxy"], p.all.as_deref()),
            (
                ["NO_PROXY", "no_proxy"],
                (!p.bypass.is_empty()).then_some(p.bypass.as_str()),
            ),
        ]
        .into_iter()
        .flat_map(|(names, value)| names.into_iter().map(move |name| (name, value)))
    }

    pub fn apply(&self, command: &mut Command) {
        for (name, value) in self.env() {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
    }

    pub fn chromium_args(&self, args: &mut Vec<String>) {
        let p = self.endpoints();
        if p.bypass == "*" {
            args.push("--no-proxy-server".into());
            return;
        }
        let server = match (&p.http, &p.https) {
            (None, None) if p.system => return,
            (None, None) => {
                args.push("--no-proxy-server".into());
                return;
            }
            (Some(http), Some(https)) if http == https => chrome_url(http),
            (http, https) => [("http", http), ("https", https)]
                .into_iter()
                .filter_map(|(scheme, url)| Some(format!("{scheme}={}", chrome_url(url.as_ref()?))))
                .collect::<Vec<_>>()
                .join(";"),
        };
        args.push(format!("--proxy-server={server}"));
        let mut bypass = String::new();
        for entry in p.bypass.split(',').filter(|s| !s.is_empty()) {
            if !bypass.is_empty() {
                bypass.push(';');
            }
            if let Ok(ip) = entry.parse::<std::net::Ipv6Addr>() {
                bypass.push_str(&format!("[{ip}]"));
            } else {
                bypass.push_str(entry.trim_start_matches('.'));
                if entry.contains('.')
                    && !entry.contains(['*', '/', ':'])
                    && entry.parse::<std::net::IpAddr>().is_err()
                {
                    bypass.push_str(";*.");
                    bypass.push_str(entry.trim_start_matches('.'));
                }
            }
        }
        args.push(format!("--proxy-bypass-list={bypass}"));
    }
}

fn chrome_url(url: &str) -> String {
    // Chromium 的 SOCKS5 本身使用远程 DNS，不认 socks5h；命令行不能携带认证信息。
    let (scheme, host) = url.split_once("://").expect("代理地址带协议");
    let scheme = if scheme == "socks5h" {
        "socks5"
    } else {
        scheme
    };
    format!("{scheme}://{}", host.rsplit('@').next().unwrap())
}

fn endpoint(raw: &str, system: bool) -> Option<String> {
    if raw.is_empty()
        || raw.contains(['\\', '?', '#', ';', ','])
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let url = if system && !raw.contains("://") {
        Url::parse(&format!("http://{raw}")).ok()?
    } else {
        let (_, authority) = raw.split_once("://")?;
        if authority.trim_end_matches('/').contains('/')
            || authority.starts_with('/')
            || authority.trim_end_matches('/').ends_with(':')
            || (!system && raw.contains('@'))
        {
            return None;
        }
        Url::parse(raw).ok()?
    };
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
        || url.host_str().is_none()
        || !matches!(url.path(), "" | "/")
        || url.port_or_known_default().is_none_or(|port| port == 0)
    {
        return None;
    }
    let address = url.as_str().trim_end_matches('/');
    Proxy::all(address).ok()?;
    Some(address.to_owned())
}

fn append_bypass(list: &mut String, entries: &str) {
    if list == "*" {
        return;
    }
    for part in entries
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if part == "*" {
            list.clear();
            list.push('*');
            return;
        }
        let part = part.trim_start_matches('*');
        let part = part
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(part);
        if part.is_empty() || part.contains(['\0', '\r', '\n', '<', '>']) {
            continue;
        }
        if !list.is_empty() {
            list.push(',');
        }
        if let Some(subnet) = ipv4_wildcard(part) {
            list.push_str(&subnet);
        } else {
            list.push_str(part);
        }
    }
}

/// WinINET 常用 `10.*`、`192.168.*` 等排除规则，NO_PROXY 用 CIDR 表示。
fn ipv4_wildcard(pattern: &str) -> Option<String> {
    let prefix = pattern.strip_suffix(".*")?;
    let (tail, bits) = match prefix.matches('.').count() {
        0 => (".0.0.0", 8),
        1 => (".0.0", 16),
        2 => (".0", 24),
        _ => return None,
    };
    let address = format!("{prefix}{tail}")
        .parse::<std::net::Ipv4Addr>()
        .ok()?;
    Some(format!("{address}/{bits}"))
}

#[cfg(test)]
mod tests;
