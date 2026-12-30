//! web_fetch 抓取抽象：请求归一化、抓取结果与统一错误。
//!
//! 抓取走本地 `native` 与 `sites` 站点 handler，工具层只依赖本模块的类型与入口。

mod documents;
mod html;
mod http;
mod native;
mod sites;
pub mod view;

use tokio_util::sync::CancellationToken;

/// 本地网页抓取配置。
#[derive(Debug, Clone)]
pub struct WebFetchConfig {
    pub timeout_secs: u64,
    pub max_bytes: usize,
    pub max_chars: usize,
}

#[derive(Debug, Clone)]
pub struct ExtractRequest {
    pub urls: Vec<String>,
    pub refresh: bool,
}

/// 单页抓取结果；结果头由工具适配层渲染给模型。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExtractResult {
    pub url: String,
    pub final_url: String,
    /// 保存正文时提取的标题，不受展示选段影响。
    pub title: Option<String>,
    pub status: Option<u16>,
    pub content_type: Option<String>,
    /// generic / github / docs.rs / mdn / arxiv / npm / pypi
    pub method: String,
    pub notes: Vec<String>,
    pub truncated: bool,
    pub artifact: Option<String>,
    #[serde(skip)]
    pub cached: bool,
    #[serde(skip)]
    pub view_repeated: bool,
    #[serde(skip)]
    pub raw_content: String,
}

#[derive(Debug, Clone)]
pub struct ExtractFailed {
    pub url: String,
    pub error: String,
}

#[derive(Debug, Clone)]
pub struct ExtractResponse {
    pub results: Vec<ExtractResult>,
    pub failed: Vec<ExtractFailed>,
}

/// 抓取边界上的结构化错误；由调用方映射到工具错误。
#[derive(Debug, Clone)]
pub struct WebFetchError {
    pub code: &'static str,
    pub message: String,
}

impl WebFetchError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WebFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for WebFetchError {}

/// 本地抓取入口：所有 URL 都走 `NativeFetcher`，站点 handler 在其内部完成。
pub async fn extract_urls(
    config: &WebFetchConfig,
    client: reqwest::Client,
    request: &ExtractRequest,
    cancel: &CancellationToken,
    cache_dir: &std::path::Path,
) -> Result<ExtractResponse, WebFetchError> {
    native::NativeFetcher::new(config, cache_dir, client)
        .extract(request, cancel)
        .await
}

/// 按网络路由构建带统一 User-Agent 与 rustls `ring` 后端的 `reqwest::Client`。
pub fn build_client(route: &moc_network::Route) -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    route
        .client_builder()
        .user_agent(format!("moc/{}", moc_shared::version()))
        .build()
        .expect("构建 reqwest 客户端失败")
}
