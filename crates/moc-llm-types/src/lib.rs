//! 供应商与 JSON-RPC 共用的消息模型。历史读取、展示和序列化不触发请求准备或媒体上传。

#![forbid(unsafe_code)]

mod content;
mod decision;
mod media;
mod message;
mod protocol;
pub mod traffic;
mod usage;

pub use content::MessageContent;
pub use decision::{
    DecisionAnswer, DecisionDialect, DecisionQuestion, DecisionRequest, DecisionResponse,
    DecisionUsage,
};
pub use media::{Media, mime};
pub use message::{
    ContentPart, ImageDetail, ImageSource, Message, ReasoningBlock, ReasoningItem, Role,
    ToolArgumentsError, ToolCall, ToolDef, ToolResult,
};
pub use protocol::{Effort, Protocol, ReasoningEcho, ReasoningSummary, ThinkingWire};
pub use traffic::{HTTP_RX_BYTES, HTTP_TX_BYTES, record_rx, record_tx};
pub use usage::{FinishReason, Usage};

#[cfg(test)]
mod tests;
