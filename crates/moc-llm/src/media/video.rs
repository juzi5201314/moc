//! Responses 视频附件：模型只传附件引用，文件 ID 和认证始终由上传客户端解析。
use super::{Media, UploadCache, mime, upload};
use crate::{
    ChatRequest, Client, EndpointStyle, LlmConfig, LlmError, Protocol, ToolDef,
    client::read_body_with_limit, config::normalize_base_url, error::RequestStage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

mod page;
pub use page::{VideoOutputs, VideoPage};

pub const NAME: &str = "video_view";
pub const DESCRIPTION: &str = "Inspect an uploaded video remotely. Copy source_ref from the attachment. Use modalities: [] for metadata. Start with sparse frames, then narrow the time range and increase fps for motion or resolution for text. To continue, pass next_cursor as cursor without changing other arguments. Do not use local video tools.";

pub fn source_ref(media: &Media) -> String {
    format!("video_{}", media.sha256)
}

pub(super) fn marker(media: &Media) -> Value {
    let text = format!(
        "[Uploaded video: source_ref={}. Use video_view to inspect this attachment.]",
        source_ref(media)
    );
    json!({"type":"input_text", "text":text})
}

pub fn definition(audio: bool) -> ToolDef {
    let side = json!({"type":"integer", "minimum":16, "maximum":2048});
    let modalities = if audio {
        json!(["frames", "audio"])
    } else {
        json!(["frames"])
    };
    ToolDef::new(NAME, json!({
        "type":"object", "additionalProperties":false, "required":["source_ref"],
        "properties": {
            "source_ref":{"type":"string","pattern":"^video_[a-f0-9]{64}$"},
            "start":{"type":"number","minimum":0,"description":"Inclusive start in seconds (default 0)."},
            "end":{"type":"number","exclusiveMinimum":0,"description":"Exclusive end in seconds, at most 10800 seconds after start."},
            "fps":{"type":"number","exclusiveMinimum":0,"maximum":60,"default":1},
            "resolution":{"description":"Maximum short side in pixels (default 360), or exact output size.",
                "anyOf":[side, {"type":"object","additionalProperties":false,
                    "properties":{"width":side,"height":side},"required":["width","height"]}]},
            "modalities":{"type":"array","items":{"type":"string","enum":modalities},
                "uniqueItems":true,"default":["frames"]},
            "cursor":{"type":"string","minLength":1,"maxLength":96}
        }
    })).with_description(DESCRIPTION)
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum Resolution {
    Short(u16),
    Exact { width: u16, height: u16 },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VideoView {
    #[serde(skip_serializing)]
    source_ref: String,
    #[serde(default)]
    start: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<Resolution>,
    #[serde(default = "frames")]
    modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

fn frames() -> Vec<String> {
    vec!["frames".into()]
}

fn valid_cursor(cursor: &str) -> bool {
    (1..=96).contains(&cursor.chars().count()) && !cursor.chars().any(char::is_control)
}

impl VideoView {
    pub fn parse(args: Value, audio: bool) -> Result<Self, &'static str> {
        let view: Self =
            serde_json::from_value(args).map_err(|_| "Invalid video_view arguments.")?;
        if !view.source_ref.strip_prefix("video_").is_some_and(|id| {
            id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
            return Err("Copy the exact source_ref from an uploaded video attachment.");
        }
        if view.start < 0.0
            || view
                .end
                .is_some_and(|end| end <= view.start || end - view.start > 10800.0)
        {
            return Err("Use 0 <= start < end, with a window of at most 10800 seconds.");
        }
        if view.fps.is_some_and(|n| n <= 0.0 || n > 60.0) {
            return Err("Use 0 < fps <= 60.");
        }
        let valid = |n| (16..=2048).contains(&n);
        let valid_resolution = match view.resolution {
            None => true,
            Some(Resolution::Short(n)) => valid(n),
            Some(Resolution::Exact { width, height }) => valid(width) && valid(height),
        };
        if !valid_resolution {
            return Err("Use 16 to 2048 pixels per dimension.");
        }
        if view.modalities.len() > 2
            || view.modalities.windows(2).any(|pair| pair[0] == pair[1])
            || view
                .modalities
                .iter()
                .any(|m| m != "frames" && !(audio && m == "audio"))
        {
            return Err("Request each supported modality at most once, or [] for metadata.");
        }
        if view.cursor.as_deref().is_some_and(|c| !valid_cursor(c)) {
            return Err("Copy next_cursor from the preceding page.");
        }
        Ok(view)
    }

    pub fn matches(&self, media: &Media) -> bool {
        media.is_video() && self.source_ref.strip_prefix("video_") == Some(media.sha256.as_str())
    }
}

impl UploadCache {
    pub(crate) async fn view(
        &self,
        client: &Client,
        cfg: &LlmConfig,
        media: &Media,
        view: &VideoView,
    ) -> Result<VideoPage, LlmError> {
        if cfg.protocol != Protocol::OpenAiResponses
            || cfg.endpoint != EndpointStyle::Default
            || !view.matches(media)
            || !(1..=super::MAX_BYTES).contains(&media.size)
        {
            return Err(LlmError::Encode("当前请求没有可读取的视频附件".into()));
        }
        let mime = mime(Path::new(&media.path)).expect("已识别视频类型");
        let headers = crate::codec::common_headers(cfg, &ChatRequest::default()).into_vec();
        // 恢复会话时上传缓存可能已失效，仍须校验原始附件并遵守同一并发上限。
        let _permit = super::WORKERS.acquire().await.expect("媒体并发门不会关闭");
        let id = self.uploaded_id(client, cfg, &headers, mime, media).await?;
        let mut body = json!(view);
        body["model"] = json!(cfg.model);
        body["file_id"] = json!(id);
        let body = serde_json::to_vec(&body).expect("视频参数可序列化");
        let url = format!("{}/video/view", normalize_base_url(&cfg.base_url));
        let request = upload::authorize(client.http_for(cfg)?.post(url), &headers)
            .timeout(Duration::from_secs(120))
            .header("content-type", "application/json");
        crate::record_tx(body.len() as u64);
        let stage = RequestStage::VideoView;
        let response = upload::checked(cfg, stage, request.body(body)).await?;
        let context = stage.context(cfg, response.url());
        let bytes = read_body_with_limit(response, 16 * 1024 * 1024)
            .await
            .map_err(|e| e.with_context(context.clone()))?;
        VideoPage::decode(&bytes, view, &id).map_err(|e| e.with_context(context))
    }
}
