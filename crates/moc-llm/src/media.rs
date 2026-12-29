//! 音视频只在请求准备阶段解析成线上内容，历史和上下文检查均不触发上传。
use crate::{ChatRequest, Client, ContentPart, EndpointStyle, LlmConfig, LlmError, Protocol, Role};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::FutureExt;
pub use moc_llm_types::{Media, mime};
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
mod video;
pub use video::VideoReadUsage;

const MAX_BYTES: u64 = 512 * 1024 * 1024;

/// 记录本地媒体的大小和摘要，实际发送前重新校验。
pub async fn local(path: &Path, size: u64) -> Result<Media, LlmError> {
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
    Ok(Media {
        path,
        size,
        sha256: format!("{:x}", hash.finalize()),
    })
}

async fn bytes(media: &Media) -> Result<Vec<u8>, LlmError> {
    let mut bytes = Vec::with_capacity(media.size as usize + 1);
    tokio::fs::File::open(&media.path)
        .await
        .map_err(io_error)?
        .take(media.size + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(io_error)?;
    if bytes.len() as u64 != media.size || format!("{:x}", Sha256::digest(&bytes)) != media.sha256 {
        return Err(LlmError::Encode(format!(
            "媒体文件已变更，请重新添加：{}",
            media.path
        )));
    }
    Ok(bytes)
}

fn io_error(error: std::io::Error) -> LlmError {
    LlmError::Encode(format!("读取媒体文件失败：{error}"))
}

/// 上传凭据和内联数据只属于本次请求，绝不写回消息或归档。图片降级重编码不改变媒体顺序。
#[derive(Default)]
pub(crate) struct PreparedMedia {
    blocks: Vec<(Media, Value)>,
    pub(crate) video_reads: Vec<VideoReadUsage>,
}

#[derive(Clone, Copy)]
pub(crate) enum Blocks<'a> {
    Preview,
    Wire(&'a [(Media, Value)]),
}

impl PreparedMedia {
    pub(crate) fn blocks(&self) -> Blocks<'_> {
        Blocks::Wire(&self.blocks)
    }
}

impl Blocks<'_> {
    pub(crate) fn next(&self, media: &Media) -> Result<Value, LlmError> {
        match self {
            Self::Preview => {
                Ok(json!({"type":"local_media", "path":media.path,"bytes":media.size}))
            }
            Self::Wire(blocks) => blocks
                .iter()
                .find(|(expected, _)| expected == media)
                .map(|(_, block)| block.clone())
                .ok_or_else(|| LlmError::Encode("请求中的音视频未准备".into())),
        }
    }
}

// 同一客户端的并发重放共用文件引用或分析结果。缓存键仅保留摘要。
type Entry = Arc<OnceCell<(Instant, String)>>;
#[derive(Default)]
pub(crate) struct UploadCache(Mutex<HashMap<[u8; 32], Entry>>);

impl std::fmt::Debug for UploadCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadCache").finish_non_exhaustive()
    }
}

impl UploadCache {
    async fn entry(&self, key: [u8; 32]) -> Entry {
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
    }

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
        let cell = self.entry(key).await;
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
    ) -> Result<PreparedMedia, LlmError> {
        let mut attachments = Vec::new();
        for (index, message) in req.messages.iter().enumerate() {
            if message.role != Role::User || !message.content.has_media() {
                continue;
            }
            message.content.with_parts(|parts| {
                let mut prompt = None;
                for (part_index, part) in parts.iter().enumerate() {
                    if let ContentPart::Media(media) = part {
                        let read = (cfg.protocol == Protocol::OpenAiResponses && media.is_video())
                            .then(|| prompt.get_or_insert_with(|| video::prompt(parts)).clone());
                        attachments.push((index, part_index, media.as_ref().clone(), read));
                    }
                }
            });
        }
        if attachments.is_empty() {
            return Ok(PreparedMedia::default());
        }
        // 限制原始媒体的峰值内存，不占用普通请求的图片预处理许可。
        static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let max = req
            .options
            .max_request_bytes
            .unwrap_or(crate::images::DEFAULT_MAX_REQUEST_BYTES as u64);
        // 内联最多使用半数预算，预留图片、历史、工具及 JSON 封套的空间。
        let mut inline = (max / 2).min(16 * 1024 * 1024);
        let headers = crate::codec::common_headers(cfg, req).into_vec();
        let mut remaining = max;
        let mut prepared = PreparedMedia::default();
        for (index, part_index, media, read) in attachments {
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
            let permit = WORKERS.acquire().await.expect("媒体并发门不会关闭");
            let block = match cfg.protocol {
                Protocol::OpenAiChat
                    if matches!(mime, "audio/mpeg" | "audio/wav") && encoded_size <= remaining =>
                {
                    remaining -= encoded_size;
                    let format = if mime == "audio/mpeg" { "mp3" } else { "wav" };
                    json!({"type":"input_audio","input_audio":{"data": STANDARD.encode(bytes(&media).await?),"format":format}})
                }
                Protocol::GeminiGenerateContent
                    if encoded_size <= inline
                        || matches!(cfg.endpoint, EndpointStyle::VertexAi { .. })
                            && encoded_size <= remaining =>
                {
                    inline = inline.saturating_sub(encoded_size);
                    remaining -= encoded_size;
                    json!({"inlineData":{"mimeType":mime,"data":STANDARD.encode(bytes(&media).await?)}})
                }
                Protocol::OpenAiResponses if !video && encoded_size <= inline => {
                    inline -= encoded_size;
                    let url = format!(
                        "data:{mime};base64,{}",
                        STANDARD.encode(bytes(&media).await?)
                    );
                    json!({"type":"input_audio","audio_url":url})
                }
                Protocol::GeminiGenerateContent | Protocol::OpenAiResponses
                    if cfg.endpoint == EndpointStyle::Default =>
                {
                    let id = self
                        .uploaded_id(client, cfg, &headers, mime, &media)
                        .await?;
                    if cfg.protocol == Protocol::GeminiGenerateContent {
                        json!({"fileData":{"mimeType":mime,"fileUri":id}})
                    } else if let Some(prompt) = read {
                        drop(permit);
                        // 隔离非流式推理的异步状态，避免所有主请求都携带一份子请求状态机。
                        let text = self
                            .read_video(client, cfg, req, &id, &prompt, &mut prepared.video_reads)
                            .boxed()
                            .await?;
                        req.messages[index].content[part_index] = ContentPart::Text(text);
                        continue;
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
            prepared.blocks.push((media, block));
        }
        Ok(prepared)
    }
}
