use std::path::Path;

use serde::{Deserialize, Serialize};

// 历史只保存本地媒体的身份，发送前由供应商层复核内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Media {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

impl Media {
    pub fn is_video(&self) -> bool {
        mime(Path::new(&self.path)).is_some_and(|m| m.starts_with("video/"))
    }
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
