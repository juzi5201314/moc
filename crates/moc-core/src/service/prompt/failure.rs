//! 在错误转为面向调用方的文本之前提取诊断字段。RPC 正文不属于可持久化的摘要。

use crate::CoreError;
use crate::service::to_rpc;
use crate::session::entries::{FailureCategory as Category, FailurePhase as Phase, PromptFailure};
use moc_llm::LlmError;
use moc_protocol::{RpcError, RpcErrorCode};

pub(super) struct PromptError {
    pub rpc: RpcError,
    pub failure: PromptFailure,
    /// 是否已在底层分支发送过 `SessionUpdate::Error`，避免生命周期收尾重复推送。
    pub notified: bool,
}

fn failure_new(phase: Phase, category: Category) -> PromptFailure {
    PromptFailure {
        phase,
        category,
        retryable: None,
        attempts: None,
        http_status: None,
    }
}

fn failure_from_model(phase: Phase, error: &LlmError, attempts: Option<u32>) -> PromptFailure {
    let (cause, attempts) = match error {
        LlmError::RetriesExhausted { attempts, last } => (last.as_ref(), Some(*attempts)),
        other => (other, attempts),
    };
    let category = match cause {
        LlmError::Transport(_) => Category::Transport,
        LlmError::Api(_) => Category::Api,
        LlmError::Stream(_) => Category::Stream,
        LlmError::Decode { .. } => Category::Decode,
        LlmError::Encode(_) => Category::Encode,
        LlmError::RequestTooLarge(_) => Category::Capacity,
        LlmError::Persistent(_) => Category::Persistent,
        LlmError::Guard(_) => Category::Guard,
        _ => Category::Unknown,
    };
    PromptFailure {
        phase,
        category,
        retryable: (category != Category::Unknown).then(|| cause.is_retryable()),
        attempts,
        http_status: cause.api_error().and_then(|api| api.status),
    }
}

impl PromptError {
    pub fn model(error: LlmError, phase: Phase, attempts: Option<u32>) -> Self {
        Self {
            failure: failure_from_model(phase, &error, attempts),
            rpc: RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()),
            notified: false,
        }
    }

    pub fn tool(rpc: RpcError) -> Self {
        Self {
            rpc,
            failure: failure_new(Phase::ToolDispatch, Category::Tool),
            notified: false,
        }
    }

    pub fn compaction(error: CoreError) -> Self {
        let mut result = Self::from(error);
        result.failure.phase = Phase::Compaction;
        result
    }

    /// 标记调用点已提前推送 `SessionUpdate::Error`，生命周期收尾不再重复补发。
    pub fn mark_notified(mut self) -> Self {
        self.notified = true;
        self
    }
}

impl From<CoreError> for PromptError {
    fn from(error: CoreError) -> Self {
        let category = match &error {
            CoreError::Config(_) | CoreError::UnsupportedImageInput | CoreError::ArchivedActor => {
                Category::Validation
            }
            CoreError::Session(_) => Category::Session,
            CoreError::Io(_) => Category::Io,
            CoreError::Protocol(_) => Category::Protocol,
            CoreError::Tool(_) => Category::Tool,
            CoreError::ContextOverflow(_) => Category::Capacity,
            CoreError::Llm(cause) => {
                return Self {
                    failure: failure_from_model(Phase::Unknown, cause, None),
                    rpc: to_rpc(error),
                    notified: false,
                };
            }
            CoreError::Cancelled => Category::Unknown,
        };
        Self {
            rpc: to_rpc(error),
            failure: failure_new(Phase::Local, category),
            notified: false,
        }
    }
}

impl From<RpcError> for PromptError {
    fn from(rpc: RpcError) -> Self {
        let failure = if rpc.code == RpcErrorCode::InvalidParams.code() {
            failure_new(Phase::Local, Category::Validation)
        } else {
            failure_new(Phase::Unknown, Category::Unknown)
        };
        Self {
            rpc,
            failure,
            notified: false,
        }
    }
}
