//! 只验证当前连接器的实际 HTTPS 回源，不跟随重定向，不携带工作台凭据。

use std::time::Duration;

use super::{Error, gateway::CHECK_PATH};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_dns_names_and_single_label_quick_urls() {
        assert_eq!(domain("  Moc.Example.COM ").unwrap(), "moc.example.com");
        for invalid in [
            "localhost",
            "*.example.org",
            "127.0.0.1",
            "0x7f.1",
            "[::1]",
            "a:443",
            "http://a.b",
            "a.b/path",
            "a@b.c",
            "foo..bar",
            "-a.b",
            "a-.b",
            "a.b?x",
            "a.b.",
        ] {
            assert!(domain(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            quick_domain("INF | https://random-name.trycloudflare.com   |\r").as_deref(),
            Some("random-name.trycloudflare.com")
        );
        for invalid in [
            "http://a.trycloudflare.com",
            "https://a.trycloudflare.com.evil",
            "https://a.b.trycloudflare.com",
            "https://a.trycloudflare.com/path",
            "https://a.trycloudflare.com@evil.org",
        ] {
            assert_eq!(quick_domain(invalid), None, "{invalid}");
        }
    }
}

pub(super) fn domain(input: &str) -> Result<String, Error> {
    let name = input.trim().to_ascii_lowercase();
    if name.len() > 253
        || !name.contains('.')
        || name.split('.').any(|part| {
            part.is_empty()
                || part.len() > 63
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(Error::Domain);
    }
    // 与请求库使用同一 URL 解析器，排除十六进制、缩写等非常规 IP 表示。
    let url = reqwest::Url::parse(&format!("https://{name}")).map_err(|_| Error::Domain)?;
    if url.domain() != Some(&name) {
        return Err(Error::Domain);
    }
    Ok(name)
}

pub(super) fn quick_domain(line: &str) -> Option<String> {
    line.split_ascii_whitespace().find_map(|word| {
        let host = word.strip_prefix("https://")?;
        let label = host.strip_suffix(".trycloudflare.com")?;
        if label.contains('.') {
            return None;
        }
        domain(host).ok()
    })
}

pub(super) async fn verify(domain: &str, challenge: &str) -> Result<(), Error> {
    moc_llm::ensure_tls_provider();
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            if matches!(
                tokio::time::timeout(Duration::from_secs(6), fetch(domain, challenge)).await,
                Ok(Ok(true))
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .map_err(|_| Error::Origin)
}

async fn fetch(domain: &str, challenge: &str) -> anyhow::Result<bool> {
    let addresses = tokio::net::lookup_host((domain, 443))
        .await?
        .collect::<Vec<_>>();
    if addresses.is_empty() || !addresses.iter().all(|a| moc_network::is_public_ip(a.ip())) {
        return Ok(false);
    }
    // 直连并固定全部已校验的解析结果，防止客户端或系统代理再次解析主机名。
    let client = moc_network::Route::direct()
        .client_builder()
        .https_only(true)
        .resolve_to_addrs(domain, &addresses)
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .build()?;
    let mut response = client
        .get(format!("https://{domain}{CHECK_PATH}"))
        .header("cache-control", "no-cache")
        .send()
        .await?;
    if response.status() != reqwest::StatusCode::OK {
        return Ok(false);
    }
    let mut remaining = challenge.as_bytes();
    while let Some(chunk) = response.chunk().await? {
        let Some(rest) = remaining.strip_prefix(chunk.as_ref()) else {
            return Ok(false);
        };
        remaining = rest;
    }
    Ok(remaining.is_empty())
}
