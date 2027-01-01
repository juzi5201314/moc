//! 只查询浏览器版本；探测阶段不连 WebSocket，不枚举或接管标签页。
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

const PORTS: [u16; 3] = [9222, 9223, 9224];

pub struct CdpEndpoint {
    pub url: String,
    pub name: String,
    pub version: String,
}

#[derive(Deserialize)]
pub(crate) struct Version {
    #[serde(rename = "Browser")]
    pub browser: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl")]
    pub ws_url: String,
}

pub async fn probe_local_cdp() -> Vec<CdpEndpoint> {
    futures_util::future::join_all(PORTS.map(probe))
        .await
        .into_iter()
        .flatten()
        .collect()
}

async fn probe(port: u16) -> Option<CdpEndpoint> {
    let url = format!("http://127.0.0.1:{port}");
    let info = fetch_version(&url, Duration::from_millis(500), Some(port))
        .await
        .ok()?;
    let (name, version) = info.browser.as_deref()?.split_once('/')?;
    if name.is_empty()
        || name.len() > 64
        || version.len() > 64
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(CdpEndpoint {
        url,
        name: name.to_owned(),
        version: super::parse_version_from_output(version)?,
    })
}

fn is_local_browser(ws_url: &str, port: u16) -> bool {
    Url::parse(ws_url).is_ok_and(|url| {
        url.scheme() == "ws"
            && url.host_str() == Some("127.0.0.1")
            && url.port() == Some(port)
            && url
                .path()
                .strip_prefix("/devtools/browser/")
                .is_some_and(|id| !id.is_empty())
    })
}

pub(crate) async fn http_version(base: &str, timeout: Duration) -> Result<Version, String> {
    let base = base.trim_end_matches('/');
    // 保存的是稳定地址。重连时也不允许已发现的地址把连接转到别处。
    let local = base
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse().ok())
        .filter(|port| PORTS.contains(port));
    fetch_version(base, timeout, local).await
}

async fn fetch_version(
    base: &str,
    timeout: Duration,
    local: Option<u16>,
) -> Result<Version, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder().timeout(timeout).no_proxy();
    if local.is_some() {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut response = client
        .get(format!("{base}/json/version"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("CDP /json/version: HTTP {}", response.status()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > 64 * 1024 {
            return Err("CDP /json/version exceeds 64 KiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    let info: Version =
        serde_json::from_slice(&body).map_err(|e| format!("CDP /json/version: {e}"))?;
    if let Some(port) = local
        && !is_local_browser(&info.ws_url, port)
    {
        return Err("Expected a browser WebSocket on the same loopback endpoint".into());
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn discovery_reads_only_version_and_returns_stable_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /json/version "));
            let body = format!(
                r#"{{"Browser":"Chrome/159.0.1","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/browser/session"}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let endpoint = probe(port).await.unwrap();
        server.await.unwrap();
        assert_eq!(endpoint.url, format!("http://127.0.0.1:{port}"));
        assert_eq!(endpoint.name, "Chrome");
        assert_eq!(endpoint.version, "159.0.1");
    }

    #[test]
    fn discovery_rejects_page_targets_and_other_hosts() {
        for url in [
            "ws://127.0.0.1:9222/devtools/page/tab",
            "ws://127.0.0.1:9223/devtools/browser/id",
            "ws://elsewhere.test:9222/devtools/browser/id",
            "ws://127.0.0.1:9222/devtools/browser/",
        ] {
            assert!(!is_local_browser(url, 9222));
        }
    }
}
