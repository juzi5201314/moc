//! 嵌入方可选的模型调用观测。每次重试单列，取消和上游拒绝也会结束一次观测。

use std::time::Instant;

use moc_llm::{FinishReason, Usage};
use serde::{Deserialize, Serialize};

use super::{Core, CoreInner};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallPhase {
    Prompt,
    Summary,
    QualityRepair,
    CapacityRetry,
    Retry,
    Prefire,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    Finished(FinishReason),
    CapacityRejected,
    Failed,
    Cancelled,
}

/// 仅含宿主观测到的元数据，不含请求正文、响应正文或供应商配置。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelCall {
    pub phase: CallPhase,
    pub outcome: CallOutcome,
    pub max_output_tokens: Option<u32>,
    pub usage: Option<Usage>,
    pub active_ms: u64,
    pub ttft_ms: Option<u64>,
}

pub(super) type Observer = Box<dyn Fn(&str, ModelCall) + Send + Sync>;

impl Core {
    /// 给当前 Core 安装一次同步观测器。回调应当只收集数据，不阻塞模型调用。
    pub fn observe_model_calls(
        &self,
        observer: impl Fn(&str, ModelCall) + Send + Sync + 'static,
    ) -> bool {
        self.inner.model_observer.set(Box::new(observer)).is_ok()
    }
}

pub(crate) struct Observation<'a> {
    observer: &'a Observer,
    session_id: &'a str,
    started: Instant,
    pub call: ModelCall,
}

impl CoreInner {
    pub(crate) fn observe_call<'a>(
        &'a self,
        session_id: &'a str,
        phase: CallPhase,
        max_output_tokens: Option<u32>,
        started: Instant,
    ) -> Option<Observation<'a>> {
        Some(Observation {
            observer: self.model_observer.get()?,
            session_id,
            started,
            call: ModelCall {
                phase,
                outcome: CallOutcome::Cancelled,
                max_output_tokens,
                usage: None,
                active_ms: 0,
                ttft_ms: None,
            },
        })
    }
}

impl Observation<'_> {
    pub(crate) fn failed(&mut self, error: &moc_llm::LlmError) {
        self.call.outcome = if error.is_capacity_error() {
            CallOutcome::CapacityRejected
        } else {
            CallOutcome::Failed
        };
    }

    pub(crate) fn finished(&mut self, response: &moc_llm::ChatResponse) {
        self.call.outcome = CallOutcome::Finished(response.finish_reason.clone());
        self.call.usage = Some(response.usage);
    }
}

impl Drop for Observation<'_> {
    fn drop(&mut self) {
        self.call.active_ms = self.started.elapsed().as_millis() as u64;
        if self.call.usage == Some(Usage::default()) {
            self.call.usage = None;
        }
        (self.observer)(self.session_id, self.call.clone());
    }
}
