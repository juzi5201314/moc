//! 仅存放适合展示的请求信息。阶段由调用点指定，不从网关路径猜测用途。
use super::{ApiError, TransportError};
use crate::{LlmConfig, codec};
use moc_i18n::t;
use reqwest::{Response, Url};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStage {
    Inference,
    Decision,
    WebSocket,
    VideoUpload,
    VideoView,
    AudioUpload,
    StartUpload,
    FinishUpload,
    FileStatus,
    GenerateImage,
    EditImage,
    DownloadImage,
    Models,
    Probe,
}

impl RequestStage {
    fn method(self) -> &'static str {
        match self {
            Self::WebSocket
            | Self::FileStatus
            | Self::DownloadImage
            | Self::Models
            | Self::Probe => "GET",
            _ => "POST",
        }
    }

    pub(super) fn label(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Inference => t!("llm.request.inference"),
            Self::Decision => t!("llm.decision.stage"),
            Self::WebSocket => t!("llm.request.websocket"),
            Self::VideoUpload => t!("llm.request.video_upload"),
            Self::VideoView => t!("llm.request.video_view"),
            Self::AudioUpload => t!("llm.request.audio_upload"),
            Self::StartUpload => t!("llm.request.start_upload"),
            Self::FinishUpload => t!("llm.request.finish_upload"),
            Self::FileStatus => t!("llm.request.file_status"),
            Self::GenerateImage => t!("llm.request.generate_image"),
            Self::EditImage => t!("llm.request.edit_image"),
            Self::DownloadImage => t!("llm.request.download_image"),
            Self::Models => t!("llm.request.models"),
            Self::Probe => t!("llm.request.probe"),
        }
    }

    /// 去除用户信息、查询和片段。签名下载和临时上传的路径本身也可能是凭据。
    pub fn endpoint(self, url: &Url) -> String {
        let mut out = url.origin().ascii_serialization();
        if matches!(self, Self::FinishUpload | Self::DownloadImage) {
            out.push_str("/…");
        } else {
            out.push_str(url.path());
        }
        out
    }

    pub(crate) fn context(self, cfg: &LlmConfig, url: &Url) -> RequestContext {
        self.model_context(&cfg.provider_id, &cfg.model, url)
    }

    pub(crate) fn model_context(self, provider: &str, model: &str, url: &Url) -> RequestContext {
        RequestContext {
            stage: self,
            endpoint: self.endpoint(url),
            provider: provider.to_owned(),
            model: model.to_owned(),
        }
    }

    pub fn transport(self, cfg: &LlmConfig, error: reqwest::Error) -> TransportError {
        let context = error.url().map(|url| self.context(cfg, url));
        let mut error = TransportError::from(error);
        if let Some(context) = context {
            error.message.push_str(&context.to_string());
        }
        error
    }

    pub(crate) async fn responses_http_error(
        self,
        cfg: &LlmConfig,
        response: Response,
    ) -> ApiError {
        let advice = crate::retry::RetryAfter::from_headers(response.headers());
        let mut error = self.http_error(cfg, response).await;
        error.set_responses_advice(advice);
        error
    }

    /// 保留原始状态、错误体和重试元数据；仅详情显示最终响应地址。
    pub async fn http_error(self, cfg: &LlmConfig, response: Response) -> ApiError {
        let status = response.status().as_u16();
        let context = self.context(cfg, response.url());
        let headers = response.headers().clone();
        let limit = match self {
            Self::GenerateImage | Self::EditImage | Self::DownloadImage => 256 * 1024,
            _ => 1024 * 1024,
        };
        let body = crate::client::error_body(response, limit).await;
        let mut error = codec::decode_error(cfg, status, &headers, &body);
        error.request = Some(context);
        error
    }
}

/// 上游可能在错误正文中回显签名链接，展示时整段隐藏，真实端点由请求上下文提供。
pub(crate) fn redact_urls(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let mut out = String::new();
    let mut copied = 0;
    for (colon, _) in text.match_indices(':') {
        if colon < copied {
            continue;
        }
        let after = &text[colon + 1..];
        if !after.starts_with("//") && !after.starts_with(r"\/\/") {
            continue;
        }
        let Some(start) = ["https", "http"].iter().find_map(|scheme| {
            let start = colon.checked_sub(scheme.len())?;
            text.get(start..colon)?
                .eq_ignore_ascii_case(scheme)
                .then_some(start)
        }) else {
            continue;
        };
        out.push_str(&text[copied..start]);
        out.push_str("[URL]");
        let tail = after.trim_start_matches(|c: char| {
            !c.is_whitespace() && !matches!(c, '\'' | '"' | '<' | '>')
        });
        copied = text.len() - tail.len();
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[derive(Debug, Clone)]
pub(crate) struct RequestContext {
    pub(super) stage: RequestStage,
    endpoint: String,
    provider: String,
    model: String,
}

impl fmt::Display for RequestContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&t!(
            "llm.request.details",
            stage = self.stage.label(),
            method = self.stage.method(),
            url = self.endpoint
        ))?;
        if !self.provider.is_empty() {
            f.write_str(&t!("llm.request.provider", name = self.provider))?;
        }
        if !self.model.is_empty() {
            f.write_str(&t!("llm.request.model", name = self.model))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_never_include_credentials_or_temporary_paths() {
        let url = Url::parse(
            "https://user:password@example.org:8443/relay/upload?key=secret&sig=token#private",
        )
        .unwrap();
        assert_eq!(
            RequestStage::VideoUpload.endpoint(&url),
            "https://example.org:8443/relay/upload"
        );
        assert_eq!(
            RequestStage::FinishUpload.endpoint(&url),
            "https://example.org:8443/…"
        );
        assert_eq!(
            RequestStage::DownloadImage.endpoint(&url),
            "https://example.org:8443/…"
        );
        assert_eq!(
            redact_urls(r#"{"error":"GET https://user:pass@host/private?sig=abc failed: 403"}"#),
            r#"{"error":"GET [URL] failed: 403"}"#
        );
    }
}
