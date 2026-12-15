//! 摘要输入与压缩后的保留边界无关。moc 可在大窗口先提取重复载荷；真实容量拒绝后再逐级降档。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use moc_llm::{ContentPart, Message, Role};
use tokio_util::sync::CancellationToken;

use super::sample::Sampler;
use super::{TokenCounter, replay, sparse};
use crate::ResolvedModel;
use crate::error::CoreError;
use crate::session::state::SessionState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Initial,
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
            stage: Stage::Initial,
            omitted: 0,
            requests: 0,
        }
    }

    /// 不为零星收益破坏上游缓存前缀。只有重复载荷占历史过半才换用稀疏视图。
    pub fn condense(&mut self, state: &SessionState, counter: TokenCounter) -> bool {
        let projected = project_tools(&self.messages, state, Projection::Repeated);
        let before = super::cached_messages_tokens_with(state, &self.messages, counter);
        let kept = super::cached_messages_tokens_with(state, &projected, counter);
        if kept <= before / 2 {
            let removed = before - kept;
            tracing::info!(session = %state.session.id, removed, kept, "摘要输入折叠重复工具载荷");
            self.messages = Cow::Owned(projected);
            return true;
        }
        false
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
        use crate::service::CallPhase;
        let mut phase = if self.requests == 0 {
            CallPhase::Summary
        } else {
            CallPhase::QualityRepair
        };
        loop {
            let prompt = if matches!(self.stage, Stage::Initial | Stage::LessOutput) {
                Cow::Borrowed(prompt)
            } else {
                Cow::Owned(format!(
                    "{prompt}\nInput reduced after a capacity rejection; {} earlier user turns omitted. Excerpts and missing results do not establish success or failure. Consult history://transcript for exact details.",
                    self.omitted
                ))
            };
            let limit = if self.stage == Stage::Initial {
                output
            } else {
                output.min(8192)
            };
            self.requests += 1;
            match sampler
                .sample(cancel, &self.messages, &prompt, Some(limit), phase)
                .await
            {
                Err(CoreError::Llm(error)) if error.is_capacity_error() => {
                    phase = CallPhase::CapacityRetry;
                    if self.stage == Stage::Initial
                        && output > 8192
                        && error
                            .api_error()
                            .is_some_and(|api| api.kind == moc_llm::ApiErrorKind::ContextLength)
                    {
                        self.stage = Stage::LessOutput;
                        tracing::info!(session = %state.session.id, output, "摘要超窗，先缩小输出上限并保留当前输入");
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
                Stage::Initial | Stage::LessOutput => {
                    self.stage = Stage::Tools;
                    (
                        project_tools(&self.messages, state, Projection::Capacity),
                        0,
                    )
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

#[derive(Clone, Copy)]
enum Projection {
    Repeated,
    Capacity,
}

/// 只折叠已成功的旧调用；包含失败子步骤的 execute、用户选择和最新工具组保留。
fn project_tools(messages: &[Message], state: &SessionState, mode: Projection) -> Vec<Message> {
    let mut projected = messages.to_vec();
    let end = messages
        .iter()
        .rposition(|m| matches!(m.role, Role::Assistant | Role::User))
        .unwrap_or(0);
    // 按调用组检查所有回执。重复 ID 无法唯一定位时保留原文。
    let mut pending = HashSet::new();
    let mut ids = HashMap::new();
    let visible = replay::visible_history_start(state)..state.transcript.len();
    for (i, entry) in replay::context_entries(state, visible) {
        let calls = &entry.message.content;
        if calls.tool_call_ids().next().is_none() {
            continue;
        }
        let success = replay::group_completed(state, i, state.transcript.len(), &mut pending);
        for id in calls.tool_call_ids() {
            ids.entry(id)
                .and_modify(|e| *e = None)
                .or_insert(success.then_some(entry.id.as_str()));
        }
    }
    for message in &mut projected[..end] {
        if !matches!(message.role, Role::Assistant | Role::Tool) {
            continue;
        }
        let content = message.content.with_parts(|parts| {
            replay::project_parts(parts, |part| match part {
                ContentPart::ToolCall(call) if call.name == "ask" => {
                    ids.remove(call.id.as_str());
                    None
                }
                ContentPart::ToolCall(call) if call.arguments.len() > 1024 => {
                    let id = ids.get(call.id.as_str()).copied().flatten()?;
                    let args = match mode {
                        Projection::Repeated => sparse::arguments(call, id, sparse::Use::Summary)?,
                        Projection::Capacity => omit_body(call, "history://transcript", id)?,
                    };
                    Some(ContentPart::ToolCall(moc_llm::ToolCall::new(
                        &call.id, &call.name, args,
                    )))
                }
                ContentPart::ToolResult(r)
                    if r.content.len() > 4096
                        && !r.is_error
                        && matches!(ids.get(r.tool_call_id.as_str()), Some(Some(_))) =>
                {
                    let content = match mode {
                        Projection::Repeated => sparse::result(r)?,
                        Projection::Capacity => {
                            super::shake::trim_text(&r.content, 256, 256, "history://transcript")
                        }
                    };
                    Some(ContentPart::ToolResult(moc_llm::ToolResult {
                        tool_call_id: r.tool_call_id.clone(),
                        content,
                        is_error: false,
                        images: r.images.clone(),
                    }))
                }
                _ => None,
            })
        });
        if let Some(content) = content {
            message.content = content;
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
