use serde::{Deserialize, Serialize};

/// 结束原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FinishReason {
    /// 自然结束。
    Stop,
    /// 命中停止序列。
    StopSequence,
    /// 达到输出长度上限。
    Length,
    /// 模型请求调用工具。
    ToolCalls,
    /// 内容被安全策略拦截。
    ContentFilter,
    /// 模型拒绝回答。
    Refusal,
    /// Anthropic 暂停回合，需要原样重发请求续跑。
    PauseTurn,
    /// 上游取消。
    Cancelled,
    /// 仅由 `moc_llm::ChatStream::interrupt` 产生，永不来自线上字段。
    #[cfg_attr(
        feature = "schema",
        schemars(description = "仅由 [`crate::ChatStream::interrupt`] 产生，永不来自线上字段。")
    )]
    Interrupted,
    /// 本地检测到模型循环，当前提示不可自动继续。
    LoopDetected,
    /// 达到单次提示的轮数上限（`session/prompt` 的 `max_turns`），停止继续请求。
    MaxTurns,
    /// 其余线上取值，原样保留。
    Other(String),
}

impl FinishReason {
    /// 是否以工具调用结束。
    pub fn is_tool_calls(&self) -> bool {
        matches!(self, FinishReason::ToolCalls)
    }

    /// 本地保护已结束提示，不允许自动续写或重试。
    pub fn is_guard_stop(&self) -> bool {
        matches!(self, Self::LoopDetected | Self::MaxTurns)
    }
}

impl std::fmt::Display for FinishReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            FinishReason::Stop => "stop",
            FinishReason::StopSequence => "stop_sequence",
            FinishReason::Length => "length",
            FinishReason::ToolCalls => "tool_calls",
            FinishReason::ContentFilter => "content_filter",
            FinishReason::Refusal => "refusal",
            FinishReason::PauseTurn => "pause_turn",
            FinishReason::Cancelled => "cancelled",
            FinishReason::Interrupted => "interrupted",
            FinishReason::LoopDetected => "loop_detected",
            FinishReason::MaxTurns => "max_turns",
            FinishReason::Other(other) => other.as_str(),
        };
        f.write_str(name)
    }
}

/// token 用量。
///
/// `input_tokens` 已做跨协议归一化，恒为完整输入量（含缓存命中与缓存写入部分）；
/// 其余字段保持上游原始语义：
///
/// | 字段 | Chat 来源 | Anthropic 来源 | Responses 来源 | Gemini 来源 |
/// |---|---|---|---|---|
/// | `input_tokens` | `prompt_tokens` | `input_tokens` + 缓存字段折入 | `input_tokens` | `promptTokenCount` + `toolUsePromptTokenCount` |
/// | `output_tokens` | `completion_tokens` | `output_tokens` | `output_tokens` | `candidatesTokenCount` + `thoughtsTokenCount` |
/// | `total_tokens` | `total_tokens` | 无对应字段 | `total_tokens` | `totalTokenCount` |
/// | `cached_input_tokens` | `prompt_tokens_details.cached_tokens` | `cache_read_input_tokens` | `input_tokens_details.cached_tokens` | `cachedContentTokenCount` |
/// | `cache_creation_input_tokens` | 无 | `cache_creation_input_tokens` | 无 | 无 |
/// | `reasoning_tokens` | `completion_tokens_details.reasoning_tokens` | `output_tokens_details.thinking_tokens` | `output_tokens_details.reasoning_tokens` | `thoughtsTokenCount` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Usage {
    /// 完整输入 token 数，含缓存命中与缓存写入部分。
    pub input_tokens: u64,
    /// 输出 token 数。
    pub output_tokens: u64,
    /// 上游给出的总量；缺失时为 `None`。
    pub total_tokens: Option<u64>,
    /// 命中提示缓存的输入 token 数。
    pub cached_input_tokens: Option<u64>,
    /// 写入提示缓存的输入 token 数（Anthropic 专有）。
    pub cache_creation_input_tokens: Option<u64>,
    /// 思维链 token 数。
    pub reasoning_tokens: Option<u64>,
}

impl Usage {
    /// 总量；上游未给出时回退为 `input_tokens + output_tokens`。
    pub fn total_tokens(&self) -> u64 {
        self.total_tokens
            .unwrap_or(self.input_tokens + self.output_tokens)
    }

    /// 合并两个用量快照：后到的非零字段覆盖先到的。
    ///
    /// 流式响应里用量可能分多次给出——Anthropic 的 `message_start` 只带输入用量、
    /// `message_delta` 只带输出用量——因此累加器按字段合并，而不是整体替换。
    pub fn merge(&mut self, other: Usage) {
        if other.input_tokens > 0 {
            self.input_tokens = other.input_tokens;
        }
        if other.output_tokens > 0 {
            self.output_tokens = other.output_tokens;
        }
        if other.total_tokens.is_some() {
            self.total_tokens = other.total_tokens;
        }
        if other.cached_input_tokens.is_some() {
            self.cached_input_tokens = other.cached_input_tokens;
        }
        if other.cache_creation_input_tokens.is_some() {
            self.cache_creation_input_tokens = other.cache_creation_input_tokens;
        }
        if other.reasoning_tokens.is_some() {
            self.reasoning_tokens = other.reasoning_tokens;
        }
    }
}

impl Default for FinishReason {
    fn default() -> Self {
        FinishReason::Other("unknown".into())
    }
}
