//! 安全守卫：导航 URL 协议、云元数据 IP（含 DNS 解析与运行时连接目标校验）与域名黑名单拦截，
//! 以及结合调用方文件读取沙盒策略的上传文件路径边界校验。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};

use crate::BrowserError;

/// 云元数据服务已知主机名（全小写）。
const METADATA_HOSTS: &[&str] = &[
    "metadata.google.internal",
    "metadata.goog",
    "metadata.azure.internal",
    "instance-data",
    "instance-data.ec2.internal",
];

/// DNS 解析结果短 TTL 缓存时长（兼顾性能与降低 DNS Rebinding 窗口）。
const DNS_CACHE_TTL: Duration = Duration::from_secs(10);
/// DNS 缓存容量上限，防止长期运行内存无限增长。
const DNS_CACHE_CAPACITY: usize = 512;
/// 单次 DNS 校验超时，防止异常解析拖垮请求拦截。
const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

type DnsCacheMap = HashMap<String, (Instant, Vec<IpAddr>)>;

/// URL 导航守卫：放行 `http(s)://` 与 `about:blank`，硬拒危险 scheme、云元数据 IP/DNS 别名、
/// 跨安全边界公网→本机/内网 SSRF 与黑名单域名。
#[derive(Debug, Clone)]
pub struct UrlGuard {
    /// 规范化后的域名规则（小写；`*.example.com` 表示匹配该域及所有子域）。
    /// 使用 `Arc<[String]>` 共享切片，使 `Fetch.requestPaused` 热路径克隆零堆分配。
    deny_domains: Arc<[String]>,
    /// 运行时通过 DNS 校验或实际连接 `remoteIPAddress` 发现指向云元数据 IP 的主机名。
    runtime_metadata_hosts: Arc<RwLock<HashSet<String>>>,
    /// 短 TTL DNS 解析结果缓存（host -> (expires_at, ips)）。
    dns_cache: Arc<Mutex<DnsCacheMap>>,
}

impl Default for UrlGuard {
    fn default() -> Self {
        Self::new(&[])
    }
}

impl UrlGuard {
    pub fn new(deny_domains: &[String]) -> Self {
        let normalized = Self::normalize_domains(deny_domains);
        Self {
            deny_domains: Arc::from(normalized),
            runtime_metadata_hosts: Arc::new(RwLock::new(HashSet::new())),
            dns_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn normalize_domains(deny_domains: &[String]) -> Vec<String> {
        deny_domains
            .iter()
            .map(|raw| raw.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|entry| !entry.is_empty())
            .collect()
    }

    /// 就地更新 `deny_domains`，保留运行时已学习的元数据域名动态封禁表与 DNS 缓存。
    pub fn update_deny_domains(&mut self, deny_domains: &[String]) {
        let normalized = Self::normalize_domains(deny_domains);
        if self.deny_domains.as_ref() != normalized.as_slice() {
            self.deny_domains = Arc::from(normalized);
        }
    }

    /// 动态将已确认指向云元数据 IP 的主机名加入封禁集合（防 DNS Rebinding 后续复发）。
    pub fn block_metadata_host(&self, host: &str) {
        let norm = host
            .trim()
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !norm.is_empty() {
            self.runtime_metadata_hosts.write().insert(norm.clone());
            self.dns_cache.lock().remove(&norm);
        }
    }

    /// 同步校验：按浏览器 URL 规则规范化并拦截危险 scheme、字面元数据 IP、已知元数据主机名与 `deny_domains`。
    pub fn check(&self, raw: &str) -> Result<String, BrowserError> {
        let (normalized, _) = self.check_static_parts(raw)?;
        Ok(normalized)
    }

    /// 异步校验：在静态检查之外对非字面 IP 主机名执行 DNS 解析，阻断解析至云元数据 IP 的域名别名。
    pub async fn check_async(&self, raw: &str) -> Result<String, BrowserError> {
        self.check_with_resolver(raw, |host, port| async move {
            match tokio::time::timeout(DNS_LOOKUP_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
            {
                Ok(Ok(addrs)) => Ok(addrs.map(|addr| addr.ip()).collect()),
                Ok(Err(err)) => Err(err),
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "DNS lookup timed out",
                )),
            }
        })
        .await
    }

    /// 带可注入解析器的异步 URL 校验（便于单测确定性验证 DNS 别名指向云元数据 IP）。
    pub async fn check_with_resolver<F, Fut>(
        &self,
        raw: &str,
        resolver: F,
    ) -> Result<String, BrowserError>
    where
        F: FnOnce(String, u16) -> Fut,
        Fut: Future<Output = std::io::Result<Vec<IpAddr>>>,
    {
        let (normalized, host_port) = self.check_static_parts(raw)?;
        let Some((host, port)) = host_port else {
            return Ok(normalized);
        };
        // 字面 IP 已在静态阶段校验完毕，无需 DNS 查询。
        if host.parse::<IpAddr>().is_ok() {
            return Ok(normalized);
        }

        let now = Instant::now();
        let cached = {
            let mut cache = self.dns_cache.lock();
            match cache.get(&host) {
                Some((expires, ips)) if *expires > now => Some(ips.clone()),
                Some(_) => {
                    cache.remove(&host);
                    None
                }
                None => None,
            }
        };

        let ips = if let Some(ips) = cached {
            ips
        } else {
            match resolver(host.clone(), port).await {
                Ok(ips) => {
                    let mut cache = self.dns_cache.lock();
                    if cache.len() >= DNS_CACHE_CAPACITY {
                        cache.retain(|_, (exp, _)| *exp > now);
                        if cache.len() >= DNS_CACHE_CAPACITY {
                            cache.clear();
                        }
                    }
                    cache.insert(host.clone(), (now + DNS_CACHE_TTL, ips.clone()));
                    ips
                }
                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                    // DNS 超时采取 fail-closed，防止攻击者用慢速权威 DNS 绕过元数据校验。
                    return Err(BrowserError::BlockedUrl {
                        url: raw.to_owned(),
                        reason: format!(
                            "DNS lookup for `{host}` timed out while verifying cloud metadata policy"
                        ),
                    });
                }
                Err(_) => {
                    // 明确无法解析的域名在浏览器侧同样无法连通；不误杀离线 mock 域名。
                    return Ok(normalized);
                }
            }
        };

        if let Some(meta_ip) = ips.into_iter().find(|&ip| is_cloud_metadata_ip(ip)) {
            self.block_metadata_host(&host);
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: format!(
                    "domain `{host}` resolves to cloud metadata IP `{meta_ip}` and is blocked"
                ),
            });
        }

        Ok(normalized)
    }

    /// 带来源上下文的请求校验：在标准检查之外，拦截“公网页面 → 本机回环 / 内网私网地址”的
    /// 跨安全边界重定向与子请求，同时完全保留用户/代理直接访问本机 dev server 的能力。
    pub async fn check_request_from_source(
        &self,
        raw: &str,
        source_url: Option<&str>,
    ) -> Result<String, BrowserError> {
        let normalized = self.check_async(raw).await?;
        let Some(src) = source_url.filter(|s| !s.is_empty()) else {
            return Ok(normalized);
        };
        if !is_public_url(src) {
            return Ok(normalized);
        }
        if let Ok(parsed) = reqwest::Url::parse(&normalized)
            && let Some(host) = parsed.host_str()
        {
            let host_lower = host.trim_matches(['[', ']']).trim_end_matches('.');
            if is_local_or_private_host(host_lower) {
                return Err(BrowserError::BlockedUrl {
                    url: raw.to_owned(),
                    reason: format!(
                        "cross-boundary request from public origin to local/private host `{host_lower}` is blocked"
                    ),
                });
            }
            // 检查 DNS 缓存中已解析的 IP，拦截公网域名重绑定到回环或 RFC1918 私网地址。
            if let Some((_, ips)) = self.dns_cache.lock().get(host_lower)
                && let Some(priv_ip) = ips.iter().copied().find(|&ip| is_local_or_private_ip(ip))
            {
                return Err(BrowserError::BlockedUrl {
                    url: raw.to_owned(),
                    reason: format!(
                        "cross-boundary request from public origin to `{host_lower}` resolving to private IP `{priv_ip}` is blocked"
                    ),
                });
            }
        }
        Ok(normalized)
    }

    fn check_static_parts(
        &self,
        raw: &str,
    ) -> Result<(String, Option<(String, u16)>), BrowserError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: "URL is empty".into(),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: "URL contains control characters".into(),
            });
        }
        if trimmed.eq_ignore_ascii_case("about:blank") {
            return Ok(("about:blank".to_owned(), None));
        }

        let url = reqwest::Url::parse(trimmed).map_err(|err| BrowserError::BlockedUrl {
            url: raw.to_owned(),
            reason: format!("invalid URL: {err}"),
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: "only http:// and https:// navigation is allowed".into(),
            });
        }
        let host = url.host_str().ok_or_else(|| BrowserError::BlockedUrl {
            url: raw.to_owned(),
            reason: "URL is missing a host".into(),
        })?;
        // URL 已完成百分号解码、IDNA 与变形 IPv4 规范化；IPv6 host_str 仍带方括号。
        let host_lower = host.trim_matches(['[', ']']).trim_end_matches('.');

        if is_cloud_metadata_host(host_lower)
            || self.runtime_metadata_hosts.read().contains(host_lower)
        {
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: format!("cloud metadata endpoint `{host_lower}` is blocked"),
            });
        }

        if let Some(pattern) = self.matched_deny_domain(host_lower) {
            return Err(BrowserError::BlockedUrl {
                url: raw.to_owned(),
                reason: format!(
                    "domain `{host_lower}` is blocked by deny_domains rule `{pattern}`"
                ),
            });
        }

        let port = url.port_or_known_default().unwrap_or(80);
        Ok((url.to_string(), Some((host_lower.to_owned(), port))))
    }

    fn matched_deny_domain(&self, host: &str) -> Option<&str> {
        for pattern in self.deny_domains.iter() {
            if let Some(suffix) = pattern.strip_prefix("*.") {
                if host == suffix
                    || (host.len() > suffix.len()
                        && host.ends_with(suffix)
                        && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
                {
                    return Some(pattern.as_str());
                }
            } else if host == pattern {
                return Some(pattern.as_str());
            }
        }
        None
    }
}

fn is_cloud_metadata_host(host: &str) -> bool {
    if METADATA_HOSTS.contains(&host) {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_cloud_metadata_ip(ip);
    }
    false
}

/// 判断 IP 是否命中云厂商实例元数据端点（AWS / GCP / Azure / 阿里云及 IPv6 映射地址）。
pub fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_metadata_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped()
                && is_metadata_v4(mapped)
            {
                return true;
            }
            // AWS EC2 IMDSv2 IPv6: fd00:ec2::254
            v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
        }
    }
}

fn is_metadata_v4(v4: Ipv4Addr) -> bool {
    matches!(
        v4.octets(),
        [169, 254, 169, 254] | [169, 254, 170, 2] | [100, 100, 100, 200]
    )
}

/// 判断 IP 是否属于本机回环、未指定、链路本地或 RFC1918 / ULA 内网地址。
pub fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || matches!(v4.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_local_or_private_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// 判断主机名（已去括号与末尾点、小写）是否为本机或私网地址。
pub fn is_local_or_private_host(host: &str) -> bool {
    let lower = host
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return is_local_or_private_ip(ip);
    }
    false
}

/// 判断给定 URL 是否为公网 `http(s)://` 页面源（非本机、非私网、非 `about:`）。
pub fn is_public_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    url.host_str()
        .map(|host| !is_local_or_private_host(host))
        .unwrap_or(false)
}

/// 根据页面 URL 与加载错误推导地址栏安全等级。
pub fn security_level_for_url(raw: &str, has_load_error: bool) -> crate::SecurityLevel {
    if has_load_error {
        return crate::SecurityLevel::Error;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("about:") {
        return crate::SecurityLevel::Local;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return crate::SecurityLevel::Local;
    };
    if let Some(host) = url.host_str()
        && is_local_or_private_host(host)
    {
        return crate::SecurityLevel::Local;
    }
    match url.scheme() {
        "https" => crate::SecurityLevel::Secure,
        "http" => crate::SecurityLevel::Insecure,
        _ => crate::SecurityLevel::Local,
    }
}

/// 敏感查询参数名（小写，命中时脱敏为 `[REDACTED]`）。
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "id_token",
    "refresh_token",
    "auth",
    "auth_token",
    "code",
    "key",
    "api_key",
    "apikey",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "session",
    "session_id",
    "sid",
    "sig",
    "signature",
    "jwt",
    "credential",
    "x-amz-signature",
    "x-amz-security-token",
];

/// 脱敏网络日志中的 URL：剥离 userinfo 并遮盖敏感 query 参数值。
pub fn sanitize_url_for_log(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw.trim()) else {
        return raw.to_owned();
    };
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    if url.query().is_some() {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                let key_lower = k.to_ascii_lowercase();
                let sensitive = SENSITIVE_QUERY_KEYS.iter().any(|&s| {
                    key_lower == s
                        || key_lower.ends_with(&format!("_{s}"))
                        || key_lower.ends_with(&format!("-{s}"))
                });
                if sensitive {
                    (k.into_owned(), "[REDACTED]".to_owned())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url.to_string()
}

/// 脱敏 HTTP 请求/响应头，屏蔽认证凭据与 Cookie，同时限制条目与单值长度。
pub fn sanitize_headers_for_log(headers: &serde_json::Value) -> Vec<(String, String)> {
    let Some(obj) = headers.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(obj.len().min(32));
    for (k, v) in obj.iter().take(32) {
        let lower = k.to_ascii_lowercase();
        let redacted = matches!(
            lower.as_str(),
            "authorization"
                | "proxy-authorization"
                | "cookie"
                | "set-cookie"
                | "x-api-key"
                | "x-auth-token"
                | "x-access-token"
                | "x-csrf-token"
                | "x-xsrf-token"
        ) || lower.contains("secret")
            || lower.contains("token")
            || lower.contains("password");
        let val = if redacted {
            "[REDACTED]".to_owned()
        } else {
            let raw = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if raw.chars().count() > 200 {
                let mut s: String = raw.chars().take(200).collect();
                s.push('…');
                s
            } else {
                raw
            }
        };
        out.push((k.clone(), val));
    }
    out
}

/// 清洗浏览器建议下载文件名：剥离目录段与危险字符，限制长度。
pub fn sanitize_download_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .take(120)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "download".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 判断下载文件名是否具有高风险可执行扩展名（代理模式下默认拦截）。
pub fn is_dangerous_download_ext(filename: &str) -> bool {
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "exe"
                | "bat"
                | "cmd"
                | "com"
                | "msi"
                | "scr"
                | "vbs"
                | "vbe"
                | "js"
                | "jse"
                | "wsf"
                | "wsh"
                | "ps1"
                | "sh"
                | "bash"
                | "zsh"
                | "dmg"
                | "pkg"
                | "app"
                | "deb"
                | "rpm"
                | "apk"
                | "jar"
                | "hta"
                | "lnk"
        )
    )
}

type ReadPolicyFn = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// 文件上传边界守卫：`setInputFiles` 只允许位于允许根目录（工作区 / 当前或根会话上传目录）
/// 内的普通文件，并可选叠加调用方的文件读取沙盒策略（如 `sandbox.deny_read_paths`）。
#[derive(Clone)]
pub struct UploadGuard {
    allowed_roots: Vec<PathBuf>,
    read_policy: Option<ReadPolicyFn>,
}

impl fmt::Debug for UploadGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadGuard")
            .field("allowed_roots", &self.allowed_roots)
            .field("has_read_policy", &self.read_policy.is_some())
            .finish()
    }
}

impl UploadGuard {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut allowed_roots = Vec::new();
        for root in roots {
            let normalized = std::fs::canonicalize(&root).unwrap_or(root);
            if !allowed_roots.iter().any(|existing| existing == &normalized) {
                allowed_roots.push(normalized);
            }
        }
        Self {
            allowed_roots,
            read_policy: None,
        }
    }

    /// 挂载额外的文件读取策略回调（传入已规范化后的真实路径），复用宿主的沙盒拒读校验。
    pub fn with_read_policy<F>(mut self, policy: F) -> Self
    where
        F: Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
    {
        self.read_policy = Some(Arc::new(policy));
        self
    }

    /// 规范化并校验一批待上传文件路径。
    pub fn validate(&self, files: &[String]) -> Result<Vec<PathBuf>, BrowserError> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let base = self.allowed_roots.first();
        let mut resolved = Vec::with_capacity(files.len());
        for raw in files {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: "invalid file path".into(),
                });
            }
            let supplied = Path::new(trimmed);
            let joined = if supplied.is_absolute() {
                supplied.to_path_buf()
            } else if let Some(root) = base {
                root.join(supplied)
            } else {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: "no allowed upload root configured".into(),
                });
            };
            let canonical =
                std::fs::canonicalize(&joined).map_err(|error| BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: format!("file does not exist or cannot be accessed: {error}"),
                })?;
            if !canonical.is_file() {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: "upload target must be a regular file".into(),
                });
            }
            let inside = self.allowed_roots.iter().any(|root| {
                std::fs::canonicalize(root)
                    .ok()
                    .is_some_and(|canon_root| canonical.starts_with(&canon_root))
            });
            if !inside {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: "file is outside the workspace and session upload directories".into(),
                });
            }
            if let Some(policy) = &self.read_policy
                && let Err(reason) = policy(&canonical)
            {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason,
                });
            }
            resolved.push(canonical);
        }
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_guard_allows_http_https_and_about_blank() {
        let guard = UrlGuard::new(&[]);
        assert_eq!(
            guard.check("https://example.com/a?b=1").unwrap(),
            "https://example.com/a?b=1"
        );
        assert_eq!(
            guard.check("http://127.0.0.1:5173").unwrap(),
            "http://127.0.0.1:5173/"
        );
        assert_eq!(
            guard.check("http://localhost:3000/login").unwrap(),
            "http://localhost:3000/login"
        );
        assert_eq!(guard.check("about:blank").unwrap(), "about:blank");
    }

    #[test]
    fn url_guard_blocks_dangerous_schemes_and_metadata_ips() {
        let guard = UrlGuard::new(&[]);
        for blocked in [
            "file:///etc/passwd",
            "chrome://settings",
            "chrome-extension://abcdef/index.html",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.170.2/v2/credentials",
            "http://100.100.100.200/latest/meta-data/",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://0xa9fea9fe/latest/meta-data/",
            "http://2852039166/",
            "http://0251.0376.0251.0376/",
            "http://%31%36%39.254.169.254/",
            "http://169.254.169.254\\@example.com/",
            "http://%6detadata.google.internal/",
            "http://[::ffff:a9fe:a9fe]/",
        ] {
            let err = guard.check(blocked).unwrap_err();
            assert!(
                matches!(err, BrowserError::BlockedUrl { .. }),
                "expected BlockedUrl for {blocked}, got {err:?}"
            );
        }
    }

    #[test]
    fn url_guard_enforces_exact_and_wildcard_deny_domains() {
        let guard = UrlGuard::new(&["*.bank.example".into(), "secret.internal".into()]);
        assert!(guard.check("https://app.bank.example/transfer").is_err());
        assert!(guard.check("https://bank.example/").is_err());
        assert!(guard.check("https://notbank.example/").is_ok());
        assert!(guard.check("https://secret.internal/api").is_err());
        assert!(guard.check("https://%73ecret.internal/api").is_err());
        assert!(
            guard
                .check("https://secret.internal\\@example.com/api")
                .is_err()
        );
        assert!(guard.check("https://sub.secret.internal/api").is_ok());
    }

    #[test]
    fn upload_guard_allows_workspace_and_uploads_and_blocks_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let uploads = dir.path().join("uploads");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&uploads).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let ok_ws = workspace.join("doc.txt");
        let ok_up = uploads.join("photo.png");
        let bad = outside.join("secret.key");
        std::fs::write(&ok_ws, "ok").unwrap();
        std::fs::write(&ok_up, "ok").unwrap();
        std::fs::write(&bad, "secret").unwrap();

        let guard = UploadGuard::new([workspace.clone(), uploads.clone()]);
        assert_eq!(guard.validate(&["doc.txt".into()]).unwrap().len(), 1);
        assert_eq!(
            guard
                .validate(&[ok_up.to_string_lossy().into_owned()])
                .unwrap()
                .len(),
            1
        );
        assert!(
            guard
                .validate(&[bad.to_string_lossy().into_owned()])
                .is_err()
        );
        assert!(guard.validate(&["../outside/secret.key".into()]).is_err());

        #[cfg(unix)]
        {
            let link = workspace.join("escape-link");
            std::os::unix::fs::symlink(&bad, &link).unwrap();
            assert!(
                guard.validate(&["escape-link".into()]).is_err(),
                "指向工作区外的符号链接必须被拦截"
            );
        }
    }

    #[tokio::test]
    async fn url_guard_blocks_dns_alias_resolving_to_metadata_ip() {
        let guard = UrlGuard::new(&[]);
        let err = guard
            .check_with_resolver(
                "http://imds-alias.example.test/latest/",
                |_host, _port| async { Ok(vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))]) },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BrowserError::BlockedUrl { .. }));
        // 一旦命中元数据 IP，动态封禁表立即拦截后续同步 check
        assert!(guard.check("http://imds-alias.example.test/other").is_err());

        let err_v6 = guard
            .check_with_resolver("http://imds-v6.example.test/", |_host, _port| async {
                Ok(vec![IpAddr::V6(Ipv6Addr::new(
                    0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254,
                ))])
            })
            .await
            .unwrap_err();
        assert!(matches!(err_v6, BrowserError::BlockedUrl { .. }));

        let ok = guard
            .check_with_resolver("https://safe.example.test/path", |_host, _port| async {
                Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
            })
            .await
            .unwrap();
        assert_eq!(ok, "https://safe.example.test/path");

        // DNS 解析超时必须 fail-closed，防止慢速权威 DNS 绕过元数据校验
        let err_timeout = guard
            .check_with_resolver("http://slow-dns.example.test/", |_host, _port| async {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "dns timed out",
                ))
            })
            .await
            .unwrap_err();
        assert!(matches!(err_timeout, BrowserError::BlockedUrl { .. }));

        // 就地热更新 deny_domains 必须保留此前运行期已封禁的元数据域名
        let mut mutable_guard = guard;
        mutable_guard.update_deny_domains(&["evil.example".into()]);
        assert!(mutable_guard.check("https://evil.example/").is_err());
        assert!(
            mutable_guard
                .check("http://imds-alias.example.test/still-blocked")
                .is_err(),
            "热更新 deny_domains 后必须保留已学习的动态元数据封禁表"
        );
    }

    #[test]
    fn upload_guard_enforces_custom_read_policy() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let secret = workspace.join("secret.env");
        let public = workspace.join("readme.md");
        std::fs::write(&secret, "TOKEN=123").unwrap();
        std::fs::write(&public, "hello").unwrap();

        let secret_canon = std::fs::canonicalize(&secret).unwrap();
        let guard = UploadGuard::new([workspace.clone()]).with_read_policy(move |path| {
            if path == secret_canon {
                Err("denied by sandbox.deny_read_paths".into())
            } else {
                Ok(())
            }
        });

        assert!(guard.validate(&["readme.md".into()]).is_ok());
        let err = guard.validate(&["secret.env".into()]).unwrap_err();
        assert!(matches!(err, BrowserError::BlockedUpload { .. }));
    }

    #[tokio::test]
    async fn url_guard_blocks_cross_boundary_public_to_local_and_private() {
        let guard = UrlGuard::new(&[]);
        // 直接访问本机开发服务器不受限制
        assert!(
            guard
                .check_request_from_source("http://127.0.0.1:5173/app", None)
                .await
                .is_ok()
        );
        // 本机页面请求同机 API 不受限制
        assert!(
            guard
                .check_request_from_source(
                    "http://localhost:8080/api",
                    Some("http://127.0.0.1:5173/"),
                )
                .await
                .is_ok()
        );
        // 公网页面发起指向回环或内网私网地址的跨边界请求/重定向必须拦截
        for target in [
            "http://localhost:8080/secret",
            "http://127.0.0.1:3000/admin",
            "http://192.168.1.1/router",
            "http://10.0.0.5/internal",
            "http://[::1]:5173/",
        ] {
            let err = guard
                .check_request_from_source(target, Some("https://evil.example/page"))
                .await
                .unwrap_err();
            assert!(
                matches!(err, BrowserError::BlockedUrl { .. }),
                "expected cross-boundary SSRF block for {target}"
            );
        }
    }

    #[test]
    fn sanitize_url_headers_and_downloads_redact_secrets() {
        let cleaned = sanitize_url_for_log(
            "https://alice:hunter2@api.example.com/cb?code=abc123&page=2&access_token=tok_xyz",
        );
        assert!(!cleaned.contains("alice"));
        assert!(!cleaned.contains("hunter2"));
        assert!(!cleaned.contains("abc123"));
        assert!(!cleaned.contains("tok_xyz"));
        assert!(cleaned.contains("page=2"));
        assert!(cleaned.contains("REDACTED"));

        let headers = sanitize_headers_for_log(&serde_json::json!({
            "Authorization": "Bearer secret",
            "Cookie": "sid=123",
            "Content-Type": "application/json",
            "X-Api-Key": "k_999"
        }));
        let map: HashMap<_, _> = headers.into_iter().collect();
        assert_eq!(map["Authorization"], "[REDACTED]");
        assert_eq!(map["Cookie"], "[REDACTED]");
        assert_eq!(map["X-Api-Key"], "[REDACTED]");
        assert_eq!(map["Content-Type"], "application/json");

        assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
        assert!(is_dangerous_download_ext("installer.exe"));
        assert!(is_dangerous_download_ext("script.sh"));
        assert!(!is_dangerous_download_ext("report.pdf"));
    }
}
