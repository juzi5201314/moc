//! moc-protocol：前端（TUI / Web / ACP）与 `moc-core` 之间的传输无关 JSON-RPC 2.0 协议层。
//!
//! 协议层与供应商层共用 `moc-llm-types` 中的消息模型，不依赖 `moc-llm` 或 `moc-core`。
//!
//! # 职责边界
//!
//! - **协议层**：报文编解码与分帧、双向请求与通知分发、取消传播、背压控制，以及方法契约（DTO 与 [`AgentService`]）。
//! - **`moc-core`**：持有会话状态机、上下文、锁与持久化，并实现 [`AgentService`]。
//! - **交互与旁路**：权限确认与结构化提问经 [`SessionUpdate`] 广播，通过 `session/interaction_reply`
//!   结算；旁路问答（`session/btw`）的过程增量经 [`SessionUpdate::BtwEvent`] 推送。
//!
//! # 兼容与并发约定
//!
//! - **版本协商**：`initialize` 仅比对 [`PROTOCOL_VERSION`] 第一个 `.` 之前的 major 段，
//!   不一致时返回 [`RpcErrorCode::UnsupportedProtocolVersion`] 并在 `data.server_version` 中给出服务端版本。
//! - **向前兼容**：[`SessionUpdate`]、[`AssistantDelta`] 与 [`InputPart`] 为可扩展枚举，
//!   客户端反序列化未知通知变体时整条忽略且不断开连接；未知 [`RpcError::code`] 按通用失败处理。
//! - **取消与背压**：[`Server::shutdown`]、连接断开与 `session/cancel` 汇入同一
//!   [`RequestContext::cancel`] 令牌；出站队列满时 [`UpdateSink::emit`] 向发送方施加背压。
//!   服务方法的 future 必须取消安全，连接关闭时在飞任务会被直接 abort。
//! - **分帧**：[`Framing`] 须在连接两侧保持一致（见 [`ServerOptions::framing`] 与
//!   [`ClientBuilder::framing`]）。
//!
//! # 模块
//!
//! [`message`]（报文与解析）、[`frame`]（分帧）、[`method`] 与 [`methods`]（方法契约，
//! 完整方法索引与线上 DTO 定义见 `protocol.schema.json`）、[`service`]（服务端契约）、
//! [`server`] / [`client`] / [`transport`]（连接与传输入口）、[`error`]（错误模型）。

#![forbid(unsafe_code)]

pub mod client;
pub mod commands;
pub mod connection;
pub mod error;
pub mod features;
pub mod frame;
pub mod message;
pub mod method;
pub mod methods;
pub mod server;
pub mod service;
pub mod transport;

pub use client::{ClientBuilder, ClientHandle, ClientRequestContext};
pub use error::{
    ConnectError, FrameError, IoKind, ProtocolError, RpcCallError, RpcError, RpcErrorCode,
};
pub use frame::{DEFAULT_MAX_FRAME_BYTES, FrameDecoder, FrameEncoder, Framing};
pub use message::{Id, Notification, ParseFailure, Request, Response, RpcMessage};
pub use method::{ClientRequest, Method, ServerNotification, ServerRequest};
pub use server::{Server, ServerConnection, ServerOptions};
pub use service::{
    Admission, AdmittedOperation, AgentService, RequestContext, Requester, ServiceFuture,
    UpdateSink,
};

// 方法契约（标记类型与 DTO）整体转发到 crate 根：前端与 core 写
// `moc_protocol::SessionInfo` 即可，不必记住每个 DTO 属于哪个子模块；
// [`methods`] 模块本身照旧可用。与上面的重导出无重名。
pub use methods::*;

pub use moc_llm_types::{
    ContentPart, DecisionAnswer, DecisionDialect, DecisionResponse, DecisionUsage, FinishReason,
    ImageDetail, ImageSource, Message, MessageContent, ReasoningBlock, Role, ToolCall, ToolDef,
    ToolResult, Usage, message_content,
};

/// 线上协议版本；major 相同即兼容，minor 差异忽略。
///
/// `initialize` 只比较第一个 `.` 之前的 major 段，不一致回
/// [`RpcErrorCode::UnsupportedProtocolVersion`] 并在 `data.server_version` 给出服务端版本。
pub const PROTOCOL_VERSION: &str = "2.0";

/// 取版本号的 major 段（第一个 `.` 之前）；没有 `.` 时整串就是 major。
pub(crate) fn major_version(version: &str) -> &str {
    version.split_once('.').map_or(version, |(major, _)| major)
}
