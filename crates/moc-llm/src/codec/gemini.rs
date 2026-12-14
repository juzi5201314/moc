//! Google Gemini GenerateContent 编解码（兼容 Gemini Developer API 与 Google Cloud Vertex AI）。
//!
//! 线上协议与 OpenAI / Anthropic 的主要差异：
//! - 系统指令上提到顶层 `systemInstruction`；对话历史放进 `contents`，角色仅用 `user` / `model`
//!   且相邻同侧消息合并以保持交替；
//! - 工具调用由 `functionCall` / `functionResponse` 表达：Vertex AI `v1` 拒绝 `id` 字段并按位置对齐，
//!   因此始终按前一条 assistant 的调用顺序重排 `functionResponse`；
//! - `thoughtSignature` 属于 `Part` 级兄弟字段，可附在 `thought`、`text` 或 `functionCall` 上，
//!   由 `ReasoningBlock::Text.signature` 与紧跟宿主块的 `ReasoningBlock::ThoughtSignature` 精确往返；
//! - 流式端点为 `:streamGenerateContent?alt=sse`，以 `finishReason`（而非 `[DONE]`）标记协议终态。

mod request;
mod response;
mod stream;
#[cfg(test)]
mod tests;

pub(crate) use request::encode;
pub(super) use request::encode_inspected;
pub(crate) use response::{
    decode_response, parse_error_body_with_kind, parse_error_value_with_kind,
};

/// 上游未返回 `functionCall.id` 时由本模块生成的本地合成 ID 前缀。
pub(super) const SYNTHETIC_CALL_ID_PREFIX: &str = "moc_gemini_call_";

/// Google 官方提供的思维签名校验跳过哨兵：仅在开启推理且历史工具调用缺失真实签名时回退使用。
pub(super) const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";

/// Gemini 流式状态机。
pub(crate) struct GeminiStreamDecoder {
    /// 首个有效数据帧已发出 [`crate::StreamEvent::Start`]。
    started: bool,
    /// 已收 `[DONE]`、错误或已完成收尾。
    terminated: bool,
    /// 已观察到协议层终态信号（`finishReason` 或 `promptFeedback.blockReason`）。
    /// 观察到后仍允许后续纯 `usageMetadata` 帧在 EOF 前到达。
    terminal_signal: bool,
    /// 最近一次见到的原始 `finishReason` 字符串。
    raw_finish_reason: Option<String>,
    /// `promptFeedback.blockReason` 原文。
    prompt_block_reason: Option<String>,
    /// `promptFeedback.blockReasonMessage` 原文。
    prompt_block_message: Option<String>,
    /// `candidates[0].finishMessage` 原文。
    finish_message: Option<String>,
    /// `safetyRatings` 中标记为 `blocked: true` 的类别列表。
    blocked_categories: Vec<String>,
    /// 本次响应是否已产出至少一个 `functionCall`（用于把 `STOP` 归一为 `ToolCalls`）。
    has_tool_call: bool,
    /// 下一个分配给流式内容块的单调递增序号。
    next_index: usize,
    /// 当前连续思考文本块对应的序号；带签名或切换其他块后重置。
    active_thought_index: Option<usize>,
    /// 当前连续正文文本块对应的序号；带签名或切换其他块后重置。
    active_text_index: Option<usize>,
    /// 本地合成工具调用 ID 的递增计数器。
    call_seq: usize,
}
