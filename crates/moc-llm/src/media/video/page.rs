//! 一页远程读取结果按原顺序保留时间戳、画面与声音，不把媒体拼进工具回执文本。
use super::{VideoView, valid_cursor};
use crate::LlmError;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub type VideoOutputs = HashMap<String, Arc<VideoPage>>;

#[derive(Deserialize)]
struct Response {
    content: Vec<Block>,
    next_cursor: Option<String>,
    #[serde(default, rename = "isError")]
    is_error: bool,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Block {
    Text {
        text: String,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime: String,
        data: String,
    },
    Audio {
        #[serde(rename = "mimeType")]
        mime: String,
        data: String,
    },
}

/// 会话内部证据，不包含上游文件 ID、请求头或下载地址。
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPage {
    source_ref: String,
    content: Vec<Block>,
}

impl std::fmt::Debug for VideoPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoPage")
            .field("blocks", &self.content.len())
            .finish()
    }
}

impl VideoPage {
    pub(super) fn decode(bytes: &[u8], view: &VideoView, file_id: &str) -> Result<Self, LlmError> {
        let invalid = || LlmError::Decode {
            message: "远程视频页缺少请求的媒体或格式无效".into(),
            body: None,
        };
        let Response {
            mut content,
            next_cursor,
            is_error,
        } = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if is_error || content.is_empty() || content.len() > 256 {
            return Err(invalid());
        }
        let mut media = false;
        let mut text_bytes = 0;
        for block in &content {
            let (kind, data) = match block {
                Block::Text { text } => {
                    if text.trim().is_empty()
                        || text.contains(file_id)
                        || text.contains("sediment://")
                    {
                        return Err(invalid());
                    }
                    text_bytes += text.len();
                    continue;
                }
                Block::Image { mime, data }
                    if matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/webp") =>
                {
                    ("frames", data)
                }
                Block::Audio { mime, data }
                    if matches!(
                        mime.as_str(),
                        "audio/wav"
                            | "audio/mpeg"
                            | "audio/mp4"
                            | "audio/ogg"
                            | "audio/webm"
                            | "audio/flac"
                    ) =>
                {
                    ("audio", data)
                }
                _ => return Err(invalid()),
            };
            if !view.modalities.iter().any(|m| m == kind)
                || data.is_empty()
                || STANDARD.decode(data).is_err()
            {
                return Err(invalid());
            }
            media = true;
        }
        if text_bytes > 64 * 1024 || (!media && (!view.modalities.is_empty() || text_bytes == 0)) {
            return Err(invalid());
        }
        if let Some(cursor) = next_cursor {
            if !valid_cursor(&cursor)
                || view.cursor.as_ref() == Some(&cursor)
                || cursor.contains(file_id)
            {
                return Err(invalid());
            }
            content.push(Block::Text {
                text: json!({"next_cursor":cursor}).to_string(),
            });
        }
        Ok(Self {
            source_ref: view.source_ref.clone(),
            content,
        })
    }

    pub fn source_ref(&self) -> &str {
        &self.source_ref
    }

    pub fn has_audio(&self) -> bool {
        self.content
            .iter()
            .any(|block| matches!(block, Block::Audio { .. }))
    }

    pub fn receipt(&self) -> String {
        let mut frames = 0;
        let mut audio = 0;
        for block in &self.content {
            match block {
                Block::Image { .. } => frames += 1,
                Block::Audio { .. } => audio += 1,
                Block::Text { .. } => {}
            }
        }
        format!("Video page: {frames} frame(s), {audio} audio block(s).")
    }

    pub(crate) fn output(&self) -> Value {
        Value::Array(self.content.iter().map(|block| match block {
            Block::Text { text } => json!({"type":"input_text", "text":text}),
            Block::Image { mime, data } => json!({"type":"input_image", "image_url":format!("data:{mime};base64,{data}")}),
            Block::Audio { mime, data } => json!({"type":"input_audio", "audio_url":format!("data:{mime};base64,{data}")}),
        }).collect())
    }
}
