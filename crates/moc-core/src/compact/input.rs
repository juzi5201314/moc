//! 摘要输入与压缩后的保留边界无关。先原样借用主模型视图；只有实际容量拒绝才创建有损副本。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use moc_llm::{ContentPart, Message, Role};
use moc_protocol::ToolStatus;
use tokio_util::sync::CancellationToken;

use super::sample::Sampler;
use super::{TokenCounter, replay};
use crate::ResolvedModel;
use crate::error::CoreError;
use crate::session::state::SessionState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Full,
    /// 上游按输入加输出上限校验时，先让出输出预留，不改任何一条消息。
    LessOutput,
    Tools,
    Recent,
    Essentials,
}

pub(super) struct SummaryView<'a> {
    pub messages: Cow<'a, [Message]>,
    pub stage: Stage,
    pub omitted: usize,
    /// 容量换档也会发起新请求，与检查点质量修复分开计数。
    pub requests: u32,
}

impl<'a> SummaryView<'a> {
    pub fn new(messages: &'a [Message]) -> Self {
        Self {
            messages: Cow::Borrowed(messages),
            stage: Stage::Full,
            omitted: 0,
            requests: 0,
        }
    }

    /// 容量换档与质量修复分别有界。修复复用已经被上游接受的输入，不重试已拒绝的长前缀。
    pub async fn sample(
        &mut self,
        sampler: &Sampler<'_>,
        state: &SessionState,
        cancel: &CancellationToken,
        prompt: &str,
        output: u32,
    ) -> Result<String, CoreError> {
        loop {
            let prompt = if matches!(self.stage, Stage::Full | Stage::LessOutput) {
                Cow::Borrowed(prompt)
            } else {
                Cow::Owned(format!(
                    "{prompt}\nInput reduced after a capacity rejection; {} earlier user turns omitted. Excerpts and missing results do not establish success or failure. Consult history://transcript for exact details.",
                    self.omitted
                ))
            };
            let limit = if self.stage == Stage::Full {
                output
            } else {
                output.min(8192)
            };
            self.requests += 1;
            match sampler
                .sample(cancel, &self.messages, &prompt, Some(limit))
                .await
            {
                Err(CoreError::Llm(error)) if error.is_capacity_error() => {
                    if self.stage == Stage::Full
                        && output > 8192
                        && error
                            .api_error()
                            .is_some_and(|api| api.kind == moc_llm::ApiErrorKind::ContextLength)
                    {
                        self.stage = Stage::LessOutput;
                        tracing::info!(session = %state.session.id, output, "摘要超窗，先缩小输出上限并保留完整历史");
                        continue;
                    }
                    if !self.reduce(state, sampler.model) {
                        return Err(error.into());
                    }
                }
                result => return result,
            }
        }
    }

    /// 只按上一次被拒绝的实际视图缩小，不把用户配置的触发窗口当作供应商的硬上限。
    pub fn reduce(&mut self, state: &SessionState, model: &ResolvedModel) -> bool {
        let counter = TokenCounter::for_model(model);
        let before = counter.messages_tokens(&self.messages);
        loop {
            let (messages, omitted) = match self.stage {
                Stage::Full | Stage::LessOutput => {
                    self.stage = Stage::Tools;
                    (project_tools(&self.messages, state), 0)
                }
                Stage::Tools | Stage::Recent => {
                    // 先缩短旧观察、清理媒体，再按整轮取最近历史。最后一档允许缩短前版摘要和计划。
                    let last = self.stage == Stage::Recent;
                    self.stage = if last {
                        Stage::Essentials
                    } else {
                        Stage::Recent
                    };
                    let budget = if last { before / 3 } else { before * 3 / 4 };
                    let mut projected = text_view(&self.messages, model);
                    let split = replay::synthetic_messages(state, None)
                        .len()
                        .min(projected.len());
                    let prefix_cost = counter.messages_tokens(&projected[..split]);
                    // 无论前版摘要多长，也要为末次请求和答复留位置。
                    if split > 0 && (last || prefix_cost > budget / 2) {
                        let share = budget / 2 / split as u64;
                        for message in &mut projected[..split] {
                            if counter.message_tokens(message) > share {
                                message.content =
                                    vec![ContentPart::Text(super::grok_build::fit::excerpt(
                                        &message.text(),
                                        share,
                                        counter,
                                    ))]
                                    .into();
                            }
                        }
                    }
                    let (prefix, history) = projected.split_at(split);
                    let fitted = super::grok_build::fit::fit(prefix, history, budget, counter);
                    if !history.is_empty() && fitted.0.len() == prefix.len() {
                        continue;
                    }
                    fitted
                }
                Stage::Essentials => return false,
            };
            let after = counter.messages_tokens(&messages);
            if messages.is_empty() || after >= before {
                continue;
            }
            self.omitted += omitted;
            self.messages = Cow::Owned(messages);
            tracing::info!(session = %state.session.id, stage = ?self.stage, before, after,
                omitted_prompts = self.omitted, "摘要输入超限，缩小请求视图");
            return true;
        }
    }
}

/// 摘要容量降档与压后回放共用同一参数裁剪规则。只替换正文，保留调用 ID、目标和其他字段。
pub(super) fn omit_body(call: &moc_llm::ToolCall, source: &str, entry: &str) -> Option<String> {
    let field = match call.name.as_str() {
        "write" => "content",
        "execute" => "code",
        _ => return None,
    };
    if call.arguments.len() <= 1024 {
        return None;
    }
    let mut args = call.arguments_json().ok()?;
    let body = args.get_mut(field)?;
    if body.as_str()?.len() <= 1024 {
        return None;
    }
    *body = format!("[omitted; {source} entry {entry}]").into();
    Some(args.to_string())
}
/// 只折叠已成功的旧调用；包含失败子步骤的 execute、用户选择和最新工具组不在此档丢失。
fn project_tools(messages: &[Message], state: &SessionState) -> Vec<Message> {
    let mut projected = messages.to_vec();
    let end = messages
        .iter()
        .rposition(|m| matches!(m.role, Role::Assistant | Role::User))
        .unwrap_or(0);
    let mut completed = HashSet::new();
    for message in &messages[..end] {
        if message.role == Role::Tool {
            message.content.with_parts(|parts| {
                for part in parts {
                    if let ContentPart::ToolResult(result) = part
                        && !result.is_error
                    {
                        completed.insert(result.tool_call_id.clone());
                    }
                }
            });
        }
    }
    let mut ids = HashMap::new();
    for entry in state
        .transcript
        .iter()
        .skip(replay::visible_history_start(state))
    {
        for id in entry.message.content.tool_call_ids() {
            if completed.contains(id)
                && state
                    .children_of(id)
                    .all(|c| c.status == ToolStatus::Completed)
            {
                ids.insert(id, entry.id.as_str());
            }
        }
    }
    let mut protected = HashSet::new();
    for message in &mut projected[..end] {
        if !matches!(message.role, Role::Assistant | Role::Tool) {
            continue;
        }
        let needs_edit = message.content.with_parts(|parts| {
            parts.iter().any(|p| match p {
                ContentPart::ToolCall(c) if c.name == "ask" => true,
                ContentPart::ToolCall(c) => {
                    matches!(c.name.as_str(), "write" | "execute")
                        && c.arguments.len() > 1024
                        && ids.contains_key(c.id.as_str())
                }
                ContentPart::ToolResult(r) => {
                    r.content.len() > 4096
                        && ids.contains_key(r.tool_call_id.as_str())
                        && !protected.contains(&r.tool_call_id)
                }
                _ => false,
            })
        });
        if !needs_edit {
            continue;
        }
        for part in &mut message.content {
            match part {
                ContentPart::ToolCall(call) if call.name == "ask" => {
                    protected.insert(call.id.clone());
                }
                ContentPart::ToolCall(call) if call.arguments.len() > 1024 => {
                    let Some(id) = ids.get(call.id.as_str()) else {
                        continue;
                    };
                    if let Some(args) = omit_body(call, "history://transcript", id) {
                        call.arguments = args;
                    }
                }
                ContentPart::ToolResult(result)
                    if result.content.len() > 4096
                        && ids.contains_key(result.tool_call_id.as_str())
                        && !protected.contains(&result.tool_call_id) =>
                {
                    result.content =
                        super::shake::trim_text(&result.content, 256, 256, "history://transcript");
                }
                _ => {}
            }
        }
    }
    projected
}

/// 仅在工具载荷精简仍不足时去掉附件和旧思考；供应商协议要求的占位由回放层补齐。
fn text_view(messages: &[Message], model: &ResolvedModel) -> Vec<Message> {
    messages
        .iter()
        .filter_map(|message| {
            if !message.content.has_images()
                && !message.content.with_parts(|parts| {
                    parts
                        .iter()
                        .any(|p| matches!(p, ContentPart::Media(_) | ContentPart::Reasoning(_)))
                })
            {
                return Some(message.clone());
            }
            let mut message = message.clone();
            message.content.retain_mut(|part| match part {
                ContentPart::Image { .. } | ContentPart::Media(_) => {
                    *part = ContentPart::Text("[attachment omitted]".into());
                    true
                }
                ContentPart::Reasoning(_) => false,
                ContentPart::ToolResult(result) => {
                    result.images.clear();
                    true
                }
                _ => true,
            });
            (!message.content.is_empty()).then(|| replay::repair_tool_history(message, Some(model)))
        })
        .collect()
}
