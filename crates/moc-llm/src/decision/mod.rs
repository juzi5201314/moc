//! 决策走独立的非流式请求；复用 HTTP 出口，不经过聊天编解码和历史准备。

mod decode;
mod encode;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, time::Duration};

use moc_i18n::t;
pub use moc_llm_types::{
    DecisionAnswer, DecisionDialect, DecisionQuestion, DecisionRequest, DecisionResponse,
    DecisionUsage,
};
use serde_json::{Map, Value};

use crate::{
    ApiError, ApiErrorKind, Auth, Client, LlmError, RetryPolicy,
    client::{error_body, read_body_with_limit},
    codec::error_metadata,
    config::{normalize_base_url, normalize_gemini_base_url},
    error::RequestStage,
    record_tx,
};

#[derive(Clone, Default)]
pub struct DecisionConfig {
    pub provider_id: String,
    pub model: String,
    pub dialect: DecisionDialect,
    pub base_url: String,
    pub auth: Auth,
    pub headers: BTreeMap<String, String>,
    pub extra_body: Map<String, Value>,
    pub supports_images: bool,
    pub max_request_bytes: Option<u64>,
    pub timeout_secs: Option<f64>,
    pub connect_timeout_secs: Option<f64>,
    pub retry: RetryPolicy,
}

impl DecisionConfig {
    /// 共用供应商密钥时只继承密钥值，不能把聊天协议的认证头一起带过来。
    pub fn auth_for(dialect: DecisionDialect, source: &Auth) -> Auth {
        let key = match source {
            Auth::None => return Auth::None,
            Auth::Bearer(key) | Auth::Header { value: key, .. } => key.clone(),
        };
        if dialect == DecisionDialect::Google {
            Auth::Header {
                name: "x-goog-api-key".into(),
                value: key,
            }
        } else {
            Auth::Bearer(key)
        }
    }

    pub fn root_url(dialect: DecisionDialect, base_url: &str) -> String {
        if dialect == DecisionDialect::Google {
            normalize_gemini_base_url(base_url)
        } else {
            normalize_base_url(base_url)
        }
    }

    pub fn endpoint_url(&self) -> String {
        let path = match self.dialect {
            DecisionDialect::SystemOne | DecisionDialect::Sensenova | DecisionDialect::Vllm => {
                "systemone"
            }
            _ => "decisions",
        };
        format!("{}/{path}", Self::root_url(self.dialect, &self.base_url))
    }

    fn request_limit(&self) -> u64 {
        let limit = self
            .max_request_bytes
            .unwrap_or(crate::images::DEFAULT_MAX_REQUEST_BYTES as u64);
        match self.dialect {
            DecisionDialect::SystemOne | DecisionDialect::Sensenova => limit.min(32 * 1024 * 1024),
            _ => limit,
        }
    }
}

/// 固定的纯红 PNG 样例，满足 Jev 尺寸要求，不读取用户文件。
pub fn sample_image() -> Result<crate::ImageSource, LlmError> {
    use base64::{Engine, prelude::BASE64_STANDARD};
    let image = image::RgbImage::from_pixel(320, 320, image::Rgb([255, 0, 0]));
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|_| LlmError::Encode(t!("llm.decision.image").into_owned()))?;
    Ok(crate::ImageSource::Base64 {
        media_type: "image/png".into(),
        data: BASE64_STANDARD.encode(png.into_inner()),
    })
}

/// 成功 HTTP 响应可能计费，即使其中的答案不合规。
pub struct DecisionAttempt {
    pub answers: Result<BTreeMap<String, DecisionAnswer>, LlmError>,
    pub usage: Option<DecisionUsage>,
}

impl Client {
    /// 发送一批共享输入的问题。每次调用只请求一次；重试与并发配额由调用方协调。
    pub async fn decide(
        &self,
        cfg: &DecisionConfig,
        request: &DecisionRequest,
    ) -> Result<DecisionResponse, LlmError> {
        let attempt = self.decision_attempt(cfg, request).await?;
        Ok(DecisionResponse {
            answers: attempt.answers?,
            usage: attempt.usage,
        })
    }

    /// 仅执行一次传输，答案校验与请求用量分开交给调用方。
    pub async fn decision_attempt(
        &self,
        cfg: &DecisionConfig,
        request: &DecisionRequest,
    ) -> Result<DecisionAttempt, LlmError> {
        let body = encode::body(cfg, request)?;
        let url = reqwest::Url::parse(&cfg.endpoint_url())
            .map_err(|_| LlmError::Encode(t!("llm.decision.url").into_owned()))?;
        let context = RequestStage::Decision.model_context(&cfg.provider_id, &cfg.model, &url);
        let mut post = self
            .http_with_timeout(cfg.connect_timeout_secs, false)?
            .post(url);
        for (name, value) in &cfg.headers {
            match name.to_ascii_lowercase().as_str() {
                "content-type"
                | "content-length"
                | "transfer-encoding"
                | "host"
                | "typesafe-danger-zone-images"
                | "sensenova-danger-zone-images" => continue,
                "authorization" | "api-key" | "x-goog-api-key" | "x-api-key"
                    if cfg.auth != Auth::None =>
                {
                    continue;
                }
                _ => post = post.header(name, value),
            }
        }
        post = match DecisionConfig::auth_for(cfg.dialect, &cfg.auth) {
            Auth::None => post,
            Auth::Bearer(token) => post.bearer_auth(token),
            Auth::Header { name, value } => post.header(name, value),
        };
        if !request.images.is_empty() {
            post = match cfg.dialect {
                DecisionDialect::SystemOne => post.header("TypeSafe-Danger-Zone-Images", "true"),
                DecisionDialect::Sensenova => post.header("SenseNova-Danger-Zone-Images", "true"),
                _ => post,
            };
        }
        if let Some(seconds) = cfg.timeout_secs {
            let timeout = Duration::try_from_secs_f64(seconds).map_err(|error| {
                LlmError::Encode(t!("llm.err.timeout_cfg", error = error).into_owned())
            })?;
            post = post.timeout(timeout);
        }
        record_tx(body.len() as u64);
        let response = post
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| LlmError::from(e.without_url()).with_context(context.clone()))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            // 上游错误可能回显用户数据。只用于分类，不进入日志或退回设置页。
            let body = error_body(response, 64 * 1024).await;
            let mut kind = ApiErrorKind::from_status(status);
            if let Ok(error) = serde_json::from_slice::<Value>(&body) {
                kind = kind.refine(
                    error["error"]["code"].as_str(),
                    error["error"]["message"].as_str().unwrap_or_default(),
                );
            }
            let mut error = ApiError::new(Some(status), kind, format!("HTTP {status}"), "");
            error_metadata(&mut error, &headers);
            error.request_id = None;
            error.gateway_id = None;
            error.request = Some(context);
            return Err(LlmError::Api(Box::new(error)));
        }
        let bytes = read_body_with_limit(response, 8 * 1024 * 1024).await?;
        Ok(
            match decode::response(cfg.dialect, &request.questions, &bytes) {
                Ok(response) => DecisionAttempt {
                    answers: Ok(response.answers),
                    usage: response.usage,
                },
                Err(error) => DecisionAttempt {
                    answers: Err(error),
                    usage: decode::usage_only(&bytes),
                },
            },
        )
    }
}
