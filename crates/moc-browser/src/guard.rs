//! 安全守卫：导航 URL 协议/云元数据 IP（含 DNS 解析与运行时连接目标兜底）/域名黑名单拦截，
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

/// URL 导航守卫：放行 `http(s)://` 与 `about:blank`，硬拒危险 scheme、云元数据 IP/DNS 别名与黑名单域名。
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
}
