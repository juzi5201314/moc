//! 上下文压缩：token 估算与预算、按 `compaction.method` 选择压缩管线、提交 checkpoint。
//!
//! `moc` 先本地修剪再摘要；`grok_build` 复刻 Grok Build；`eocc` 实验性地
//! 用任务原文与有界交接状态替换历史。

pub mod archive;
mod digest;
mod eocc;
pub mod grok_build;
mod guard;
pub mod images;
pub mod replay;
pub(crate) mod sample;
pub mod shake;
pub mod soft;
mod tail;

use crate::service::operation::{ClientCapabilitySnapshot, OperationContext};
use moc_llm::{ContentPart, Message, ToolDef};
use moc_protocol::methods::{CompactResult, CompactStage, SessionEngine, SessionUpdate};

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

    pub fn prefix_within_tokens<'a>(self, text: &'a str, budget: u64) -> &'a str {
        self.encoding.prefix_within_tokens(text, budget)
    }

    pub fn message_tokens(self, message: &Message) -> u64 {
        message.content.with_parts(|parts| {
            MESSAGE_TOKEN_OVERHEAD
                .saturating_add(parts.iter().map(|part| self.content_part_tokens(part)).sum())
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
    message.content.with_parts(|parts| {
        parts.iter().any(|part| match part {
            ContentPart::Image { .. } => true,
            ContentPart::ToolResult(result) => !result.images.is_empty(),
            _ => false,
        })
    })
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
        && (counter.protocol.is_none() || !message_has_image(&entry.message))
    {
        return state.transcript_token_counts[index];
    }
    entry.context_message().map_or(0, |message| {
        counter.entry_message_tokens(&message, entry.response.as_ref())
    })
}

/// 逐条返回 `messages` 在 `counter` 下的缓存命中计数（顺序与 `messages` 一一对应）。
///
/// 指针只在这次借用期间作为共享正文的身份，缓存不跨快照或进程保存。
/// bash/代理消息有包装文本，不能用原消息内容的身份匹配其计数。
pub(crate) fn cached_message_tokens_vec(
    state: &crate::session::state::SessionState,
    messages: &[Message],
    counter: TokenCounter,
) -> Vec<u64> {
    let start = replay::visible_history_start(state);
    let counts: std::collections::HashMap<_, _> = state.transcript[start..]
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.bash.is_none() && entry.agent.is_none())
        .map(|(offset, entry)| {
            (
                entry.message.content.storage_id(),
                entry_tokens_for(state, start + offset, counter),
            )
        })
        .collect();
    messages
        .iter()
        .map(|message| {
            counts
                .get(&message.content.storage_id())
                .copied()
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
    /// 指令消息开头的静态块数；摘要请求沿用同样的缓存断点位置。
    pub static_prefix: Vec<usize>,
    /// 该模型可用的工具定义。
    pub tools: Vec<ToolDef>,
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
    let skill_flags = inner.builtin_skill_flags_for_caps(
        &effective_caps,
        state.session.is_subagent(),
    );
    let skills = inner.session_skills(cwd, skill_flags)?;
    let summary = inner.mcp_summary(config).await?;
    let plugins = inner.project_plugins(cwd).await?;
    let tool_scope = crate::tools::ToolScope::for_session(
        state,
        config,
        crate::agents::roles::descriptions_for(
            inner,
            config,
            &plugins,
            state.session.agent_preset.as_deref(),
        ),
    );
    let ask_supported = inner.ask_available_for_caps(&effective_caps, state.session.autonomy);
    let tool_declarations = inner
        .tool_declarations(state.engine, config, ask_supported, tool_scope.clone())
        .await?;
    let context_files = inner.project_context_files(&state.session.id, cwd).await;
    let plugin_prompt = plugins
        .prompt_text(&crate::service::plugin_context(state, &model.selector))
        .await;
    // 子代理的身份与任务块在普通请求里进系统提示；压缩请求必须复用同一段前缀。
    let subagent = crate::agents::subagent_prompt(inner, &state.session.id).await;
    let webui = !state.session.is_subagent() && effective_caps.frontend == "webui";
    let web_widgets = skill_flags.web_widgets;
    let web_sketches = skill_flags.web_sketches;
    let prompt = crate::system_prompt::build(
        config,
        model,
        cwd,
        &context_files,
        &skills,
        &summary,
        &tool_declarations,
        &plugin_prompt,
        subagent.as_ref().map(|prompt| prompt.block.as_str()),
        webui,
        &effective_caps.frontend,
        web_widgets,
        web_sketches,
    );
    let system = prompt.messages;
    let plugins = inner.plugin_tools(cwd).await;
    let tools = inner
        .tools
        .definitions(state.engine, ask_supported, config, tool_scope, &plugins);
    let messages = replay::model_messages(state, None, Some(model));
    let counter = TokenCounter::for_model(model);
    let fixed_tokens = counter
        .messages_tokens(&system)
        .saturating_add(counter.tools_tokens(&tools));
    let tokens = context_tokens(state, &messages, fixed_tokens, Some(model));
    Ok(ModelContext {
        system,
        static_prefix: prompt.static_prefix,
        tools,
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
/// 对无内嵌词表的模型家族（如 Gemini）或带特殊帧开销的兼容网关，第 1 轮响应后即可自动收敛增量误差。
pub(crate) fn anchor_scale(anchor: &crate::session::state::ContextAnchor) -> f64 {
    const MIN_CALIBRATION_ESTIMATE: u64 = 1024;
    let Some(est) = anchor.estimated_input_tokens.filter(|&est| est >= MIN_CALIBRATION_ESTIMATE)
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

/// 统一上下文测算：
/// - `history_messages` 为除系统提示外的可见历史消息；`fixed_tokens` 为系统提示与工具定义之和。
/// - 存在匹配当前目标模型的有效上游锚点时，以 `input_tokens + replayed_output_tokens` 为真值基准，
///   仅对锚点之后的尾部消息、`fixed_delta`（系统提示/工具 schema 变化）与 `shake` 锚点前裁剪量做在线校准增量；
/// - 仅当无锚点、模型不匹配、或上游返回明显异常的极小假值（本地估算 ≥2048 且上游不足估算 1/4）时退回本地估算。
pub(crate) fn context_measurement(
    state: &crate::session::state::SessionState,
    history_messages: &[Message],
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
) -> ContextMeasurement {
    let counter = model
        .map(TokenCounter::for_model)
        .unwrap_or_else(|| TokenCounter::for_selector(&state.model));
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
    let fallback = ContextMeasurement {
        total_tokens: local_total_tokens,
        local_total_tokens,
        anchored: false,
    };
    let Some(anchor) = state.anchor.as_ref() else {
        return fallback;
    };
    if anchor.input_tokens == 0
        || anchor.transcript_len == 0
        || anchor.transcript_len > state.transcript.len()
    {
        return fallback;
    }
    let target_selector = model
        .map(|m| crate::config::model::request_selector(&m.selector))
        .unwrap_or_else(|| crate::config::model::request_selector(&state.model));
    if anchor.model != target_selector {
        return fallback;
    }
    // 坏中转站若返回假极小 usage（如 1 token），避免误锚导致永远不触发压缩。
    if let Some(est) = anchor.estimated_input_tokens
        && est >= 2048
        && anchor.input_tokens.saturating_mul(4) < est
    {
        return fallback;
    }

    let scale = anchor_scale(anchor);
    let tail_raw: u64 = (anchor.transcript_len..state.transcript.len())
        .map(|idx| entry_tokens_for(state, idx, counter))
        .sum();
    let fixed_delta_raw = anchor
        .fixed_tokens
        .map_or(0i64, |anchor_fixed| fixed_tokens as i64 - anchor_fixed as i64);
    let base = anchor
        .input_tokens
        .saturating_add(anchor.replayed_output_tokens);
    let adjusted = i128::from(base)
        + i128::from(calibrate_u64(tail_raw, scale))
        + i128::from(calibrate_i64(fixed_delta_raw, scale))
        - i128::from(calibrate_u64(anchor.rewritten_tokens_removed, scale));
    ContextMeasurement {
        total_tokens: adjusted.max(0) as u64,
        local_total_tokens,
        anchored: true,
    }
}

pub(crate) fn context_tokens(
    state: &crate::session::state::SessionState,
    history_messages: &[Message],
    fixed_tokens: u64,
    model: Option<&crate::ResolvedModel>,
) -> u64 {
    context_measurement(state, history_messages, fixed_tokens, model).total_tokens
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

/// 自动压缩后占用必须降到触发线的这个百分比以下（参考 OMP 的 0.8 recovery band）。
const RECOVERY_BAND_PERCENT: u64 = 80;

pub(crate) fn recovery_band(config: &ResolvedConfig, context_window: u64) -> u64 {
    threshold(config, context_window).saturating_mul(RECOVERY_BAND_PERCENT) / 100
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

/// 按配置依次尝试各压缩方法；用户给的压缩指令只交给摘要模型。
pub(crate) async fn manual(
    inner: &CoreInner,
    op: &OperationContext,
    session_id: &str,
    instructions: Option<&str>,
    model_selector: Option<&str>,
    plan: Option<&str>,
) -> Result<CompactResult, CoreError> {
    compact(
        inner,
        op,
        session_id,
        CompactReason::Manual,
        instructions,
        model_selector,
        plan,
    )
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
    plan: Option<&str>,
) -> Result<CompactReport, CoreError> {
    let record = inner.sessions.get(session_id).await?;
    let mut state = record.state.lock().await.clone();
    let config = inner.project_config(std::path::Path::new(&state.session.cwd))?;
    if !config.compaction.enabled {
        return Err(CoreError::Tool(
            "NotSupported: compaction is disabled".into(),
        ));
    }
    let model = config
        .resolve_model(model_selector.unwrap_or(&state.model))?
        .with_fast_mode(state.session.fast_mode);
    let measured = model_context(inner, &op.capabilities, &state, &config, &model).await?;
    let compact_started = std::time::Instant::now();
    let budget = CompactionBudget {
        tokens_before: measured.tokens,
        fixed_tokens: measured.fixed_tokens,
        started_at: compact_started,
        stages: Vec::new(),
    };
    let required_tokens = required_tokens(&config, model.context_window, reason);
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
        &model.selector,
        state.session.is_subagent(),
    );
    if let Some(host) = &plugin_host {
        crate::service::plugin_events::before_compaction(
            host,
            &plugin_context,
            reason_name,
            instructions,
            Some(&model.selector),
        )
        .await;
    }
    // 只有真正要等上游模型的压缩才让前端开始计时；纯本地裁剪瞬时可成。
    let mut started = false;
    let outcome: Result<CompactReport, CoreError> = async {
        if instructions.is_some() || config.compaction.method != CompactionMethod::Moc {
            op.emit(SessionUpdate::ContextCompactionStarted);
            started = true;
            let result = summarize(SoftInput {
                inner,
                op,
                state: &state,
                config: &config,
                model: &model,
                system: &measured.system,
                static_prefix: &measured.static_prefix,
                tools: &measured.tools,
                instructions,
                plan,
                budget,
            })
            .await?;
            return Ok(CompactReport {
                created_headroom: result.tokens_after <= required_tokens,
                result,
            });
        }

        // moc 固定先本地修剪，空间不足时再生成摘要。
        let steps = [PipelineStep::Shake, PipelineStep::Summarize];
        let mut failures = Vec::with_capacity(steps.len());
        // shake 的剪枝已提交、checkpoint 还没写：够空间就立刻提交；不够则记为已完成阶段
        // 交给摘要步带上，摘要失败时再补提交，保证「剪枝已提交 ⇒ 有 checkpoint」。
        let mut pending_shake = None;
        // 摘要步的预算：shake 完成后把它的阶段接在后面。
        let mut summarize_budget = budget.clone();
        for step in steps {
            // 只有真正要等上游模型的步骤才值得让前端开始计时：shake 是本地
            // 裁剪，不该先闪一条“压缩中”。
            let waits_for_model = matches!(step, PipelineStep::Summarize);
            if waits_for_model && !started {
                op.emit(SessionUpdate::ContextCompactionStarted);
                started = true;
            }
            match step {
                PipelineStep::Shake => {
                    match shake::prune_session(inner, session_id, &config, &model, &budget).await {
                        Ok(pruned) if pruned.tokens_after <= required_tokens => {
                            let result = pruned.commit(inner, &budget).await?;
                            return Ok(CompactReport {
                                created_headroom: true,
                                result,
                            });
                        }
                        Ok(pruned) => {
                            summarize_budget.stages.push(CompactStage {
                                method: "shake".to_owned(),
                                tokens_before: budget.tokens_before,
                                tokens_after: pruned.tokens_after,
                            });
                            pending_shake = Some(pruned);
                            state = record.state.lock().await.clone();
                        }
                        // 存储失败不是「无内容可裁剪」；不能在归档失败后继续花费模型请求。
                        Err(error @ (CoreError::Io(_) | CoreError::Session(_))) => return Err(error),
                        Err(error) => {
                            tracing::warn!(session_id, step = ?step, %error, "压缩步骤失败，改用下一步");
                            failures.push(format!("{step:?}: {error}"));
                            // 失败的步骤可能已经改写了 transcript（shake 会整体重写）或写入了 usage：
                            // 后面的步骤必须基于当前状态，否则会用旧快照覆盖这期间追加的 entry。
                            state = record.state.lock().await.clone();
                        }
                    }
                }
                PipelineStep::Summarize => {
                    let result = summarize(SoftInput {
                        inner,
                        op,
                        state: &state,
                        config: &config,
                        model: &model,
                        system: &measured.system,
                        static_prefix: &measured.static_prefix,
                        tools: &measured.tools,
                        instructions,
                        plan,
                        budget: summarize_budget.clone(),
                    })
                    .await;
                    match result {
                        Ok(result) => {
                            return Ok(CompactReport {
                                created_headroom: result.tokens_after <= required_tokens,
                                result,
                            });
                        }
                        Err(error) => {
                            // 摘要失败时 shake 的剪枝已经提交：先补上它的 checkpoint。
                            let shake_result = match pending_shake.take() {
                                Some(pruned) => Some(pruned.commit(inner, &budget).await?),
                                None => None,
                            };
                            if matches!(
                                error,
                                CoreError::Protocol(_)
                                    | CoreError::Cancelled
                                    | CoreError::Llm(moc_llm::LlmError::Guard(_))
                            ) {
                                return Err(error);
                            }
                            tracing::warn!(session_id, step = ?step, %error, "压缩步骤失败，改用下一步");
                            failures.push(format!("{step:?}: {error}"));
                            // 本地裁剪已经生效且没有摘要可回退：它就是本次压缩的终态。
                            if let Some(result) = shake_result {
                                return Ok(CompactReport {
                                    created_headroom: result.tokens_after <= required_tokens,
                                    result,
                                });
                            }
                        }
                    }
                }
            }
        }
        Err(CoreError::ContextOverflow(format!(
            "所有压缩方法都失败了（{reason:?}）：{}",
            failures.join("；")
        )))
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
    pub inner: &'a CoreInner,
    pub op: &'a OperationContext,
    pub state: &'a crate::session::state::SessionState,
    pub config: &'a ResolvedConfig,
    pub model: &'a crate::ResolvedModel,
    pub system: &'a [Message],
    pub static_prefix: &'a [usize],
    pub tools: &'a [ToolDef],
    pub instructions: Option<&'a str>,
    /// 审批执行时传入的待执行计划 markdown；`None` 时使用已批准计划。
    pub plan: Option<&'a str>,
    pub budget: CompactionBudget,
}

/// 压缩管线的组成步骤：摘要步是唯一需要等上游模型的步骤。
#[derive(Debug, Clone, Copy)]
enum PipelineStep {
    /// moc 管线的本地修剪。
    Shake,
    /// 按 `compaction.method` 分发到对应摘要实现。
    Summarize,
}

/// 按 `compaction.method` 分发摘要实现。
async fn summarize(input: SoftInput<'_>) -> Result<CompactResult, CoreError> {
    let method = input.config.compaction.method;
    match method {
        CompactionMethod::Eocc => eocc::compact(input).await,
        CompactionMethod::Moc => {
            let SoftInput {
                inner,
                op,
                state,
                config,
                model,
                system,
                static_prefix,
                tools,
                instructions,
                plan,
                budget,
            } = input;
            soft::compact(soft::SoftContext {
                inner,
                op,
                state,
                config,
                model,
                system,
                static_prefix,
                tools,
                instructions,
                plan,
                budget,
            })
            .await
        }
        CompactionMethod::GrokBuild => {
            let SoftInput {
                inner,
                op,
                state,
                config,
                model,
                system,
                static_prefix,
                tools,
                instructions,
                budget,
                ..
            } = input;
            grok_build::compact(grok_build::GrokBuildContext {
                inner,
                op,
                state,
                config,
                model,
                system,
                static_prefix,
                tools,
                instructions,
                budget,
            })
            .await
        }
    }
}

/// checkpoint 的历史归档方式。
pub(crate) enum HistoryArchive {
    /// 记录 checkpoint 时按当前状态写出压缩前的历史，并把运行状态（todos/jobs）
    /// 一并追加进摘要。
    Write,
    /// 调用方已追加归档指引并核算最终预算，不再改写摘要。
    Prepared,
    /// 归档并追加历史指引，但不追加运行状态块；全替换算法单独携带提醒。
    WriteWithoutRuntime,
    /// 调用方已在改写 transcript 前完成归档，直接用它的结果。
    Precomputed(Option<String>),
}

pub(crate) struct Checkpoint {
    pub started_at: std::time::Instant,
    /// 生成 checkpoint 的方法；沿用摘要时保留它，以维持对应的回放形状。
    pub method: String,
    /// 生成 checkpoint 的模型；沿用摘要时保留原来的来源。
    pub model: Option<String>,
    pub summary: String,
    /// 全替换算法附带的运行时状态提醒；其它方法为 `None`。
    pub reminder: Option<String>,
    pub first_kept_id: Option<String>,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// 本次压缩是否重新生成了摘要；`false` 表示只裁剪历史（`shake`）。
    pub full: bool,
    /// 之前步骤已完成的阶段；`record_compaction` 在此基础上追加本步骤。
    pub stages: Vec<CompactStage>,
    pub instructions: Option<String>,
    pub archive: HistoryArchive,
    /// `shake` 局部裁剪在当前锚点之前释放的本地 token 数；完整摘要压缩为 `None`。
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
        mut summary,
        reminder,
        first_kept_id,
        tokens_before,
        tokens_after,
        full,
        mut stages,
        instructions,
        archive,
        pruned_tokens,
    } = checkpoint;
    // 本步骤接在已完成阶段之后：阶段链首尾相接，末段终点就是整次压缩的终点。
    let stage_before = stages.last().map_or(tokens_before, |stage| stage.tokens_after);
    stages.push(CompactStage {
        // 阶段名取本次实际执行的步骤：摘要步与 checkpoint 方法同名；纯裁剪步固定为
        // `shake`——它的 `method` 可能沿用上一份摘要，不能当步骤名。
        method: if full { method.clone() } else { "shake".to_owned() },
        tokens_before: stage_before,
        tokens_after,
    });
    debug_assert!(stages.first().is_some_and(|stage| stage.tokens_before == tokens_before));
    debug_assert!(stages.windows(2).all(|pair| pair[0].tokens_after == pair[1].tokens_before));
    append_runtime_checkpoint(inner, session_id, &mut summary, archive).await?;
    inner.reset_loaded_skills(session_id).await;
    let summary_chars = summary.chars().count().min(u32::MAX as usize) as u32;
    let duration_ms = Some(u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX));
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
        tokens_before,
        tokens_after,
        full,
        summary_chars,
        stages,
    })
}

async fn append_runtime_checkpoint(
    inner: &CoreInner,
    session_id: &str,
    summary: &mut String,
    archive: HistoryArchive,
) -> Result<(), CoreError> {
    if matches!(archive, HistoryArchive::Prepared) {
        return Ok(());
    }
    let record = inner.sessions.get(session_id).await?;
    let state = record.state.lock().await.clone();
    let write_runtime = !matches!(archive, HistoryArchive::WriteWithoutRuntime);
    let archive_uri = match archive {
        HistoryArchive::Write | HistoryArchive::WriteWithoutRuntime => {
            archive::write(&record.paths, &state).await?
        }
        HistoryArchive::Precomputed(uri) => uri,
        HistoryArchive::Prepared => unreachable!("已准备的 checkpoint 在入口返回"),
    };
    let jobs = inner.runtime(session_id).await.jobs.background();
    if archive_uri.is_none() && (!write_runtime || (state.todos.is_empty() && jobs.is_empty())) {
        return Ok(());
    }
    if let Some(uri) = archive_uri {
        summary.push_str("\n\n<compaction-history>Full pre-compaction history is archived at ");
        summary.push_str(&uri);
        summary.push_str("; read this index when exact details are needed.</compaction-history>");
    }
    let has_runtime_state = write_runtime && (!state.todos.is_empty() || !jobs.is_empty());
    if has_runtime_state {
        summary.push_str("\n\n<compaction-runtime>\n");
        if !state.todos.is_empty() {
            summary.push_str("Structured todo state (current snapshot):\n");
            summary.push_str(&serde_json::to_string(&state.todos).map_err(|error| {
                CoreError::Session(format!(
                    "failed to serialize compaction todo state: {error}"
                ))
            })?);
            summary.push('\n');
        }
        for job in jobs {
            let status = match job.exit_code {
                Some(code) => format!("{}({code})", crate::tools::job::wire(job.status)),
                None => crate::tools::job::wire(job.status),
            };
            summary.push_str(&format!(
                "Background job {} [{} lifecycle={} origin={} stalled={}]: {}\n",
                job.job_id,
                status,
                crate::tools::job::wire(job.lifecycle),
                crate::tools::job::wire(job.origin),
                job.stalled,
                job.command
            ));
        }
        summary.push_str("</compaction-runtime>");
    }
    Ok(())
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
    fn config_rejects_malformed_thresholds() {
        for suffix in [
            "\n[compaction]\nthreshold = { mode = 'tokens', value = 0 }\n",
            "\n[compaction]\nthreshold = { mode = 'tokens', value = -2 }\n",
            "\n[compaction]\nthreshold = { mode = 'percent', value = 0 }\n",
            "\n[compaction]\nthreshold = { mode = 'percent', value = 101 }\n",
            "\n[compaction]\nthreshold_tokens = 100\n",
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
