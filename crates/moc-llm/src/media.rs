//! 音视频只在请求准备阶段解析成线上内容，历史和上下文检查均不触发上传。
use crate::{ChatRequest, Client, ContentPart, EndpointStyle, LlmConfig, LlmError, Protocol, Role};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt,
    sync::{Mutex, OnceCell},
};

#[cfg(test)]
mod tests;
mod upload;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Media {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(skip)]
    prepared: Option<Arc<Value>>,
}

pub fn mime(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => "video/mp4",
            "mov" => "video/quicktime",
            "webm" => "video/webm",
            "mpeg" | "mpg" => "video/mpeg",
            "avi" => "video/avi",
            "mp3" => "audio/mpeg",
            "wav" => "audio/wav",
            "m4a" => "audio/mp4",
            "ogg" | "oga" => "audio/ogg",
            "flac" => "audio/flac",
            "aac" => "audio/aac",
            _ => return None,
        },
    )
}

const MAX_BYTES: u64 = 512 * 1024 * 1024;

impl Media {
    pub async fn local(path: &Path, size: u64) -> Result<Self, LlmError> {
        if size == 0 || size > MAX_BYTES {
            return Err(LlmError::Encode(format!(
                "音视频文件为空或超过 512 MiB：{}",
                path.display()
            )));
        }
        let path = path.display().to_string();
        let mut input = tokio::fs::File::open(&path)
            .await
            .map_err(io_error)?
            .take(size + 1);
        let mut buf = vec![0; 128 * 1024];
        let mut hash = Sha256::new();
        loop {
            let n = input.read(&mut buf).await.map_err(io_error)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        if input.limit() != 1 {
            return Err(LlmError::Encode(format!(
                "媒体文件读取期间大小变更：{path}"
            )));
        }
        Ok(Self {
            path,
            size,
            sha256: format!("{:x}", hash.finalize()),
            prepared: None,
        })
    }

    pub fn is_video(&self) -> bool {
        mime(Path::new(&self.path)).is_some_and(|m| m.starts_with("video/"))
    }

    pub(crate) fn block(&self) -> Value {
        self.prepared
            .as_deref()
            .cloned()
            .unwrap_or_else(|| json!({"type":"local_media", "path":self.path,"bytes":self.size}))
    }

    async fn bytes(&self) -> Result<Vec<u8>, LlmError> {
        let mut bytes = Vec::with_capacity(self.size as usize + 1);
        tokio::fs::File::open(&self.path)
            .await
            .map_err(io_error)?
            .take(self.size + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(io_error)?;
        if bytes.len() as u64 != self.size || format!("{:x}", Sha256::digest(&bytes)) != self.sha256
        {
            return Err(LlmError::Encode(format!(
                "媒体文件已变更，请重新添加：{}",
                self.path
            )));
        }
        Ok(bytes)
    }
}

fn io_error(error: std::io::Error) -> LlmError {
    LlmError::Encode(format!("读取媒体文件失败：{error}"))
}

// 同一客户端内并发重放共用一次上传。只缓存短期文件引用，不缓存原文、鉴权头或内联数据。
type Upload = Arc<OnceCell<(Instant, String)>>;
#[derive(Default, Debug)]
pub(crate) struct UploadCache(Mutex<HashMap<[u8; 32], Upload>>);

impl UploadCache {
    async fn uploaded_id(
        &self,
        client: &Client,
        cfg: &LlmConfig,
        headers: &[(String, String)],
        mime: &str,
        media: &Media,
    ) -> Result<String, LlmError> {
        let key: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(&cfg.base_url, cfg.protocol, headers, mime, &media.sha256))
                .unwrap(),
        )
        .into();
        let cell = {
            let mut cache = self.0.lock().await;
            cache.retain(|_, cell| match cell.get() {
                Some((when, _)) => when.elapsed() < Duration::from_secs(23 * 3600),
                None => Arc::strong_count(cell) > 1,
            });
            if cache.len() >= 256
                && !cache.contains_key(&key)
                && let Some(oldest) = cache
                    .iter()
                    .filter_map(|(k, c)| c.get().map(|(t, _)| (*k, *t)))
                    .min_by_key(|(_, t)| *t)
            {
                cache.remove(&oldest.0);
            }
            cache.entry(key).or_default().clone()
        };
        let (_, id) = cell
            .get_or_try_init(|| async {
                let id = upload::send(client, cfg, headers, mime, media).await?;
                Ok::<_, LlmError>((Instant::now(), id))
            })
            .await?;
        Ok(id.clone())
    }
    pub async fn prepare(
        &self,
        client: &Client,
        cfg: &LlmConfig,
        req: &mut ChatRequest,
    ) -> Result<(), LlmError> {
        let mut locations = Vec::new();
        for (i, message) in req
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == Role::User && m.content.has_media())
        {
            message.content.with_parts(|parts| {
                for (j, part) in parts.iter().enumerate() {
                    if matches!(part, ContentPart::Media(_)) {
                        locations.push((i, j));
                    }
                }
            });
        }
        if locations.is_empty() {
            return Ok(());
        }
        // 限制原始媒体的峰值内存，不占用普通请求的图片预处理许可。
        static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let _permit = WORKERS.acquire().await.expect("媒体并发门不会关闭");
        let max = req
            .options
            .max_request_bytes
            .unwrap_or(crate::images::DEFAULT_MAX_REQUEST_BYTES as u64);
        // 内联最多使用半数预算，预留图片、历史、工具及 JSON 封套的空间。
        let mut inline = (max / 2).min(16 * 1024 * 1024);
        let headers = crate::codec::common_headers(cfg, req).into_vec();
        let mut remaining = max;
        for (i, j) in locations {
            let ContentPart::Media(media) = &mut req.messages[i].content[j] else {
                unreachable!()
            };
            let mime = mime(Path::new(&media.path))
                .ok_or_else(|| LlmError::Encode("无法识别音视频格式".into()))?;
            let video = media.is_video();
            let limit = if cfg.protocol == Protocol::OpenAiResponses && !video {
                100 * 1024 * 1024
            } else {
                MAX_BYTES
            };
            if media.size == 0 || media.size > limit {
                return Err(LlmError::Encode(format!(
                    "音视频大小须在 1 到 {limit} 字节之间"
                )));
            }
            let encoded_size = media.size.div_ceil(3) * 4;
            let block = match cfg.protocol {
                Protocol::OpenAiChat
                    if matches!(mime, "audio/mpeg" | "audio/wav") && encoded_size <= remaining =>
                {
                    remaining -= encoded_size;
                    let format = if mime == "audio/mpeg" { "mp3" } else { "wav" };
                    json!({"type":"input_audio","input_audio":{"data": STANDARD.encode(media.bytes().await?),"format":format}})
                }
                Protocol::GeminiGenerateContent
                    if encoded_size <= inline
                        || matches!(cfg.endpoint, EndpointStyle::VertexAi { .. })
                            && encoded_size <= remaining =>
                {
                    inline = inline.saturating_sub(encoded_size);
                    remaining -= encoded_size;
                    json!({"inlineData":{"mimeType":mime,"data":STANDARD.encode(media.bytes().await?)}})
                }
                Protocol::OpenAiResponses if !video && encoded_size <= inline => {
                    inline -= encoded_size;
                    let url = format!(
                        "data:{mime};base64,{}",
                        STANDARD.encode(media.bytes().await?)
                    );
                    json!({"type":"input_audio","audio_url":url})
                }
                Protocol::GeminiGenerateContent | Protocol::OpenAiResponses
                    if cfg.endpoint == EndpointStyle::Default =>
                {
                    let id = self.uploaded_id(client, cfg, &headers, mime, media).await?;
                    if cfg.protocol == Protocol::GeminiGenerateContent {
                        json!({"fileData":{"mimeType":mime,"fileUri":id}})
                    } else if video {
                        json!({"type":"input_video_reference","execution":"server","file_id":id})
                    } else {
                        json!({"type":"input_audio","file_id":id})
                    }
                }
                _ => {
                    return Err(LlmError::Encode(format!(
                        "当前协议或请求大小限制不支持 {mime} 输入"
                    )));
                }
            };
            media.prepared = Some(Arc::new(block));
        }
        Ok(())
    }
}
