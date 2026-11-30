//! 安全守卫：导航 URL 协议/云元数据 IP/域名黑名单拦截，以及上传文件路径边界校验。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use crate::BrowserError;

/// 云元数据服务已知主机名（全小写）。
const METADATA_HOSTS: &[&str] = &[
    "metadata.google.internal",
    "metadata.goog",
    "metadata.azure.internal",
    "instance-data",
    "instance-data.ec2.internal",
];

/// URL 导航守卫：放行 `http(s)://` 与 `about:blank`，硬拒危险 scheme、云元数据 IP 与黑名单域名。
#[derive(Debug, Clone, Default)]
pub struct UrlGuard {
    /// 规范化后的域名规则（小写；`*.example.com` 表示匹配该域及所有子域）。
    deny_domains: Vec<String>,
}

impl UrlGuard {
    pub fn new(deny_domains: &[String]) -> Self {
        let normalized = deny_domains
            .iter()
            .map(|raw| raw.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|entry| !entry.is_empty())
            .collect();
        Self {
            deny_domains: normalized,
        }
    }

    /// 按浏览器 URL 规则规范化后校验，并返回同一规范化 URL，避免校验与导航解释不一致。
    pub fn check(&self, raw: &str) -> Result<String, BrowserError> {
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
            return Ok("about:blank".to_owned());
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

        if is_cloud_metadata_host(host_lower) {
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

        Ok(url.to_string())
    }

    fn matched_deny_domain(&self, host: &str) -> Option<&str> {
        for pattern in &self.deny_domains {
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

fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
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

/// 文件上传边界守卫：`setInputFiles` 只允许位于当前工作区或会话上传目录内的普通文件。
#[derive(Debug, Clone)]
pub struct UploadGuard {
    allowed_roots: Vec<PathBuf>,
}

impl UploadGuard {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let allowed_roots = roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(&root).ok().or(Some(root)))
            .collect();
        Self { allowed_roots }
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
                let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                canonical.starts_with(&root)
            });
            if !inside {
                return Err(BrowserError::BlockedUpload {
                    path: raw.clone(),
                    reason: "file is outside the workspace and session upload directories".into(),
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
}
