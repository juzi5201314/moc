//! moc-llm：LLM 供应商兼容层与处理层。
//!
//! 本 crate 向上给 `moc-core` 提供一套与协议无关的请求 / 响应类型（[`types`]），
//! 向下封装四种线上协议的差异：
//!
//! | 协议 | 端点 | 请求编码 / 响应解码 |
//! |---|---|---|
//! | [`Protocol::OpenAiChat`] | `/chat/completions` | `codec::chat` |
//! | [`Protocol::OpenAiResponses`] | `/responses` | `codec::responses` |
//! | [`Protocol::AnthropicMessages`] | `/messages` | `codec::anthropic` |
//! | [`Protocol::GeminiGenerateContent`] | `/models/{model}:generateContent`（兼容 Vertex AI） | `codec::gemini` |
//!
//! 基本用法：
//!
//! ```no_run
//! use moc_llm::{Auth, ChatRequest, Client, LlmConfig, Message, Protocol, StreamEvent};
//!
//! # async fn run() -> Result<(), moc_llm::LlmError> {
//! let cfg = LlmConfig {
//!     protocol: Protocol::OpenAiChat,
//!     base_url: "https://api.deepseek.com/v1".into(),
//!     model: "deepseek-flash".into(),
//!     auth: Auth::from_env("DEEPSEEK_API_KEY").unwrap(),
//!     ..Default::default()
//! };
//! let req = ChatRequest {
//!     messages: vec![Message::system("你是简洁的助手"), Message::user_text("你好")],
//!     ..Default::default()
//! };
//!
//! let client = Client::new();
//! let resp = client.complete(&cfg, &req).await?;
//! println!("{}", resp.message.text());
//!
//! let mut stream = client.stream(&cfg, &req).await?;
//! while let Some(event) = stream.next_event().await {
//!     if let StreamEvent::TextDelta { text, .. } = event? {
//!         print!("{text}");
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! 设计要点：
//!
//! - **模型与参数组合由 core 决定**：本 crate 不内置厂商/模型知识，只按
//!   [`LlmConfig`] 翻译格式。
//! - **思维链回传是显式开关**：[`RequestOptions::echo_reasoning`] 取
//!   [`ReasoningEcho::Protocol`] 时由各协议编码器按协议规则决定回传范围。
//! - **响应可直接回灌历史**：[`ChatResponse::message`] 含思维链与工具调用，
//!   可以直接 push 进下一轮 [`ChatRequest::messages`]。
//! - **中断可续**：[`ChatStream::interrupt`] 返回修剪过的部分响应，
//!   保留可安全回灌的内容并丢弃半截工具调用。
//! - **工具可选字段语义一致**：Responses 对未指定 `ToolDef::strict` 的工具显式发送
//!   `strict: false`，防止上游自动规范化为所有属性必填；显式 `true` / `false` 原样保留。
//! - **多模态与扩展字段**：统一内容模型支持文本、图像以及按请求准备的本地音视频
//!   （[`ContentPart::Media`]）；兼容网关的扩展字段由 [`WireConfig`] 与
//!   [`LlmConfig::extra_body`] 显式配置。
//!
//! 流式协议约定：
//!
//! - [Responses](https://developers.openai.com/api/docs/guides/function-calling#streaming)
//!   的参数 delta 是增量，arguments.done、output_item.done 和最终 output 是快照。
//!   快照覆盖已收字段而不再次拼接；最终正文只补发缺失后缀，已输出正文与快照冲突时报错。
//!   默认使用 SSE；开启 [`LlmConfig::websocket`] 时通过 Codex WebSocket v2 交付相同事件。
//!   同一会话用 [`ResponsesSession::turn`] 创建每次提示的路由状态，工具续跑复用同一个 [`ResponsesTurn`]。
//! - [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions)
//!   的流式和非流式响应都只消费 choice 0，其他候选不得污染正文、工具调用或结束原因。
//!   兼容网关拆分工具名时，完整名称通过工具快照更新，不重复创建调用。
//! - [Anthropic Messages](https://platform.claude.com/docs/en/build-with-claude/streaming)
//!   的工具 input 在没有 JSON 增量时于块结束交付；有增量时不用初始对象作前缀。
//!   初始正文和签名同样保留。工具支持 strict；结构化输出只接受 JsonSchema，
//!   Text 省略 format，JsonObject 在发送前报错；tool_choice=none 不附加并行开关。
//! - [Gemini GenerateContent](https://ai.google.dev/api/generate-content)
//!   使用 `:streamGenerateContent?alt=sse`（支持 Gemini Developer API 与 Vertex AI），
//!   以 `finishReason` / `promptFeedback.blockReason` 标记协议终态，并往返 part 级 `thoughtSignature`。
//! - 共用 [SSE 解析器](https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream)
//!   支持 LF、CRLF、CR、跨网络块的 UTF-8 BOM，以及空 data 行形成的正文换行。

#![forbid(unsafe_code)]

pub mod client;
pub mod codec;
pub mod config;
pub mod decision;
pub mod error;
pub mod guard;
pub mod image_gen;
mod images;
pub mod media;
pub mod retry;
pub mod stream;
pub mod traffic;
pub mod types;

pub use client::{Client, ClientBuilder, PreparedStream, ResponsesSession, ResponsesTurn};
pub use codec::{RequestInspection, RequestSource, inspect_request};
pub use config::{
    Auth, CacheConfig, CacheTtl, EndpointStyle, InstructionBlock, LlmConfig, MaxTokensField,
    PersistentProtocol, Protocol, ResponseFormatDialect, ThinkingWire, ToolChoiceDialect,
    ToolSchemaDialect, WireConfig,
};
pub use decision::{
    DecisionAnswer, DecisionConfig, DecisionDialect, DecisionQuestion, DecisionRequest,
    DecisionResponse, DecisionUsage,
};
pub use error::{ApiError, ApiErrorKind, LlmError, TransportError, TransportKind};
pub use guard::{LoopChannel, LoopViolation, StreamGuardConfig};
pub use image_gen::{
    EditEncoding, GeneratedImage, ImageGenError, ImageGenParams, ImageGenResponse, ImageInputFile,
};
pub use images::{
    ImageBytesInfo, ImageLimits, RequestDiagnostics, image_dimensions, inspect_image_bytes,
    make_tool_preview_image, validate_image, validate_image_bytes,
};
pub use moc_llm_types::message_content;
pub use retry::RetryPolicy;
pub use stream::ChatStream;
pub use traffic::{HTTP_RX_BYTES, HTTP_TX_BYTES, record_rx, record_tx};
pub use types::{
    ChatRequest, ChatResponse, ContentPart, Effort, FinishReason, ImageDetail, ImageSource,
    Message, MessageContent, ReasoningBlock, ReasoningConfig, ReasoningEcho, ReasoningItem,
    ReasoningSummary, RequestOptions, ResponseFormat, Role, StreamEvent, ToolArgumentsError,
    ToolCall, ToolChoice, ToolDef, ToolResult, Usage,
};

/// 幂等安装 rustls 的 `ring` 加密后端（`reqwest` 启用 `rustls-no-provider` 时必须先注册）。
pub fn ensure_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
