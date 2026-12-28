//! 在错误转为面向调用方的文本之前提取诊断字段。RPC 正文不属于可持久化的摘要。

use crate::CoreError;
use crate::service::to_rpc;
use crate::session::entries::{FailureCategory as Category, FailurePhase as Phase, PromptFailure};
use moc_llm::LlmError;
use moc_protocol::{RpcError, RpcErrorCode};

#[derive(Clone)]
pub(super) struct PromptError {
    pub rpc: RpcError,
    pub failure: PromptFailure,
    /// 在转换成 RPC 文本前识别上游故障。普通任务、工具和本地守卫失败仍按原路径处理。
    pub model_failure: bool,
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
        let failure = failure_from_model(phase, &error, attempts);
        Self {
            model_failure: failure.category != Category::Guard,
            failure,
            rpc: RpcError::new(RpcErrorCode::InternalError.code(), error.to_string()),
        }
    }

    pub fn no_headroom(error: LlmError, attempts: Option<u32>) -> Self {
        let mut failure = Self::model(error, Phase::Compaction, attempts);
        failure
            .rpc
            .message
            .push_str("; overflow recovery did not create enough context space");
        failure
    }

    pub fn overflow(cause: LlmError, error: CoreError) -> Self {
        let message = format!("{cause}; overflow recovery failed: {error}");
        let mut failure = Self::compaction(error);
        failure.rpc = RpcError::new(RpcErrorCode::InternalError.code(), message);
        failure
    }

    pub fn tool(rpc: RpcError) -> Self {
        Self {
            rpc,
            failure: failure_new(Phase::ToolDispatch, Category::Tool),
            model_failure: false,
        }
    }

    pub fn compaction(error: CoreError) -> Self {
        let mut result = Self::from(error);
        result.failure.phase = Phase::Compaction;
        result
    }

    pub fn identify_model(&mut self, model: &str) {
        self.rpc.message = format!("{model} · {}", self.rpc.message);
    }
}

impl From<CoreError> for PromptError {
    fn from(error: CoreError) -> Self {
        let category = match &error {
            CoreError::Config(_) | CoreError::UnsupportedImageInput | CoreError::ArchivedActor => {
                Category::Validation
            }
            CoreError::Session(_) | CoreError::SessionBusy => Category::Session,
            CoreError::Io(_) => Category::Io,
            CoreError::Protocol(_) => Category::Protocol,
            CoreError::Tool(_) => Category::Tool,
            CoreError::ContextOverflow(_) => Category::Capacity,
            CoreError::Llm(cause) => {
                let failure = failure_from_model(Phase::Unknown, cause, None);
                return Self {
                    model_failure: failure.category != Category::Guard,
                    failure,
                    rpc: to_rpc(error),
                };
            }
            CoreError::Cancelled => Category::Unknown,
        };
        Self {
            rpc: to_rpc(error),
            failure: failure_new(Phase::Local, category),
            model_failure: false,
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
            model_failure: false,
        }
    }
}
