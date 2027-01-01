//! 上下文压缩：token 估算与预算、按 `compaction.method` 选择压缩管线、提交 checkpoint。
//!
//! `moc` 先本地修剪再摘要；`grok_build` 复刻 Grok Build；`eocc` 实验性地
//! 用任务原文与有界交接状态替换历史。

pub mod archive;
pub(crate) mod checkpoint;
pub mod diagnostics;
mod digest;
mod eocc;
pub mod grok_build;
mod guard;
pub mod images;
mod input;
pub(crate) mod projection;
pub mod replay;
pub(crate) mod sample;
pub mod shake;
pub mod soft;
mod sparse;
pub(crate) mod tail;

use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
use moc_llm::{ContentPart, Message, ToolDef};
use moc_protocol::methods::{CompactResult, CompactStage, PlanInfo, SessionEngine, SessionUpdate};

use crate::config::{CompactionMethod, ResolvedConfig};
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::entries::EntryPayload;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactReason {
    Threshold,
    Overflow,
    Manual,
    PreApprove,
    /// 切换模型后按目标模型窗口压缩。
    Switch,
}

/// 模型感知的本地 token 计数器：按目标模型家族选择离线词表，并按协议计算图片视觉 token。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenCounter {
    pub encoding: moc_tok::Encoding,
    pub protocol: Option<moc_llm::Protocol>,
}

impl TokenCounter {
    /// 按已解析模型选择词表家族与协议视觉计费公式。
    ///
    /// 优先用上游真实 `model_id` 识别家族（兼容用户自定义别名）；若 `model_id` 为未知网关名，
    /// 再尝试从 `selector` 识别。
    pub fn for_model(model: &crate::ResolvedModel) -> Self {
        let mut encoding = moc_tok::Encoding::for_model(&model.model_id);
        if encoding == moc_tok::Encoding::O200kBase && !model.selector.is_empty() {
            let from_selector = moc_tok::Encoding::for_model(&model.selector);
            if from_selector != moc_tok::Encoding::O200kBase {
                encoding = from_selector;
            }
        }
        Self {
            encoding,
            protocol: Some(model.llm.protocol),
        }
    }

    /// 仅按模型选择器（尚无 `ResolvedModel` 的状态投影阶段）选择离线词表家族。
    pub fn for_selector(selector: &str) -> Self {
        Self {
            encoding: moc_tok::Encoding::for_model(selector),
            protocol: None,
        }
    }

    pub fn count(self, text: &str) -> u64 {
        self.encoding.count(text)
    }

    pub fn prefix_within_tokens(self, text: &str, budget: u64) -> &str {
        self.encoding.prefix_within_tokens(text, budget)
    }

    pub fn suffix_within_tokens(self, text: &str, budget: u64) -> &str {
        self.encoding.suffix_within_tokens(text, budget)
    }

    pub fn message_tokens(self, message: &Message) -> u64 {
        message.content.with_parts(|parts| {
            MESSAGE_TOKEN_OVERHEAD.saturating_add(
                parts
                    .iter()
                    .map(|part| self.content_part_tokens(part))
                    .sum(),
            )
        })
    }

    pub fn messages_tokens(self, messages: &[Message]) -> u64 {
        messages
            .iter()
            .map(|message| self.message_tokens(message))
            .sum()
    }

    /// 结合上游回报的 `reasoning_tokens` 计算单条 transcript 消息的 token。
    ///
    /// 加密思维链（如 Responses 的 `encrypted_content`、Anthropic 的 `redacted_thinking`）
    /// 无法从密文长度估算真实 token；消息仍保留思维链块且有上游实测值时直接采用实测值，
    /// 否则退回到仅按可见文本分词的 [`Self::message_tokens`]。
    pub fn entry_message_tokens(
        self,
        message: &Message,
        response: Option<&moc_protocol::ResponseMeta>,
    ) -> u64 {
        let Some(actual_reasoning) = response.and_then(|meta| meta.reasoning_tokens) else {
            return self.message_tokens(message);
        };
        message.content.with_parts(|parts| {
            let mut has_reasoning = false;
            let mut other = 0u64;
            for part in parts {
                if matches!(part, ContentPart::Reasoning(_)) {
                    has_reasoning = true;
                } else {
                    other = other.saturating_add(self.content_part_tokens(part));
                }
            }
            if has_reasoning {
                MESSAGE_TOKEN_OVERHEAD
                    .saturating_add(other)
                    .saturating_add(actual_reasoning)
            } else {
                MESSAGE_TOKEN_OVERHEAD.saturating_add(other)
            }
        })
    }

    pub fn tools_tokens(self, tools: &[ToolDef]) -> u64 {
        let Ok(text) = serde_json::to_string(tools) else {
            return 0;
        };
        self.count(&text)
    }

    fn content_part_tokens(self, part: &ContentPart) -> u64 {
        match part {
            ContentPart::Text(text) => self.count(text),
            ContentPart::ResponsePhase(phase) => self.count(phase),
            ContentPart::Image { source, detail } => {
                images::image_tokens(source, *detail, self.protocol)
            }
            // 供应商按时长和采样计费，无法从压缩字节推算；用实际响应锚点校准。
            ContentPart::Media(_) => 0,
            ContentPart::Reasoning(reasoning) => self.reasoning_part_tokens(reasoning),
            ContentPart::ToolCall(call) => {
                serde_json::to_string(call).map_or(0, |text| self.count(&text))
            }
            ContentPart::ToolResult(result) => self.count(&result.content).saturating_add(
                result
                    .images
                    .iter()
                    .map(|source| images::image_tokens(source, None, self.protocol))
                    .sum::<u64>(),
            ),
        }
    }

    fn reasoning_part_tokens(self, reasoning: &moc_llm::ReasoningBlock) -> u64 {
        match reasoning {
            // 明文思维链只估算正文，不把 Anthropic 的不透明 signature 计入 token。
            moc_llm::ReasoningBlock::Text { text, .. } => self.count(text),
            // 不透明密文和签名不能按 Base64 字节数当明文估算。
            moc_llm::ReasoningBlock::Redacted { .. }
            | moc_llm::ReasoningBlock::ThoughtSignature { .. } => 0,
            // Responses Item 含 Base64 encrypted_content 与元数据；仅估算可见正文或摘要。
            moc_llm::ReasoningBlock::Item(item) => {
                let texts = |key| -> u64 {
                    item.raw
                        .get(key)
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
                        .map(|text| self.count(text))
                        .sum()
                };
                let content = texts("content");
                if content > 0 {
                    content
                } else {
                    texts("summary")
                }
            }
        }
    }
}

/// 按默认离线词表（`o200k_base`）计算文本 token 数（用于与具体模型无关的公共预算）。
pub fn estimate_tokens(text: &str) -> u64 {
    TokenCounter::default().count(text)
}

/// 按默认离线词表取不超过预算的最长 UTF-8 前缀。
pub fn prefix_within_tokens(text: &str, budget: u64) -> &str {
    TokenCounter::default().prefix_within_tokens(text, budget)
}

/// 按内容块计算消息的 token；内联图片按真实尺寸与视觉切片公式计费，不把 Base64 字节当文本。
pub fn messages_tokens(messages: &[Message]) -> u64 {
    TokenCounter::default().messages_tokens(messages)
}

fn message_has_image(message: &Message) -> bool {
    message.content.has_images()
}

/// 读取 `state.transcript[index]` 在指定 `counter` 下的精确本地 token：
/// 词表家族一致且不含协议敏感图片时 O(1) 命中缓存，否则按目标词表/协议即时重算并保留上游 `reasoning_tokens`。
pub(crate) fn entry_tokens_for(
    state: &crate::session::state::SessionState,
    index: usize,
    counter: TokenCounter,
) -> u64 {
    let Some(entry) = state.transcript.get(index) else {
        return 0;
    };
    if !entry.in_context() || replay::superseded(state, index) {
        return 0;
    }
    if state.transcript_token_encoding == counter.encoding
        && !(index < state.media_start
            && (entry.message.content.has_images() || entry.message.content.has_media()))
        && (counter.protocol.is_none() || !message_has_image(&entry.message))
    {
        return state.transcript_token_counts[index];
    }
    state.context_message(index).map_or(0, |message| {
        counter.entry_message_tokens(&message, entry.response.as_ref())
    })
}

/// 读取 `state.projected_writes[pos]` 在指定 `counter` 下的精确本地 token：
/// 词表家族一致且不含协议敏感图片时 O(1) 命中缓存，否则按目标词表/协议即时重算。
pub(crate) fn projected_write_tokens_for(
    state: &crate::session::state::SessionState,
    pos: usize,
    index: usize,
    message: &Message,
    counter: TokenCounter,
) -> u64 {
    debug_assert_eq!(
        state.projected_write_token_counts.len(),
        state.projected_writes.len()
    );
    if state.transcript_token_encoding == counter.encoding
        && (counter.protocol.is_none() || !message_has_image(message))
        && let Some(&cached) = state.projected_write_token_counts.get(pos)
    {
        return cached;
    }
    let entry = &state.transcript[index];
    counter.entry_message_tokens(message, entry.response.as_ref())
}

enum CachedEntry {
    Transcript(usize),
    Projected { pos: usize, index: usize },
}

fn looks_like_repaired_tool_call_message(message: &Message) -> Option<String> {
    if message.role != moc_llm::Role::Assistant {
        return None;
    }
    message.content.with_parts(|parts| {
        let starts_synthetic_empty = matches!(
            parts.first(),
            Some(ContentPart::Text(text)) if text.is_empty()
        ) || matches!(
            parts.first(),
            Some(ContentPart::Reasoning(moc_llm::ReasoningBlock::Text {
                text,
                signature: None,
            })) if text.is_empty()
        );
        if !starts_synthetic_empty {
            return None;
        }
        parts.iter().find_map(|part| match part {
            ContentPart::ToolCall(call) => Some(call.id.clone()),
            _ => None,
        })
    })
}

fn matches_repaired_tool_call_message(repaired: &Message, original: &Message) -> bool {
    repaired.content.with_parts(|repaired_parts| {
        original.content.with_parts(|orig_parts| {
            let mut rest = repaired_parts;
            let orig_has_reasoning = orig_parts
                .iter()
                .any(|part| matches!(part, ContentPart::Reasoning(_)));
            if !orig_has_reasoning
                && matches!(
                    rest.first(),
                    Some(ContentPart::Reasoning(moc_llm::ReasoningBlock::Text {
                        text,
                        signature: None,
                    })) if text.is_empty()
                )
            {
                rest = &rest[1..];
            }
            let orig_has_text = orig_parts
                .iter()
                .any(|part| matches!(part, ContentPart::Text(_)));
            if !orig_has_text
                && matches!(rest.first(), Some(ContentPart::Text(text)) if text.is_empty())
            {
                rest = &rest[1..];
            }
            rest == orig_parts
        })
    })
}

fn repaired_tool_call_tokens(
    state: &crate::session::state::SessionState,
    start: usize,
    message: &Message,
    counter: TokenCounter,
    lookup: &mut Option<std::collections::HashMap<String, CachedEntry>>,
) -> Option<u64> {
    let call_id = looks_like_repaired_tool_call_message(message)?;
    let by_call_id = lookup.get_or_insert_with(|| {
        let mut map = std::collections::HashMap::new();
        for (offset, entry) in state.transcript[start..].iter().enumerate() {
            let index = start + offset;
            if entry.in_context()
                && entry.message.role == moc_llm::Role::Assistant
                && let Some(first_id) = entry.message.content.tool_call_ids().next()
            {
                map.insert(first_id.to_owned(), CachedEntry::Transcript(index));
            }
        }
        for (pos, (index, projected)) in state.projected_writes.iter().enumerate() {
            if projected.role == moc_llm::Role::Assistant
                && let Some(first_id) = projected.content.tool_call_ids().next()
            {
                map.insert(
                    first_id.to_owned(),
                    CachedEntry::Projected { pos, index: *index },
                );
            }
        }
        map
    });
    match *by_call_id.get(&call_id)? {
        CachedEntry::Transcript(index) => {
            let original = &state.transcript[index].message;
            matches_repaired_tool_call_message(message, original)
                .then(|| entry_tokens_for(state, index, counter))
        }
        CachedEntry::Projected { pos, index } => {
            let (_, projected) = &state.projected_writes[pos];
            matches_repaired_tool_call_message(message, projected)
                .then(|| projected_write_tokens_for(state, pos, index, projected, counter))
        }
    }
}

/// 逐条返回 `messages` 在 `counter` 下的缓存命中计数（顺序与 `messages` 一一对应）。
///
/// 指针只在这次借用期间作为共享正文的身份，缓存不跨快照或进程保存。
/// bash/代理/蜂群唤醒消息复用 `wrapped_context_messages` 缓存的正文身份，直接命中 `transcript_token_counts`；
/// 经 `repair_tool_history` 补入空 `Text("")` / 空 `Reasoning("")` 的工具调用助手消息按首个 `tool_call_id`
/// 校验原正文后回查缓存，避免丢失 `response.reasoning_tokens`。
pub(crate) fn cached_message_tokens_vec(
    state: &crate::session::state::SessionState,
    messages: &[Message],
    counter: TokenCounter,
) -> Vec<u64> {
    let start = replay::visible_history_start(state);
    let counts: std::collections::HashMap<_, _> = state.transcript[start..]
        .iter()
        .enumerate()
        .filter_map(|(offset, entry)| {
            let index = start + offset;
            let storage_id = if let Some(wrapped) = state.wrapped_context_messages.get(&index) {
                wrapped.content.storage_id()
            } else if entry.bash.is_none() && entry.agent.is_none() && entry.swarm_wake.is_none() {
                entry.message.content.storage_id()
            } else {
                return None;
            };
            Some((storage_id, entry_tokens_for(state, index, counter)))
        })
        .chain(
            state
                .projected_writes
                .iter()
                .enumerate()
                .map(|(pos, (index, message))| {
                    (
                        message.content.storage_id(),
                        projected_write_tokens_for(state, pos, *index, message, counter),
                    )
                }),
        )
        .collect();
    let mut repaired_lookup = None;
    messages
        .iter()
        .map(|message| {
            counts
                .get(&message.content.storage_id())
                .copied()
                .or_else(|| {
                    repaired_tool_call_tokens(state, start, message, counter, &mut repaired_lookup)
                })
                .unwrap_or_else(|| counter.message_tokens(message))
        })
        .collect()
}

pub(crate) fn cached_messages_tokens_with(
    state: &crate::session::state::SessionState,
    messages: &[Message],
    counter: TokenCounter,
) -> u64 {
    cached_message_tokens_vec(state, messages, counter)
        .into_iter()
        .sum()
}

#[cfg(test)]
pub(crate) fn cached_messages_tokens(
    state: &crate::session::state::SessionState,
    messages: &[Message],
) -> u64 {
    cached_messages_tokens_with(state, messages, TokenCounter::for_selector(&state.model))
}

/// 每条消息固定额外计入的 token 数，与内容无关。
pub(crate) const MESSAGE_TOKEN_OVERHEAD: u64 = 8;

pub(crate) fn message_tokens(message: &Message) -> u64 {
    TokenCounter::default().message_tokens(message)
}

/// 结合上游回报的 `reasoning_tokens` 估算单条 transcript 消息的 token（默认词表便捷入口）。
#[cfg(test)]
pub(crate) fn entry_message_tokens(
    message: &Message,
    response: Option<&moc_protocol::ResponseMeta>,
) -> u64 {
    TokenCounter::default().entry_message_tokens(message, response)
}

/// 把全部工具定义序列化后整体估算一次；schema 每次请求都会发送，必须计入。
pub fn tools_tokens(tools: &[ToolDef]) -> u64 {
    TokenCounter::default().tools_tokens(tools)
}

/// 某个模型下的上下文基准：指令消息、工具定义，以及与提示执行时算法一致的完整估算。
pub(crate) struct ModelContext {
    /// 该模型的指令消息（压缩摘要请求也复用它）。
    pub system: Vec<Message>,
    /// 指令消息开头的静态块数；摘要请求复用同样的缓存断点位置。
    pub static_prefix: Vec<usize>,
    /// 该模型可用的工具定义。
    pub tools: Vec<ToolDef>,
    /// 与主循环相同的模型视图（不含 system），必须在本次 shake 重写之前取得。
    messages: Vec<Message>,
    /// 系统提示和工具定义本身的 token 数（不含 transcript 和附加内容）。
    pub fixed_tokens: u64,
    /// 完整的上下文估算，算法与提示执行时一致。
    pub tokens: u64,
}

/// 组装指定模型的系统提示和工具定义，并按提示执行时的算法估算当前上下文。
pub(crate) async fn model_context(
    inner: &CoreInner,
    caps: &ClientCapabilitySnapshot,
    state: &crate::session::state::SessionState,
    config: &ResolvedConfig,
    model: &crate::ResolvedModel,
) -> Result<ModelContext, CoreError> {
    let cwd = std::path::Path::new(&state.session.cwd);
    let effective_caps = inner
        .effective_session_capabilities(&state.session.id, caps)
        .await;
    let mut skill_flags =
        inner.builtin_skill_flags_for_caps(&effective_caps, state.session.is_subagent());
    if crate::swarm::supported(&effective_caps.frontend) {
        skill_flags.swarm = state.swarm_role();
    }
    let project = inner.prompt_project(&state.session.id, cwd).await?;
    let metadata = state.metadata();
    let mode = state.transcript_mode();
    let reviewing = state.session.id.starts_with(crate::ids::REVIEW_PREFIX);
    let skills = if reviewing {
        std::sync::Arc::new(crate::skills::SkillIndex::empty())
    } else {
        inner.prompt_skills(&project, skill_flags).await?
    };
    let plugins = if reviewing {
        None
    } else {
        Some(inner.project_plugins(cwd).await?)
    };
    let prompt_tools = crate::service::prompt::prefix::PromptTools::new(
        inner,
        config,
        &metadata,
        model,
        mode,
        plugins.as_deref(),
        crate::service::prompt::persistent::CodexTurn::new(model),
        if reviewing && !metadata.evidence_reviewer {
            moc_mcp::McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new())
        } else {
            inner.prompt_mcp(&project).await?
        },
        inner.ask_available_for_caps(&effective_caps, state.session.autonomy),
    )?;
    let context_files = project.context_files().await?;
    let plugin_prompt = match plugins {
        Some(host) => {
            host.prompt_text(&crate::service::plugin_context(state, &model.selector))
                .await
        }
        None => String::new(),
    };
    let subagent = crate::agents::subagent_prompt(
        inner,
        &state.session.id,
        prompt_tools.surface.allows_in("yield", mode),
    )
    .await;
    let prompt = crate::system_prompt::compose(prompt_tools.pieces(
        inner,
        config,
        model,
        &metadata,
        &effective_caps,
        &context_files.files,
        &skills,
        &plugin_prompt,
        subagent.as_ref().map(|prompt| prompt.block.as_str()),
    ));
    let system = prompt.messages;
    let tools = prompt_tools.definitions;
    let view = projection::ModelView::project(state, model, &[], None);
    let counter = TokenCounter::for_model(model);
    let fixed_tokens = counter
        .messages_tokens(&system)
        .saturating_add(counter.tools_tokens(&tools));
    let tokens = view.measure(fixed_tokens).total_tokens;
    let messages = view.messages;
    Ok(ModelContext {
        system,
        static_prefix: prompt.static_prefix,
        tools,
        messages,
        fixed_tokens,
        tokens,
    })
}

/// 上下文占用的统一测算结果：供压缩触发、预火和 `session/context` 面板共用同一口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextMeasurement {
    /// 最终上下文占用（优先锚定上游实测值 + 增量，无有效锚点时退回本地精确分词估算）。
    pub total_tokens: u64,
    /// 当前纯本地估算总量（固定开销 + 可见历史）。
    pub local_total_tokens: u64,
    /// 是否命中了有效的上游实测锚点。
    pub anchored: bool,
}

/// 根据锚点记录的上游实测输入与同期本地估算计算在线校准比例（钳制在 `[0.5, 2.0]`）。
///
/// 对无内嵌词表的模型家族（如 Gemini）或带特殊帧开销的兼容网关，第 1 轮响应后即可自动校准增量误差。
pub(crate) fn anchor_scale(anchor: &crate::session::state::ContextAnchor) -> f64 {
    const MIN_CALIBRATION_ESTIMATE: u64 = 1024;
    let Some(est) = anchor
        .estimated_input_tokens
        .filter(|&est| est >= MIN_CALIBRATION_ESTIMATE)
    else {
        return 1.0;
    };
    (anchor.input_tokens as f64 / est as f64).clamp(0.5, 2.0)
}

fn calibrate_u64(delta: u64, scale: f64) -> u64 {
    if delta == 0 || (scale - 1.0).abs() < f64::EPSILON {
        return delta;
    }
    (delta as f64 * scale).round().max(0.0) as u64
}

fn calibrate_i64(delta: i64, scale: f64) -> i64 {
    if delta == 0 || (scale - 1.0).abs() < f64::EPSILON {
        return delta;
    }
    (delta as f64 * scale).round() as i64
}

fn valid_anchor<'a>(
    state: &'a crate::session::state::SessionState,
    model: Option<&crate::ResolvedModel>,
) -> Option<&'a crate::session::state::ContextAnchor> {
    let anchor = state.anchor.as_ref()?;
    if anchor.input_tokens == 0
        || anchor.transcript_len == 0
        || anchor.transcript_len > state.transcript.len()
    {
        return None;
    }
    let target_selector = model
        .map(|m| crate::config::model::request_selector(&m.selector))
        .unwrap_or_else(|| crate::config::model::request_selector(&state.model));
    if anchor.model != target_selector {
        return None;
    }
    // 坏中转站若返回假极小 usage（如 1 token），避免误锚导致永远不触发压缩。
    if let Some(est) = anchor.estimated_input_tokens
        && est >= 2048
        && anchor.input_tokens.saturating_mul(4) < est
    {
        return None;
    }
    Some(anchor)
}

fn anchored_total_tokens(
    state: &crate::session::state::SessionState,
    anchor: &crate::session::state::ContextAnchor,
    fixed_tokens: u64,
    counter: TokenCounter,
) -> (u64, u64, i64) {
    let scale = anchor_scale(anchor);
    let tail_raw: u64 = (anchor.transcript_len..state.transcript.len())
        .map(|idx| entry_tokens_for(state, idx, counter))
        .sum();
    let fixed_delta_raw = anchor.fixed_tokens.map_or(0i64, |anchor_fixed| {
        fixed_tokens as i64 - anchor_fixed as i64
    });
    let base = anchor
        .input_tokens
        .saturating_add(anchor.replayed_output_tokens);
    let adjusted = i128::from(base)
        + i128::from(calibrate_u64(tail_raw, scale))
        + i128::from(calibrate_i64(fixed_delta_raw, scale))
        - i128::from(calibrate_u64(anchor.rewritten_tokens_removed, scale));
    (adjusted.max(0) as u64, tail_raw, fixed_delta_raw)
}

/// 统一上下文测算：
/// - `history_messages` 为除系统提示外的可见历史消息；`fixed_tokens` 为系统提示与工具定义之和。
/// - 存在匹配当前目标模型的有效上游锚点时，以 `input_tokens + replayed_output_tokens` 为真值基准，
///   仅对锚点之后的尾部消息、`fixed_delta`（系统提示/工具 schema 变化）与 `shake` 锚点前裁剪量做在线校准增量；
/// - 仅当无锚点、模型不匹配、或上游返回明显异常的极小假值（本地估算 ≥2048 且上游不足估算 1/4）时退回本地估算。
#[cfg(test)]
pub(crate) fn context_measurement(
    state: &crate::session::state::SessionState,
    history_messages: &[Message],
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
) -> ContextMeasurement {
    let browser_compacted =
        state.session.agent_preset.as_deref() == Some(crate::agents::preset::BROWSER_ROLE);
    context_measurement_inner(
        state,
        history_messages,
        fixed_tokens,
        model,
        browser_compacted,
    )
}

/// 当存在匹配当前模型的有效上游锚点、词表家族一致、未发生浏览器旧视图折叠且合成消息版本未变时，
/// 走 O(tail) 增量快路径直接返回 `(ContextMeasurement, local_history_tokens)`，跳过全量历史克隆与扫描。
pub(crate) fn try_fast_anchored_measurement(
    state: &crate::session::state::SessionState,
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
    counter: TokenCounter,
    browser_compacted: bool,
) -> Option<(ContextMeasurement, u64)> {
    if browser_compacted || state.transcript_token_encoding != counter.encoding {
        return None;
    }
    let anchor = valid_anchor(state, model)?;
    if anchor.synthetic_rev != state.synthetic_rev {
        return None;
    }
    let (Some(est), Some(_)) = (anchor.estimated_input_tokens, anchor.fixed_tokens) else {
        return None;
    };
    let (total_tokens, tail_raw, fixed_delta_raw) =
        anchored_total_tokens(state, anchor, fixed_tokens, counter);
    let anchor_output_local = entry_tokens_for(state, anchor.transcript_len - 1, counter);
    let local_adjusted = i128::from(est)
        + i128::from(anchor_output_local)
        + i128::from(tail_raw)
        + i128::from(fixed_delta_raw)
        - i128::from(anchor.rewritten_tokens_removed);
    let local_total_tokens = local_adjusted.max(0) as u64;
    let history_tokens = local_total_tokens.saturating_sub(fixed_tokens);
    Some((
        ContextMeasurement {
            total_tokens,
            local_total_tokens,
            anchored: true,
        },
        history_tokens,
    ))
}

fn context_measurement_inner(
    state: &crate::session::state::SessionState,
    history_messages: &[Message],
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
    browser_compacted: bool,
) -> ContextMeasurement {
    let counter = model
        .map(TokenCounter::for_model)
        .unwrap_or_else(|| TokenCounter::for_selector(&state.model));
    if let Some((measurement, _)) =
        try_fast_anchored_measurement(state, fixed_tokens, model, counter, browser_compacted)
    {
        return measurement;
    }
    let history_tokens = cached_messages_tokens_with(state, history_messages, counter);
    context_measurement_from_local(state, history_tokens, fixed_tokens, model, counter)
}

/// 调用方已算好 `history_tokens`（如 `service::context` 快照）时直接复用，避免重复扫描历史。
pub(crate) fn context_measurement_from_local(
    state: &crate::session::state::SessionState,
    history_tokens: u64,
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
    counter: TokenCounter,
) -> ContextMeasurement {
    let local_total_tokens = fixed_tokens.saturating_add(history_tokens);
    let Some(anchor) = valid_anchor(state, model) else {
        return ContextMeasurement {
            total_tokens: local_total_tokens,
            local_total_tokens,
            anchored: false,
        };
    };
    let (total_tokens, _, _) = anchored_total_tokens(state, anchor, fixed_tokens, counter);
    ContextMeasurement {
        total_tokens,
        local_total_tokens,
        anchored: true,
    }
}

/// 压缩触发线：只按模型上下文窗口计算，不扣除输出上限；上游报溢出时仍由自动压缩恢复。
pub fn threshold(config: &ResolvedConfig, context_window: u64) -> u64 {
    match config.compaction.threshold {
        crate::config::CompactionThreshold::Percent(percent) => {
            context_window.saturating_mul(percent) / 100
        }
        crate::config::CompactionThreshold::Tokens(tokens) => tokens,
    }
}

/// 会话是否允许按阈值自动压缩，与溢出恢复和手动压缩分开判断。
pub(crate) fn auto_threshold_enabled(config: &ResolvedConfig, engine: SessionEngine) -> bool {
    config.compaction.enabled && config.compaction.auto && engine != SessionEngine::ClmExperimental
}

#[derive(Debug, Clone)]
pub(crate) struct CompactionBudget {
    pub tokens_before: u64,
    pub fixed_tokens: u64,
    /// 一次压缩尝试共享起点，包含本地裁剪后转摘要的时间。
    pub started_at: std::time::Instant,
    /// 本次尝试里已完成的阶段；续跑的步骤把它带进自己的 checkpoint。
    pub stages: Vec<CompactStage>,
}

#[derive(Debug)]
pub(crate) struct CompactReport {
    pub result: CompactResult,
    pub created_headroom: bool,
}

/// 摘要结束后能否自动续写的安全线。仅裁剪就结束的要求更高，不能把两条线混用。
const RECOVERY_BAND_PERCENT: u64 = 80;

pub(crate) fn recovery_band(config: &ResolvedConfig, context_window: u64) -> u64 {
    threshold(config, context_window).saturating_mul(RECOVERY_BAND_PERCENT) / 100
}

/// 只裁剪就结束时，至少收回热区外至少一半的占用，且不超过配置的 `shake.target` 与可用额度一半中的较小值。
fn local_target(config: &ResolvedConfig, context_window: u64, budget: &CompactionBudget) -> u64 {
    let capacity = threshold(config, context_window).min(context_window);
    let hot = config
        .compaction
        .keep_recent_tokens
        .max(config.compaction.protect_recent_tool_tokens);
    let floor = budget.fixed_tokens.saturating_add(u64::from(hot));
    let target = floor.saturating_add(budget.tokens_before.saturating_sub(floor) / 2);
    let limit = match config.compaction.shake.target {
        crate::config::ShakeTarget::NetPercent(percent) => {
            let net = capacity.saturating_sub(budget.fixed_tokens);
            budget
                .fixed_tokens
                .saturating_add(net.saturating_mul(percent) / 100)
        }
        crate::config::ShakeTarget::Percent(percent) => {
            context_window.saturating_mul(percent) / 100
        }
        crate::config::ShakeTarget::Tokens(tokens) => tokens,
    };
    target.min(limit).min(capacity / 2)
}

/// 按压缩原因决定压缩后占用必须低于多少。
fn required_tokens(config: &ResolvedConfig, context_window: u64, reason: CompactReason) -> u64 {
    match reason {
        CompactReason::Overflow => threshold(config, context_window),
        CompactReason::Threshold
        | CompactReason::Manual
        | CompactReason::PreApprove
        | CompactReason::Switch => recovery_band(config, context_window),
    }
}

/// 解析并校验手动压缩指定的模型选择器：允许省略或携带 `model://` 前缀，
/// 拒绝多词输入、Fusion 组合、已停用/生图或不支持文本输入的模型。
pub(crate) fn resolve_compaction_model(
    config: &ResolvedConfig,
    raw: &str,
) -> Result<crate::ResolvedModel, CoreError> {
    let trimmed = raw.trim();
    let selector = trimmed.strip_prefix("model://").unwrap_or(trimmed);
    if selector.is_empty() || selector.chars().any(char::is_whitespace) {
        return Err(CoreError::Config(
            moc_i18n::t!("core.err.model_fmt_bad", value = raw).into_owned(),
        ));
    }
    if crate::config::model::is_fusion_selector(selector) {
        return Err(CoreError::Config(
            moc_i18n::t!("core.err.compact_model_no_fusion", selector = selector).into_owned(),
        ));
    }
    let model = config.resolve_model(selector)?;
    if !model.capabilities.text {
        return Err(CoreError::Config(
            moc_i18n::t!("core.err.compact_model_no_text", selector = selector).into_owned(),
        ));
    }
    Ok(model)
}

/// 跨模型压缩时，将源会话历史安全转换为摘要模型可编码的临时视图（不改动原会话日志）：
/// - 剥离源模型产生的全部思维链块与不透明签名/密文，避免跨供应商/跨模型编码报错或上游 400；
/// - 若摘要模型不支持图片输入，将历史图片与工具返回图片替换为文本占位符；
/// - 对剥离后仍保留有效内容的助手消息重新执行 `repair_tool_history`，满足摘要模型自身协议占位要求。
fn sanitize_cross_model_messages(
    messages: Vec<Message>,
    target: &crate::ResolvedModel,
) -> Vec<Message> {
    let strip_images = !target.capabilities.image;
    let mut sanitized = Vec::with_capacity(messages.len());
    for mut message in messages {
        let is_assistant = message.role == moc_llm::Role::Assistant;
        let had_reasoning = is_assistant
            && message
                .content
                .with_parts(|parts| parts.iter().any(|p| matches!(p, ContentPart::Reasoning(_))));
        let had_images = strip_images && message.content.has_images();
        if !had_reasoning && !had_images {
            sanitized.push(message);
            continue;
        }
        message.content.retain_mut(|part| match part {
            ContentPart::Reasoning(_) if is_assistant => false,
            ContentPart::Image { .. } if strip_images => {
                *part = ContentPart::Text("[image omitted]".into());
                true
            }
            ContentPart::ToolResult(result) if strip_images && !result.images.is_empty() => {
                result.images.clear();
                true
            }
            _ => true,
        });
        if is_assistant {
            if !replay::has_substantive_content(&message) {
                continue;
            }
            message = replay::repair_tool_history(message, Some(target));
        }
        sanitized.push(message);
    }
    sanitized
}

/// 按配置依次尝试各压缩方法；可选指定仅用于本次摘要的模型（不影响会话当前模型）。
pub(crate) async fn manual(
    inner: &CoreInner,
    op: &OperationContext,
    session_id: &str,
    instructions: Option<&str>,
    model_selector: Option<&str>,
    plan: Option<&PlanInfo>,
) -> Result<CompactResult, CoreError> {
    Box::pin(compact(
        inner,
        op,
        session_id,
        CompactReason::Manual,
        instructions,
        model_selector,
        plan,
    ))
    .await
    .map(|report| report.result)
}

pub(crate) async fn compact(
    inner: &CoreInner,
    op: &OperationContext,
    session_id: &str,
    reason: CompactReason,
    instructions: Option<&str>,
    model_selector: Option<&str>,
    plan: Option<&PlanInfo>,
) -> Result<CompactReport, CoreError> {
    let record = inner.sessions.get(session_id).await?;
    let state = record.state.lock().await.clone();
    let config = inner.project_config(std::path::Path::new(&state.session.cwd))?;
    if !config.compaction.enabled {
        return Err(CoreError::Tool(
            "NotSupported: compaction is disabled".into(),
        ));
    }
    let session_model = config
        .resolve_model(&state.model)?
        .with_fast_mode(state.session.fast_mode);
    let override_model = match model_selector {
        Some(selector) => Some(
            resolve_compaction_model(&config, selector)?.with_fast_mode(state.session.fast_mode),
        ),
        None => None,
    };
    let summary_model = override_model.as_ref().unwrap_or(&session_model);
    let session_measured =
        model_context(inner, &op.capabilities, &state, &config, &session_model).await?;
    let same_underlying_model = summary_model.id == session_model.id;
    let cross_model_view = if same_underlying_model {
        None
    } else {
        let measured =
            model_context(inner, &op.capabilities, &state, &config, summary_model).await?;
        let messages = sanitize_cross_model_messages(measured.messages, summary_model);
        Some((
            measured.system,
            measured.static_prefix,
            measured.tools,
            messages,
        ))
    };
    let (skeleton, summary_messages) = match &cross_model_view {
        Some((system, static_prefix, tools, messages)) => (
            sample::PromptSkeleton {
                system,
                static_prefix,
                tools,
            },
            messages.as_slice(),
        ),
        None => (
            sample::PromptSkeleton {
                system: &session_measured.system,
                static_prefix: &session_measured.static_prefix,
                tools: &session_measured.tools,
            },
            session_measured.messages.as_slice(),
        ),
    };
    let sampler = sample::Sampler::new(inner, &config, session_id, summary_model, skeleton);
    Box::pin(run(
        SoftInput {
            sampler: &sampler,
            session_model: &session_model,
            op,
            state: &state,
            messages: summary_messages,
            instructions,
            plan,
            budget: CompactionBudget::new(session_measured.tokens, session_measured.fixed_tokens),
        },
        reason,
    ))
    .await
}

impl CompactionBudget {
    fn new(tokens_before: u64, fixed_tokens: u64) -> Self {
        Self {
            tokens_before,
            fixed_tokens,
            started_at: std::time::Instant::now(),
            stages: Vec::new(),
        }
    }
}

/// 自动压缩直接借用正在执行的请求，不能重新解析模型、技能、工具或动态系统提示。
/// 流式响应开始后请求正文已释放，此时复用同一提示骨架，按主循环的规则重建消息。
pub(crate) async fn compact_turn(
    sampler: &sample::Sampler<'_>,
    op: &OperationContext,
    reason: CompactReason,
    messages: Option<&[Message]>,
    tokens: u64,
    fixed_tokens: u64,
) -> Result<CompactReport, CoreError> {
    let record = sampler.inner.sessions.get(sampler.session_id).await?;
    let state = record.state.lock().await.clone();
    let messages =
        projection::turn_history(&state, sampler.model, sampler.skeleton.system, messages);
    run(
        SoftInput {
            sampler,
            session_model: sampler.model,
            op,
            state: &state,
            messages: &messages,
            instructions: None,
            plan: None,
            budget: CompactionBudget::new(tokens, fixed_tokens),
        },
        reason,
    )
    .await
}

async fn run(input: SoftInput<'_>, reason: CompactReason) -> Result<CompactReport, CoreError> {
    let SoftInput {
        sampler,
        session_model,
        op,
        state,
        instructions,
        ..
    } = input;
    let sample::Sampler {
        inner,
        config,
        model: summary_model,
        session_id,
        ..
    } = *sampler;
    if !config.compaction.enabled {
        return Err(CoreError::Tool(
            "NotSupported: compaction is disabled".into(),
        ));
    }
    let compact_started = input.budget.started_at;
    let required_tokens = required_tokens(config, session_model.context_window, reason);
    let reason_name = match reason {
        CompactReason::Threshold => "threshold",
        CompactReason::Overflow => "overflow",
        CompactReason::Manual => "manual",
        CompactReason::PreApprove => "pre_approve",
        CompactReason::Switch => "switch",
    };
    let plugin_host =
        crate::service::plugin_events::host_for(inner, std::path::Path::new(&state.session.cwd))
            .await;
    let plugin_context = crate::service::plugin_events::context(
        session_id,
        &state.session.cwd,
        state.engine,
        crate::service::mode::Mode::effective(state.plan_active, None),
        state.permission,
        &session_model.selector,
        state.session.is_subagent(),
    );
    if let Some(host) = &plugin_host {
        crate::service::plugin_events::before_compaction(
            host,
            &plugin_context,
            reason_name,
            instructions,
            Some(&summary_model.selector),
        )
        .await;
    }
    // 只有真正要等上游模型的压缩才让前端开始计时；纯本地裁剪瞬时可成。
    let mut started = false;
    let outcome: Result<CompactReport, CoreError> = async {
        let budget = &input.budget;
        let mut pending_shake = None;
        let mut summary_budget = budget.clone();
        if instructions.is_none()
            && config.compaction.method == CompactionMethod::Moc
            && config.compaction.shake.enabled
        {
            // 手动压缩始终走完摘要全流程；仅自动压缩在 shake 腾出足够空间时提前结束。
            let target = (reason != CompactReason::Manual)
                .then(|| local_target(config, session_model.context_window, budget));
            match shake::prune_session(inner, session_id, config, session_model, budget).await {
                Ok(pruned) if target.is_some_and(|limit| pruned.tokens_after <= limit) => {
                    let result = pruned.commit(inner, budget).await?;
                    return Ok(CompactReport {
                        created_headroom: true,
                        result,
                    });
                }
                Ok(pruned) => {
                    summary_budget.stages.push(CompactStage {
                        method: "shake".into(),
                        tokens_before: budget.tokens_before,
                        tokens_after: pruned.tokens_after,
                    });
                    pending_shake = Some(pruned);
                }
                // 无可裁内容是正常分支；归档、存储等故障不能绕过。
                Err(CoreError::ContextOverflow(_)) => {}
                Err(error) => return Err(error),
            }
        }
        op.emit(SessionUpdate::ContextCompactionStarted);
        started = true;
        // 摘要输入取自裁剪前的视图；尾部边界与原文证据以会话中已提交的记录为准。
        let after_shake;
        let state = if pending_shake.is_some() {
            after_shake = inner
                .sessions
                .get(session_id)
                .await?
                .state
                .lock()
                .await
                .clone();
            &after_shake
        } else {
            state
        };
        let summary_input = SoftInput {
            state,
            budget: summary_budget,
            ..input
        };
        let summarized = match config.compaction.method {
            CompactionMethod::Moc => soft::compact(summary_input, required_tokens).await,
            CompactionMethod::Eocc => eocc::compact(summary_input).await,
            CompactionMethod::GrokBuild => grok_build::compact(summary_input).await,
        };
        let result = match (summarized, pending_shake) {
            (Ok(result), _) => result,
            (Err(error), None) => return Err(error),
            (Err(error), Some(pruned)) => {
                // 本地裁剪已写入磁盘，即使模型失败也要补上对应检查点。
                let result = pruned.commit(inner, budget).await?;
                if matches!(
                    error,
                    CoreError::Protocol(_)
                        | CoreError::Cancelled
                        | CoreError::Llm(moc_llm::LlmError::Guard(_))
                ) {
                    return Err(error);
                }
                tracing::warn!(session_id, %error, "模型摘要失败，仅保留已提交的本地裁剪");
                result
            }
        };
        Ok(CompactReport {
            created_headroom: result.tokens_after <= required_tokens,
            result,
        })
    }
    .await;

    // 一次压缩尝试只报一个终态：中间方法（例如 shake）成功了但没腾出空间时，
    // 不提前替换进行中提示，等最终结果出来再收尾。
    match &outcome {
        Ok(report) => {
            op.emit(SessionUpdate::ContextCompacted {
                entry_id: report.result.entry_id.clone(),
                duration_ms: report.result.duration_ms,
                method: report.result.method.clone(),
                model: report.result.model.clone(),
                tokens_before: report.result.tokens_before,
                tokens_after: report.result.tokens_after,
                full: report.result.full,
                stages: report.result.stages.clone(),
            });
        }
        Err(error) if started => {
            op.emit(SessionUpdate::ContextCompactionFailed {
                message: error.to_string(),
            });
        }
        Err(_) => {}
    }
    if let Some(host) = &plugin_host {
        let duration_ms = u64::try_from(compact_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match &outcome {
            Ok(report) => {
                crate::service::plugin_events::after_compaction(
                    host,
                    &plugin_context,
                    reason_name,
                    Some(&report.result.method),
                    Some(report.result.tokens_before),
                    Some(report.result.tokens_after),
                    Some(report.result.full),
                    duration_ms,
                    None,
                )
                .await;
            }
            Err(error) => {
                crate::service::plugin_events::after_compaction(
                    host,
                    &plugin_context,
                    reason_name,
                    None,
                    None,
                    None,
                    None,
                    duration_ms,
                    Some(&error.to_string()),
                )
                .await;
            }
        }
    }
    outcome
}

/// 各摘要算法的公共输入；具体实现决定历史保留方式与提示词。
pub(crate) struct SoftInput<'a> {
    /// 负责执行本次摘要请求的采样器（可能使用用户指定的独立压缩模型）。
    pub sampler: &'a sample::Sampler<'a>,
    /// 会话当前使用的主模型：容量预算、尾段保留与压缩前后 token 统计均以其为准。
    pub session_model: &'a crate::ResolvedModel,
    pub op: &'a OperationContext,
    pub state: &'a crate::session::state::SessionState,
    /// 本次裁剪前交给摘要模型的有效上下文（指令消息已在 sampler 中）。
    pub messages: &'a [Message],
    pub instructions: Option<&'a str>,
    /// 已批准但尚未发出执行提示的计划。正文只用于本地提取步号，提醒只引用 URI。
    pub plan: Option<&'a PlanInfo>,
    pub budget: CompactionBudget,
}

pub(crate) struct Checkpoint {
    pub started_at: std::time::Instant,
    /// 生成 checkpoint 的方法；复用摘要时保留它，以维持对应的回放形状。
    pub method: String,
    /// 生成 checkpoint 的模型；复用摘要时保留原来的来源。
    pub model: Option<String>,
    pub summary: String,
    /// 本次归档入口与运行时快照；下次裁剪不能继承。
    pub reminder: Option<String>,
    pub first_kept_id: Option<String>,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// 本次压缩是否重新生成了摘要；`false` 表示只裁剪历史（`shake`）。
    pub full: bool,
    /// 之前步骤已完成的阶段；`record_compaction` 在此基础上追加本步骤。
    pub stages: Vec<CompactStage>,
    pub instructions: Option<String>,
    /// 原地裁剪时记录锚点前释放的本地 token 数；折叠写入或重新生成摘要时作废锚点。
    pub pruned_tokens: Option<u64>,
}

pub(crate) async fn record_compaction(
    inner: &CoreInner,
    session_id: &str,
    checkpoint: Checkpoint,
) -> Result<CompactResult, CoreError> {
    let Checkpoint {
        started_at,
        method,
        model,
        summary,
        reminder,
        first_kept_id,
        tokens_before,
        tokens_after,
        full,
        mut stages,
        instructions,
        pruned_tokens,
    } = checkpoint;
    // 本步骤接在已完成阶段之后：阶段链首尾相接，末段终点就是整次压缩的终点。
    let stage_before = stages
        .last()
        .map_or(tokens_before, |stage| stage.tokens_after);
    stages.push(CompactStage {
        // 阶段名取本次实际执行的步骤：摘要步与 checkpoint 方法同名；纯裁剪步固定为
        // `shake`——它的 `method` 可能复用上一份摘要，不能当步骤名。
        method: if full {
            method.clone()
        } else {
            "shake".to_owned()
        },
        tokens_before: stage_before,
        tokens_after,
    });
    debug_assert!(
        stages
            .first()
            .is_some_and(|stage| stage.tokens_before == tokens_before)
    );
    debug_assert!(
        stages
            .windows(2)
            .all(|pair| pair[0].tokens_after == pair[1].tokens_before)
    );
    inner.reset_loaded_skills(session_id).await;
    let summary_chars = summary.chars().count().min(u32::MAX as usize) as u32;
    let duration_ms = Some(u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX));
    let summary_model = full.then(|| model.clone()).flatten();
    let entry = inner
        .sessions
        .append(
            session_id,
            EntryPayload::Compaction {
                method: method.clone(),
                summary,
                first_kept_id,
                tokens_before,
                tokens_after,
                duration_ms,
                instructions,
                model,
                reminder,
                pruned_tokens,
                full,
                stages: stages.clone(),
            },
        )
        .await?;
    // 本次压缩已经提交，提前生成的摘要对后续压缩都不再有效。
    inner.runtime(session_id).await.grok_prefire.clear();
    Ok(CompactResult {
        entry_id: Some(entry.id().to_owned()),
        duration_ms,
        method,
        model: summary_model,
        tokens_before,
        tokens_after,
        full,
        summary_chars,
        stages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::entries::{Entry, EntryPayload, SessionOrigin};
    use crate::session::state::SessionState;
    use moc_protocol::methods::{SessionEngine, SessionPermission};

    const MODEL_BASE: &str = "[models.roles]\ndefault='p/m'\nexplore='p/m'\nplan='p/m'\n[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.m]\n";

    #[test]
    fn token_estimator_and_threshold_modes() {
        // 默认词表为 o200k_base：真实 BPE 计数。
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("hello world"), 2);
        assert!(estimate_tokens("abcd你好") > 0);
        let tokens =
            config_with("\n[compaction]\nthreshold = { mode = 'tokens', value = 50000 }\n");
        assert_eq!(threshold(&tokens, 200_000), 50_000);
        let percent = config_with("\n[compaction]\nthreshold = { mode = 'percent', value = 80 }\n");
        assert_eq!(threshold(&percent, 200_000), 160_000);
    }

    #[test]
    fn recovery_band_requires_headroom_below_trigger_threshold() {
        let config = test_config();
        assert_eq!(threshold(&config, 200_000), 170_000);
        assert_eq!(recovery_band(&config, 200_000), 136_000);
        assert_eq!(
            required_tokens(&config, 200_000, CompactReason::Threshold),
            136_000
        );
        assert_eq!(
            required_tokens(&config, 200_000, CompactReason::Overflow),
            170_000
        );
        assert_eq!(
            required_tokens(&config, 200_000, CompactReason::Switch),
            136_000
        );
        assert!(165_000 > recovery_band(&config, 200_000));
        assert!(130_000 <= recovery_band(&config, 200_000));

        let fixed = config_with("\n[compaction]\nthreshold = { mode = 'tokens', value = 50000 }\n");
        assert_eq!(recovery_band(&fixed, 200_000), 40_000);
    }

    #[test]
    fn threshold_ignores_max_output_tokens() {
        // 500k 窗口、384k 输出上限：触发线仍是窗口的 85%，不会因输出上限提前压缩。
        let config = config_with("max_output_tokens = 393216\n");
        assert_eq!(threshold(&config, 500_000), 425_000);
    }

    #[test]
    fn local_target_respects_shake_target_and_half_cap() {
        let budget = |tokens_before, fixed_tokens| CompactionBudget {
            tokens_before,
            fixed_tokens,
            started_at: std::time::Instant::now(),
            stages: Vec::new(),
        };
        let default = test_config();
        assert!(default.compaction.shake.enabled);
        let disabled = config_with("\n[compaction.shake]\nenabled = false\n");
        assert!(!disabled.compaction.shake.enabled);
        // 默认只用净容量的 35%；显式目标、热区外回收要求和半容量上限独立生效。
        assert_eq!(
            local_target(&default, 300_000, &budget(260_000, 20_000)),
            102_250
        );
        assert_eq!(
            local_target(&default, 500_000, &budget(430_000, 20_000)),
            161_750
        );
        assert_eq!(
            local_target(&default, 100_000, &budget(90_000, 60_000)),
            42_500
        );
        assert_eq!(
            local_target(&default, 300_000, &budget(60_000, 20_000)),
            50_000
        );
        let narrow =
            config_with("\n[compaction.shake]\ntarget = { mode = 'net_percent', value = 17 }\n");
        assert_eq!(
            local_target(&narrow, 300_000, &budget(260_000, 20_000)),
            59_950
        );

        let percent =
            config_with("\n[compaction.shake]\ntarget = { mode = 'percent', value = 20 }\n");
        assert_eq!(
            local_target(&percent, 300_000, &budget(260_000, 20_000)),
            60_000
        );
        let wide_percent =
            config_with("\n[compaction.shake]\ntarget = { mode = 'percent', value = 60 }\n");
        assert_eq!(
            local_target(&wide_percent, 300_000, &budget(260_000, 20_000)),
            127_500
        );

        let tokens =
            config_with("\n[compaction.shake]\ntarget = { mode = 'tokens', value = 55000 }\n");
        assert_eq!(
            local_target(&tokens, 300_000, &budget(260_000, 20_000)),
            55_000
        );
        let wide_tokens =
            config_with("\n[compaction.shake]\ntarget = { mode = 'tokens', value = 200000 }\n");
        assert_eq!(
            local_target(&wide_tokens, 300_000, &budget(260_000, 20_000)),
            127_500
        );
    }

    #[test]
    fn config_rejects_malformed_thresholds() {
        for suffix in [
            "\n[compaction]\nthreshold = { mode = 'tokens', value = 0 }\n",
            "\n[compaction]\nthreshold = { mode = 'tokens', value = -2 }\n",
            "\n[compaction]\nthreshold = { mode = 'percent', value = 0 }\n",
            "\n[compaction]\nthreshold = { mode = 'percent', value = 101 }\n",
            "\n[compaction]\nthreshold_tokens = 100\n",
            "\n[compaction.shake]\ntarget = { mode = 'net_percent', value = 0 }\n",
            "\n[compaction.shake]\ntarget = { mode = 'net_percent', value = 101 }\n",
            "\n[compaction.shake]\ntarget = { mode = 'percent', value = 0 }\n",
            "\n[compaction.shake]\ntarget = { mode = 'percent', value = 101 }\n",
            "\n[compaction.shake]\ntarget = { mode = 'tokens', value = 0 }\n",
            "\n[compaction.shake]\ntarget = { mode = 'tokens', value = -1 }\n",
        ] {
            assert!(
                load_config(&format!("{MODEL_BASE}{suffix}")).is_err(),
                "{suffix}"
            );
        }
        let Err(error) = load_config(&format!("{MODEL_BASE}context_window = 0\n")) else {
            panic!("context_window = 0 应被拒绝");
        };
        assert!(error.to_string().contains("context_window"), "{error}");
        // 旧版 shake 轮次键应静默忽略，不因 deny_unknown_fields 导致旧配置加载失败。
        let legacy = config_with(
            "\n[compaction.shake]\nkeep_last_prompts = 3\nhard_clear_prompts = 10\nhard_clear_tool_tokens = 45000\n",
        );
        assert_eq!(legacy.compaction.shake.hard_clear_tool_tokens, 45_000);
    }

    #[test]
    fn context_tokens_anchors_calibrates_and_guards_mismatches() {
        let tools = vec![ToolDef {
            name: "demo".into(),
            description: Some("工具描述".into()),
            parameters: serde_json::json!({"type": "object"}),
            strict: None,
        }];
        let messages = vec![Message::user_text("abcd")];
        let fixed = tools_tokens(&tools);
        assert!(fixed > 0);

        // 1. 无锚点时退回本地精确分词估算（含工具定义）。
        let state = SessionState::from_entries(vec![header_entry()]).unwrap();
        let unanchored = context_measurement(&state, &messages, fixed, None);
        assert!(!unanchored.anchored);
        assert_eq!(unanchored.total_tokens, messages_tokens(&messages) + fixed);

        // 2. 有效锚点直接信任上游实测值（不再被 `.max(stored_estimate)` 反向拉高）。
        let header = header_entry();
        let mut state =
            SessionState::from_entries(vec![header.clone(), message_entry(&header)]).unwrap();
        state.anchor = Some(crate::session::state::ContextAnchor {
            model: "gpt-x".into(),
            input_tokens: 1_800,
            replayed_output_tokens: 200,
            transcript_len: state.transcript.len(),
            fixed_tokens: Some(fixed),
            estimated_input_tokens: Some(2_000),
            rewritten_tokens_removed: 0,
            synthetic_rev: state.synthetic_rev,
        });
        let anchored = context_measurement(&state, &messages, fixed, None);
        assert!(anchored.anchored);
        assert_eq!(anchored.total_tokens, 2_000);

        // 3. 固定提示增量（如切换 plan 模式或挂载 MCP 工具）经在线比例 `1800/2000 = 0.9` 校准后计入。
        let with_fixed_delta = context_measurement(&state, &messages, fixed + 200, None);
        assert_eq!(with_fixed_delta.total_tokens, 2_000 + 180);

        // 4. shake 锚点前裁剪量经同一比例扣减，不丢锚点。
        state.anchor.as_mut().unwrap().rewritten_tokens_removed = 1_000;
        let after_shake = context_measurement(&state, &messages, fixed, None);
        assert!(after_shake.anchored);
        assert_eq!(after_shake.total_tokens, 2_000 - 900);

        // 5. 坏中转站返回极小假 usage（est >= 2048 且 input * 4 < est）触发守卫回退本地估算。
        state.anchor = Some(crate::session::state::ContextAnchor {
            model: "gpt-x".into(),
            input_tokens: 1,
            replayed_output_tokens: 0,
            transcript_len: state.transcript.len(),
            fixed_tokens: Some(fixed),
            estimated_input_tokens: Some(4_096),
            rewritten_tokens_removed: 0,
            synthetic_rev: state.synthetic_rev,
        });
        let guarded = context_measurement(&state, &messages, fixed, None);
        assert!(!guarded.anchored);
        assert_eq!(guarded.total_tokens, messages_tokens(&messages) + fixed);

        // 6. 切换模型预览（target model 与 anchor.model 不同）绝不混用旧模型锚点。
        state.anchor = Some(crate::session::state::ContextAnchor {
            model: "other/old-model".into(),
            input_tokens: 50_000,
            replayed_output_tokens: 1_000,
            transcript_len: state.transcript.len(),
            fixed_tokens: Some(fixed),
            estimated_input_tokens: Some(50_000),
            rewritten_tokens_removed: 0,
            synthetic_rev: state.synthetic_rev,
        });
        let mismatch = context_measurement(&state, &messages, fixed, None);
        assert!(!mismatch.anchored);
        assert_eq!(mismatch.total_tokens, messages_tokens(&messages) + fixed);
    }

    #[test]
    fn reasoning_tokens_ignore_opaque_ciphertext_and_prefer_reported_usage() {
        let encrypted = Message {
            role: moc_llm::Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::Reasoning(moc_llm::ReasoningBlock::Item(Box::new(
                    serde_json::json!({
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "Plan next edit"}],
                        "encrypted_content": "A".repeat(40_000),
                    })
                    .into()
                ))),
                ContentPart::Reasoning(moc_llm::ReasoningBlock::Redacted {
                    data: "B".repeat(20_000),
                }),
                ContentPart::Reasoning(moc_llm::ReasoningBlock::ThoughtSignature {
                    signature: "C".repeat(20_000),
                }),
                ContentPart::Reasoning(moc_llm::ReasoningBlock::Text {
                    text: "abcd".into(),
                    signature: Some("D".repeat(20_000)),
                }),
                ContentPart::Text("done".into()),
            ],
        };
        // 密文和签名共 100 KB，不能把估算抬成数万 token。
        let fallback = message_tokens(&encrypted);
        assert!(fallback < 64, "不透明密文不应按明文计入：{fallback}");

        let meta = moc_protocol::ResponseMeta {
            model: "p/m".into(),
            block_ids: Vec::new(),
            text_spans: Vec::new(),
            reasoning_duration_ms: None,
            reasoning_tokens: Some(6499),
        };
        assert_eq!(
            entry_message_tokens(&encrypted, Some(&meta)),
            MESSAGE_TOKEN_OVERHEAD + estimate_tokens("done") + 6499
        );
    }

    #[test]
    fn cached_tokens_preserve_reasoning_tokens_after_repair_tool_history() {
        let header = header_entry();
        let mut state = SessionState::from_entries(vec![header.clone()]).unwrap();
        let call = moc_llm::ToolCall {
            id: "call_repaired_reasoning".into(),
            name: "read".into(),
            arguments: r#"{"path":"src/lib.rs"}"#.into(),
        };
        let assistant = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(header.id().to_owned()),
            at_ms: 2,
            message: Message {
                role: moc_llm::Role::Assistant,
                content: moc_llm::message_content![
                    ContentPart::Reasoning(moc_llm::ReasoningBlock::Redacted {
                        data: "R".repeat(4_000),
                    }),
                    ContentPart::ToolCall(call.clone()),
                ],
            },
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: Some(moc_llm::FinishReason::ToolCalls),
            failure: None,
            bash: None,
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: Some(moc_protocol::ResponseMeta {
                model: "gpt-x".into(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: Some(1_234),
            }),
            user_input: None,
            turn: None,
            context_anchor: None,
        };
        let orig_msg = match &assistant {
            Entry::Message { message, .. } => message.clone(),
            _ => unreachable!(),
        };
        let orig_meta = match &assistant {
            Entry::Message { response, .. } => response.clone(),
            _ => unreachable!(),
        };
        state.apply_entry(assistant);

        // 模拟 repair_tool_history 补入空 Text("") 导致 storage_id 变化。
        let mut repaired = orig_msg.clone();
        repaired.content.insert(0, ContentPart::Text(String::new()));
        assert_ne!(repaired.content.storage_id(), orig_msg.content.storage_id());

        let counter = TokenCounter::for_selector(&state.model);
        let expected = counter.entry_message_tokens(&orig_msg, orig_meta.as_ref());
        assert_eq!(
            cached_message_tokens_vec(&state, &[repaired], counter),
            vec![expected]
        );

        // 若旧思考块已被 strip_reasoning 剥离，即使补了空 Text("") 也绝不能错误加回 reasoning_tokens。
        let stripped_repaired = Message {
            role: moc_llm::Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::Text(String::new()),
                ContentPart::ToolCall(call),
            ],
        };
        let stripped_expected = counter.message_tokens(&stripped_repaired);
        assert_eq!(
            cached_message_tokens_vec(&state, &[stripped_repaired], counter),
            vec![stripped_expected]
        );
        assert!(stripped_expected < expected);

        // 同步校验 projected_writes 经 repair_tool_history 补空 Text("") 后的命中路径。
        let projected = Message {
            role: moc_llm::Role::Assistant,
            content: moc_llm::message_content![
                ContentPart::Reasoning(moc_llm::ReasoningBlock::Redacted {
                    data: "P".repeat(200),
                }),
                ContentPart::ToolCall(moc_llm::ToolCall {
                    id: "call_repaired_reasoning".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"[omitted]"}"#.into(),
                }),
            ],
        };
        let mut projected_repaired = projected.clone();
        projected_repaired
            .content
            .insert(0, ContentPart::Text(String::new()));
        state.set_projected_writes(std::sync::Arc::from([(0, projected.clone())]));
        let projected_expected = counter.entry_message_tokens(&projected, orig_meta.as_ref());
        assert_eq!(
            cached_message_tokens_vec(&state, &[projected_repaired], counter),
            vec![projected_expected]
        );
    }

    #[test]
    fn cached_tokens_reuse_projected_writes_and_wrapped_entries_across_model_switches() {
        use moc_protocol::methods::{AgentMessageMeta, AgentMessageOutcome, BashCommand};

        let header = header_entry();
        let mut state = SessionState::from_entries(vec![header.clone()]).unwrap();

        let user = message_entry(&header);
        let mut parent = user.id().to_owned();
        state.apply_entry(user);

        let bash = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(parent.clone()),
            at_ms: 3,
            message: Message::user_text("cargo test ok\n12 passed"),
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: None,
            failure: None,
            bash: Some(BashCommand {
                command: "cargo test".into(),
                exclude_from_context: false,
            }),
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: None,
            user_input: None,
            turn: None,
            context_anchor: None,
        };
        parent = bash.id().to_owned();
        state.apply_entry(bash);

        let agent = Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text("子代理巡检完成，无回归"),
                tool: None,
                finish_reason: None,
                agent: Some(AgentMessageMeta {
                    from_id: "ses_child_1".into(),
                    from_title: "reviewer".into(),
                    delivery: AgentMessageOutcome::Injected,
                }),
                goal: None,
            },
            parent.clone(),
            4,
        );
        parent = agent.id().to_owned();
        state.apply_entry(agent);

        let write_assistant = Entry::from_payload(
            EntryPayload::Message {
                message: Message {
                    role: moc_llm::Role::Assistant,
                    content: moc_llm::message_content![ContentPart::ToolCall(moc_llm::ToolCall {
                        id: "call_w1".into(),
                        name: "write".into(),
                        arguments: serde_json::json!({
                            "path": "src/big.rs",
                            "content": "pub fn x() {}\n".repeat(200),
                        })
                        .to_string(),
                    })],
                },
                tool: None,
                finish_reason: Some(moc_llm::FinishReason::ToolCalls),
                agent: None,
                goal: None,
            },
            parent.clone(),
            5,
        );
        let write_idx = state.transcript.len();
        parent = write_assistant.id().to_owned();
        state.apply_entry(write_assistant);

        let projected_msg = Message {
            role: moc_llm::Role::Assistant,
            content: moc_llm::message_content![ContentPart::ToolCall(moc_llm::ToolCall {
                id: "call_w1".into(),
                name: "write".into(),
                arguments: serde_json::json!({
                    "path": "src/big.rs",
                    "content": "[omitted; archived]",
                })
                .to_string(),
            })],
        };
        state.set_projected_writes(std::sync::Arc::from([(write_idx, projected_msg.clone())]));

        assert_eq!(state.wrapped_context_messages.len(), 2);
        assert_eq!(state.projected_write_token_counts.len(), 1);

        // 1. 初始词表家族（o200k_base）下回放消息复用 storage_id，缓存计数与即时分词完全一致。
        let replayed = replay::model_messages(&state, None, None);
        let counter_o200k = TokenCounter::for_selector(&state.model);
        let expected_o200k: Vec<u64> = replayed
            .iter()
            .map(|m| counter_o200k.message_tokens(m))
            .collect();
        assert_eq!(
            cached_message_tokens_vec(&state, &replayed, counter_o200k),
            expected_o200k
        );
        assert_eq!(
            state.projected_write_token_counts[0],
            counter_o200k.message_tokens(&projected_msg)
        );

        // 2. 跨词表家族查询（不修改 state）时，自动回退按目标词表重算，仍保持精确一致。
        let counter_claude = TokenCounter::for_selector("anthropic/claude-sonnet-4-5");
        let expected_claude: Vec<u64> = replayed
            .iter()
            .map(|m| counter_claude.message_tokens(m))
            .collect();
        assert_eq!(
            cached_message_tokens_vec(&state, &replayed, counter_claude),
            expected_claude
        );

        // 3. 切换会话模型到不同词表家族后，transcript_token_counts 与 projected_write_token_counts 同步重算。
        state.apply_entry(Entry::from_payload(
            EntryPayload::ModelChange {
                model: "anthropic/claude-sonnet-4-5".into(),
            },
            parent,
            6,
        ));
        assert_eq!(state.transcript_token_encoding, counter_claude.encoding);
        assert_eq!(
            state.projected_write_token_counts[0],
            counter_claude.message_tokens(&projected_msg)
        );
        let replayed_after = replay::model_messages(&state, None, None);
        assert_eq!(
            cached_message_tokens_vec(&state, &replayed_after, counter_claude),
            expected_claude
        );
    }

    #[test]
    fn context_measurement_anchored_short_circuit_matches_full_scan() {
        let header = header_entry();
        let mut state = SessionState::from_entries(vec![header.clone()]).unwrap();

        let user1 = message_entry(&header);
        let mut parent = user1.id().to_owned();
        state.apply_entry(user1);

        let fixed = 320u64;
        let counter = TokenCounter::for_selector(&state.model);
        let history1 = replay::model_messages(&state, None, None);
        let turn1_local = fixed + cached_messages_tokens_with(&state, &history1, counter);
        assert_eq!(
            context_measurement(&state, &history1, fixed, None),
            ContextMeasurement {
                total_tokens: turn1_local,
                local_total_tokens: turn1_local,
                anchored: false,
            }
        );

        // 写入一条带上游锚点的 assistant 回复，并追加工具结果作为锚点后的尾部消息。
        let assistant1 = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(parent.clone()),
            at_ms: 3,
            message: Message::assistant_text("Investigating the token cache path now."),
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: Some(moc_llm::FinishReason::Stop),
            failure: None,
            bash: None,
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: Some(moc_protocol::ResponseMeta {
                model: "gpt-x".into(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            }),
            user_input: None,
            turn: None,
            context_anchor: Some(Box::new(crate::session::entries::PersistedContextAnchor {
                model: "gpt-x".into(),
                input_tokens: turn1_local + 40,
                replayed_output_tokens: 25,
                fixed_tokens: fixed,
                estimated_input_tokens: turn1_local,
            })),
        };
        parent = assistant1.id().to_owned();
        state.apply_entry(assistant1);

        let user2 = Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text("Please also check projected_writes and bash entries."),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            parent,
            4,
        );
        state.apply_entry(user2);

        let history2 = replay::model_messages(&state, None, None);
        let full_history_tokens = cached_messages_tokens_with(&state, &history2, counter);

        // 1. 锚点有效（含尾部与 fixed_delta）：短路结果与全量扫描严格一致。
        for candidate_fixed in [fixed, fixed + 128] {
            let fast = context_measurement(&state, &history2, candidate_fixed, None);
            let full = context_measurement_from_local(
                &state,
                full_history_tokens,
                candidate_fixed,
                None,
                counter,
            );
            assert!(fast.anchored);
            assert_eq!(fast, full);
        }

        // 2. 计划状态变化后，local_total_tokens 仍与全量扫描一致。
        let first_id = state.transcript[0].id.clone();
        let parent_for_plan = state.last_entry_id.clone();
        state.apply_entry(Entry::from_payload(
            EntryPayload::Plan {
                contract: None,
                plan_id: "plan_1".into(),
                title: "Cache Fix".into(),
                path: "local://plan_1.md".into(),
                markdown: "# Plan\nTrack synthetic message revisions precisely.".repeat(20),
                status: moc_protocol::methods::PlanStatus::Approved,
                version: 1,
                previous_plan_id: None,
                review: None,
            },
            parent_for_plan,
            5,
        ));
        let history_with_plan = replay::model_messages(&state, None, None);
        assert_eq!(
            history_with_plan, history2,
            "仅批准、未在本会话执行，不注入计划"
        );
        let plan_full_tokens = cached_messages_tokens_with(&state, &history_with_plan, counter);
        let plan_fast = context_measurement(&state, &history_with_plan, fixed, None);
        let plan_full =
            context_measurement_from_local(&state, plan_full_tokens, fixed, None, counter);
        assert!(plan_fast.anchored);
        assert_eq!(plan_fast, plan_full);

        // 3. shake 保留锚点但写入 summary_reminder 时同样回退全量扫描，避免 local_total_tokens 漂移。
        let parent_for_shake = state.last_entry_id.clone();
        state.apply_entry(Entry::from_payload(
            EntryPayload::Compaction {
                method: "shake".into(),
                summary: String::new(),
                first_kept_id: Some(first_id),
                tokens_before: 1_000,
                tokens_after: 950,
                duration_ms: Some(1),
                instructions: None,
                model: None,
                reminder: Some(
                    "Archive index: session://archive/1\nActive reminders...".repeat(10),
                ),
                pruned_tokens: Some(0),
                full: false,
                stages: Vec::new(),
            },
            parent_for_shake,
            6,
        ));
        let history_after_shake = replay::model_messages(&state, None, None);
        let shake_full_tokens = cached_messages_tokens_with(&state, &history_after_shake, counter);
        let shake_fast = context_measurement(&state, &history_after_shake, fixed, None);
        let shake_full =
            context_measurement_from_local(&state, shake_full_tokens, fixed, None, counter);
        assert!(shake_fast.anchored);
        assert_eq!(shake_fast, shake_full);

        // 4. 旧日志兼容锚点（estimated_input_tokens = None）自动回退全量扫描，结果仍一致。
        state.anchor.as_mut().unwrap().estimated_input_tokens = None;
        let legacy_fast = context_measurement(&state, &history_after_shake, fixed, None);
        let legacy_full =
            context_measurement_from_local(&state, shake_full_tokens, fixed, None, counter);
        assert!(legacy_fast.anchored);
        assert_eq!(legacy_fast, legacy_full);
    }

    fn header_entry() -> Entry {
        Entry::header(
            "ses_123456789abc".into(),
            "/tmp".into(),
            "gpt-x".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            "t".into(),
            1,
        )
    }

    fn message_entry(header: &Entry) -> Entry {
        Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text("hi"),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            header.id().to_owned(),
            2,
        )
    }

    fn load_config(body: &str) -> Result<ResolvedConfig, crate::error::CoreError> {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("home")).unwrap();
        std::fs::write(directory.path().join("home/config.toml"), body).unwrap();
        ResolvedConfig::load(&crate::CoreConfig {
            home: directory.path().join("home"),
            cwd: directory.path().to_owned(),
            user_home: Some(directory.path().join("userhome")),
            overlays: Vec::new(),
            session_dir: None,
            client: moc_llm::Client::new(),
            ptc_worker: None,
        })
    }

    fn config_with(suffix: &str) -> ResolvedConfig {
        load_config(&format!("{MODEL_BASE}{suffix}")).unwrap()
    }

    fn test_config() -> ResolvedConfig {
        config_with("")
    }
}
