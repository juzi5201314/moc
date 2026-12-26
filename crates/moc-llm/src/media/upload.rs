//! 只把凭据发送给配置的供应商；Gemini 的上传地址本身携带临时授权。
use super::Media;
use crate::{
    Client, LlmConfig, LlmError, Protocol,
    client::read_body_with_limit,
    config::{normalize_base_url, normalize_gemini_base_url},
    error::RequestStage,
};
use reqwest::{RequestBuilder, Response, multipart};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

async fn checked(
    cfg: &LlmConfig,
    stage: RequestStage,
    request: RequestBuilder,
) -> Result<Response, LlmError> {
    let response = request
        .send()
        .await
        .map_err(|e| LlmError::Transport(stage.transport(cfg, e)))?;
    if !response.status().is_success() {
        return Err(LlmError::Api(Box::new(
            stage.http_error(cfg, response).await,
        )));
    }
    Ok(response)
}

async fn json_body(
    cfg: &LlmConfig,
    stage: RequestStage,
    request: RequestBuilder,
) -> Result<Value, LlmError> {
    let response = checked(cfg, stage, request).await?;
    let context = stage.context(cfg, response.url());
    let body = read_body_with_limit(response, 1024 * 1024)
        .await
        .map_err(|error| error.with_context(context.clone()))?;
    serde_json::from_slice(&body)
        .map_err(|e| LlmError::Encode(format!("文件服务响应无效：{e}{context}")))
}

fn field<'a>(obj: &'a Value, key: &str) -> Result<&'a str, LlmError> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LlmError::Encode(format!("文件服务未返回 {key}")))
}

pub(super) async fn send(
    client: &Client,
    cfg: &LlmConfig,
    headers: &[(String, String)],
    mime: &str,
    media: &Media,
) -> Result<String, LlmError> {
    let http = client.http_for(cfg)?;
    let authorize = |mut request: RequestBuilder| {
        for (name, value) in headers {
            if !matches!(name.as_str(), "content-type" | "content-length" | "accept") {
                request = request.header(name, value);
            }
        }
        request
    };
    let bytes = super::bytes(media).await?;
    let extension = Path::new(&media.path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let name = format!("media.{extension}");
    tokio::time::timeout(Duration::from_secs(300), async {
        if cfg.protocol == Protocol::OpenAiResponses {
            let url = format!("{}/files", normalize_base_url(&cfg.base_url));
            let file = multipart::Part::bytes(bytes)
                .file_name(name)
                .mime_str(mime)?;
            let form = multipart::Form::new()
                .text("purpose", "user_data")
                .text("expires_after[anchor]", "created_at")
                .text("expires_after[seconds]", "86400")
                .part("file", file);
            crate::record_tx(media.size);
            let stage = if media.is_video() {
                RequestStage::VideoUpload
            } else {
                RequestStage::AudioUpload
            };
            let obj = json_body(cfg, stage, authorize(http.post(url)).multipart(form)).await?;
            return Ok(field(&obj, "id")?.to_owned());
        }
        let base = normalize_gemini_base_url(&cfg.base_url);
        let (root, version) = base
            .rsplit_once('/')
            .ok_or_else(|| LlmError::Encode("无效的 Gemini 地址".into()))?;
        let url = format!("{root}/upload/{version}/files");
        let response = checked(
            cfg,
            RequestStage::StartUpload,
            authorize(http.post(&url))
                .header("x-goog-upload-protocol", "resumable")
                .header("x-goog-upload-command", "start")
                .header("x-goog-upload-header-content-length", media.size)
                .header("x-goog-upload-header-content-type", mime)
                .json(&json!({"file":{"display_name":name}})),
        )
        .await?;
        let target = response
            .headers()
            .get("x-goog-upload-url")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| reqwest::Url::parse(s).ok())
            .filter(|u| u.origin() == response.url().origin())
            .ok_or_else(|| LlmError::Encode("Gemini 未返回同源上传地址".into()))?;
        crate::record_tx(media.size);
        let mut file = json_body(
            cfg,
            RequestStage::FinishUpload,
            http.post(target)
                .header("x-goog-upload-offset", "0")
                .header("x-goog-upload-command", "upload, finalize")
                .body(bytes),
        )
        .await?["file"]
            .take();
        while file["state"] == "PROCESSING" {
            let name = field(&file, "name")?;
            tokio::time::sleep(Duration::from_secs(2)).await;
            file = json_body(
                cfg,
                RequestStage::FileStatus,
                authorize(http.get(format!("{base}/{name}"))),
            )
            .await?;
        }
        if file["state"] != "ACTIVE" {
            return Err(LlmError::Encode(format!(
                "Gemini 媒体处理失败：{}",
                file["state"]
            )));
        }
        Ok(field(&file, "uri")?.to_owned())
    })
    .await
    .map_err(|_| LlmError::Encode("等待媒体上传或处理超时".into()))?
}
