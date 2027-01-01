//! 视频工具只解析当前模型上下文里的用户附件，不能用路径或远端文件 ID 选取视频。
use std::sync::Arc;

use futures_util::future::BoxFuture;
use moc_llm::{ContentPart, EndpointStyle, Message, Protocol, Role, ToolDef, media::video};
use serde_json::Value;

use crate::{
    ResolvedModel,
    session::{entries::ToolEvidence, state::SessionState},
    tools::{Tier, Tool, ToolCtx, ToolError, ToolOutcome},
};

pub(super) fn supported(model: &ResolvedModel) -> bool {
    model.capabilities.video
        && model.llm.protocol == Protocol::OpenAiResponses
        && model.llm.endpoint == EndpointStyle::Default
}

pub(super) fn register(model: &ResolvedModel, tools: &mut Vec<Arc<dyn Tool>>) {
    if supported(model) {
        tools.push(Arc::new(VideoTool {
            llm: model.llm.clone(),
            audio: model.capabilities.audio,
        }));
    }
}

/// 用同一轮的可见消息识别附件，跳过冷归档中的非媒体消息。
pub(super) fn attachments(messages: &[Message]) -> impl Iterator<Item = &moc_llm::media::Media> {
    messages
        .iter()
        .filter(|m| m.role == Role::User && m.content.has_media())
        .flat_map(|m| m.content.iter())
        .filter_map(|part| match part {
            ContentPart::Media(media) if media.is_video() => Some(media.as_ref()),
            _ => None,
        })
}

/// 只给真实模型请求附回可见页；历史预览和脚本只能拿到回执，不能取到 base64。
pub(super) fn outputs(
    state: &SessionState,
    model: &ResolvedModel,
    messages: &[Message],
) -> video::VideoOutputs {
    let mut outputs = video::VideoOutputs::new();
    if !supported(model) {
        return outputs;
    }
    let sources: std::collections::HashSet<_> =
        attachments(messages).map(video::source_ref).collect();
    if sources.is_empty() {
        return outputs;
    }
    for i in state.context_start.max(state.media_start)..state.transcript.len() {
        let entry = &state.transcript[i];
        if let Some(tool) = &entry.tool
            && tool.status == moc_protocol::ToolStatus::Completed
            && entry.in_context()
            && let Some(ToolEvidence::VideoView(page)) =
                state.entries[state.log_index(i)].evidence()
            && sources.contains(page.source_ref())
            && (model.capabilities.audio || !page.has_audio())
        {
            outputs.insert(tool.tool_call_id.clone(), Arc::clone(page));
        }
    }
    outputs
}

struct VideoTool {
    llm: moc_llm::LlmConfig,
    audio: bool,
}

impl Tool for VideoTool {
    fn name(&self) -> &str {
        video::NAME
    }

    fn description(&self) -> &str {
        video::DESCRIPTION
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    // 与时钟一样随当前模型注册。视频结果必须由主循环直接交付，不能经脚本转成字符串。
    fn permitted_in(&self, _: moc_protocol::SessionEngine, _: crate::service::mode::Mode) -> bool {
        true
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> ToolDef {
        video::definition(self.audio)
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if ctx.nested {
                return Ok(ToolOutcome::failure(
                    "E_VIDEO",
                    "Call video_view directly, outside execute.",
                ));
            }
            let view = match video::VideoView::parse(args, self.audio) {
                Ok(view) => view,
                Err(reason) => return Ok(ToolOutcome::failure("E_ARGS", reason)),
            };
            let media = {
                let state = ctx.state.lock().await;
                let messages = crate::compact::replay::model_messages(&state, None, None);
                attachments(&messages)
                    .find(|media| view.matches(media))
                    .cloned()
            };
            let Some(media) = media else {
                return Ok(ToolOutcome::failure(
                    "E_VIDEO_SOURCE",
                    "No visible video attachment matches source_ref.",
                ));
            };
            let page = match ctx.core.client.video_view(&self.llm, &media, &view).await {
                Ok(page) => page,
                Err(error) => {
                    // 上游错误正文可能包含文件凭据，不能拼进模型回执。
                    let reason = match error.status() {
                        Some(404) => "HTTP 404: the gateway lacks POST /v1/video/view or the upload is unavailable.".into(),
                        Some(status) => format!("Remote video request failed (HTTP {status})."),
                        None => "Remote video request failed or returned an invalid page. Check gateway support for POST /v1/video/view.".into(),
                    };
                    return Ok(ToolOutcome::failure("E_VIDEO_VIEW", reason));
                }
            };
            let mut outcome = ToolOutcome::success(page.receipt());
            outcome.evidence = Some(Box::new(ToolEvidence::VideoView(Arc::new(page))));
            Ok(outcome)
        })
    }
}
