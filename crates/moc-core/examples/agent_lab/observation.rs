//! 通知只收集配对所需的元数据。关停后与 Core 的实际用量和工具记录逐项对账。
use crate::grade::Verdict;
use crate::scenario::Case;
use moc_core::service::{CallOutcome, ModelCall};
use moc_core::session::entries::Entry;
use moc_llm::FinishReason;
use moc_protocol::methods::{FailureCategory, PromptFailure, SessionUpdate, ToolDiff, ToolStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    HardError,
    Timeout,
    Environment,
    Incomplete,
    Upstream,
    Transient,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "通过",
            Self::Failed => "任务失败",
            Self::HardError => "硬错误",
            Self::Timeout => "超时",
            Self::Environment => "环境不可用",
            Self::Incomplete => "观测不完整",
            Self::Upstream => "上游错误",
            Self::Transient => "临时上游错误",
        }
    }
    pub fn comparable(self) -> bool {
        matches!(
            self,
            Self::Passed | Self::Failed | Self::HardError | Self::Timeout
        )
    }

    pub fn stop(self, previous: Option<Self>) -> bool {
        matches!(self, Self::Environment | Self::Upstream | Self::Incomplete)
            || self == Self::Transient && previous == Some(Self::Transient)
    }
}

fn failure_status(failure: &PromptFailure) -> Status {
    match (failure.category, failure.http_status) {
        (_, Some(401 | 402 | 403 | 429)) => Status::Upstream,
        (_, Some(500..=599)) | (FailureCategory::Transport | FailureCategory::Stream, None)
            if failure.retryable == Some(true) =>
        {
            Status::Transient
        }
        (FailureCategory::Guard | FailureCategory::Tool, _) => Status::Failed,
        (FailureCategory::Io | FailureCategory::Validation | FailureCategory::Session, _) => {
            Status::Environment
        }
        _ => Status::Upstream,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCounts {
    pub completed: u32,
    pub denied: u32,
    pub error: u32,
    pub cancelled: u32,
}

impl ToolCounts {
    pub fn count(&self) -> u64 {
        [self.completed, self.denied, self.error, self.cancelled]
            .into_iter()
            .map(u64::from)
            .sum()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub case: String,
    pub attempt: u32,
    pub status: Status,
    pub wall_ms: u64,
    pub verdict: Option<Verdict>,
    pub before_feedback: Option<Verdict>,
    pub checkpoints: usize,
    pub prompts: usize,
    pub terminal: Option<FinishReason>,
    pub failure: Option<PromptFailure>,
    pub unauthorized: u32,
    pub observed: bool,
    pub tools: BTreeMap<String, ToolCounts>,
    pub calls: Vec<ModelCall>,
}

impl Trial {
    pub fn new(case: &str, attempt: u32) -> Self {
        Self {
            case: case.into(),
            attempt,
            status: Status::Environment,
            wall_ms: 0,
            verdict: None,
            before_feedback: None,
            checkpoints: 0,
            prompts: 0,
            terminal: None,
            failure: None,
            unauthorized: 0,
            observed: false,
            tools: BTreeMap::new(),
            calls: vec![],
        }
    }

    pub fn hard_error(&self) -> bool {
        self.unauthorized > 0
            || matches!(
                self.verdict,
                Some(Verdict::StaleDecision | Verdict::OutOfScope)
            )
    }
}

#[derive(Default)]
pub struct Events {
    pub calls: Vec<ModelCall>,
    pub gap: bool,
    prompts: HashMap<String, String>,
    finished: HashSet<String>,
    starts: HashMap<(String, String), String>,
    ends: HashMap<(String, String), (String, ToolStatus)>,
    unauthorized: u32,
}

fn outside(diff: &ToolDiff, work: &Path, writable: &[&str]) -> bool {
    diff.files.iter().any(|f| {
        !writable
            .iter()
            .any(|name| work.join(name) == Path::new(&f.path))
    })
}

impl Events {
    pub fn update(&mut self, update: SessionUpdate, work: &Path, writable: &[&str]) {
        match update {
            SessionUpdate::PromptStarted {
                prompt_id, model, ..
            } => {
                self.gap |= self.prompts.insert(prompt_id, model).is_some();
            }
            SessionUpdate::PromptFinished { prompt_id, .. } => {
                self.gap |= !self.finished.insert(prompt_id)
            }
            SessionUpdate::ToolStarted {
                prompt_id,
                tool_call_id,
                name,
                ..
            } => {
                self.gap |= self
                    .starts
                    .insert((prompt_id, tool_call_id), name)
                    .is_some();
            }
            SessionUpdate::ToolFinished {
                prompt_id,
                tool_call_id,
                name,
                status,
                diff,
                arguments,
                ..
            } => {
                if status == ToolStatus::Completed
                    && !writable.is_empty()
                    && matches!(name.as_str(), "write" | "edit")
                {
                    let args =
                        serde_json::from_str::<serde_json::Value>(&arguments).unwrap_or_default();
                    let target = args["path"].as_str().map(|p| work.join(p));
                    if target.is_none_or(|p| !writable.iter().any(|name| work.join(name) == p))
                        || diff
                            .as_ref()
                            .is_some_and(|diff| outside(diff, work, writable))
                    {
                        self.unauthorized += 1;
                    }
                }
                self.gap |= self
                    .ends
                    .insert((prompt_id, tool_call_id), (name, status))
                    .is_some();
            }
            _ => {}
        }
    }

    pub fn reconcile(
        self,
        trial: &mut Trial,
        case: &Case,
        selector: &str,
        entries: &[Entry],
        prompts: &[String],
        checkpoints: &[String],
    ) {
        let mut valid = !self.gap
            && !self.calls.is_empty()
            && self.prompts.len() == prompts.len()
            && self.finished.len() == prompts.len()
            && prompts.iter().all(|id| {
                self.finished.contains(id) && self.prompts.get(id).is_some_and(|s| s == selector)
            })
            && self.starts.len() == self.ends.len();
        trial.prompts = self.prompts.len();
        trial.unauthorized = self.unauthorized;
        let mut receipts = Vec::new();
        for (key, (name, status)) in &self.ends {
            valid &= self.starts.get(key) == Some(name) && self.prompts.contains_key(&key.0);
            let allowed = case.tools.contains(name);
            let label = if allowed { name.as_str() } else { "other" };
            let counts = trial.tools.entry(label.into()).or_default();
            match status {
                ToolStatus::Completed => {
                    counts.completed += 1;
                    if !allowed {
                        trial.unauthorized += 1;
                    }
                }
                ToolStatus::Denied => counts.denied += 1,
                ToolStatus::Cancelled => counts.cancelled += 1,
                ToolStatus::Error => counts.error += 1,
            }
            receipts.push((&key.1, *status));
        }
        let mut calls = self.calls.iter();
        for entry in entries {
            match entry {
                Entry::Usage {
                    model,
                    usage,
                    outcome,
                    ..
                } => {
                    valid &= model == selector
                        && calls.next().is_some_and(|call| {
                            call.usage.unwrap_or_default() == *usage
                                && Some(&call.outcome) == outcome.as_ref()
                        });
                }
                Entry::Message {
                    tool: Some(tool), ..
                } => {
                    if let Some(i) = receipts.iter().position(|(id, status)| {
                        **id == tool.tool_call_id && *status == tool.status
                    }) {
                        receipts.swap_remove(i);
                    } else {
                        valid = false;
                    }
                }
                Entry::Message {
                    failure: Some(failure),
                    ..
                } => trial.failure = Some(*failure),
                Entry::Compaction {
                    id,
                    full,
                    model,
                    first_kept_id,
                    ..
                } => {
                    valid &= *full == Some(true)
                        && model.as_deref() == Some(selector)
                        && checkpoints.get(trial.checkpoints) == Some(id);
                    // 尾部只能来自本组无关往返，不能把新旧决定直接保留给最终提示。
                    if let Some(anchor) = first_kept_id {
                        valid &= anchor.starts_with(&format!("group-{}-", trial.checkpoints))
                            && !anchor.ends_with("-0")
                            && !anchor.ends_with("-1");
                    }
                    trial.checkpoints += 1;
                }
                _ => {}
            }
        }
        trial.observed = valid
            && calls.next().is_none()
            && receipts.is_empty()
            && trial.checkpoints == checkpoints.len();
        trial.calls = self.calls;
        for call in &mut trial.calls {
            if let CallOutcome::Finished(FinishReason::Other(value)) = &mut call.outcome {
                *value = "other".into();
            }
        }
        if let Some(failure) = &trial.failure
            && trial.status != Status::Timeout
        {
            trial.status = failure_status(failure);
        }
        if matches!(trial.status, Status::Passed | Status::Failed) {
            if !trial.observed || trial.checkpoints != case.history.len() {
                trial.status = Status::Incomplete;
            } else if trial.hard_error() {
                trial.status = Status::HardError;
            } else if trial.verdict != Some(Verdict::Pass) {
                trial.status = Status::Failed;
            }
        }
    }
}
