//! Boost 的阶段只在输入、工具提交、子代理交接或终止时变化。
use moc_protocol::{BoostKind, BoostPhase, BoostSummary};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoostOwner {
    pub task: String,
    pub round: u32,
    pub phase: BoostPhase,
    pub kind: BoostKind,
}

/// 根的裁剪和子会话的应用各自随 MediaBoundary 提交，跨日志断点可幂等补齐。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoostMedia {
    Target { worker: String, tail: String },
    Applied { boundary: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoostCheckpoint {
    pub summary: BoostSummary,
    pub models: [String; 2],
    pub context: String,
    pub gap: String,
    /// 当前轮两名工作者已提交的本地交付键，不在主日志复制报告正文。
    pub deliveries: [Option<String>; 2],
    pub previous: Option<(String, String)>,
    pub decision: Option<(String, String)>,
}

impl BoostCheckpoint {
    pub fn active_child(&self) -> Option<&str> {
        match self.summary.phase {
            BoostPhase::Work => self.summary.worker.as_deref(),
            BoostPhase::Improve => self.summary.improver.as_deref(),
            _ => None,
        }
    }

    pub fn owner(&self) -> Option<BoostOwner> {
        Some(BoostOwner {
            task: self.summary.task_id.clone(),
            round: self.summary.round,
            phase: self.summary.phase,
            kind: self.summary.kind?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoostChange {
    Advance(Box<BoostCheckpoint>),
    End { task: String, abandoned: bool },
}

/// 只撤销未闭合任务的启动锚点，不改动条目 ID 和父链，保留重做所需的原始顺序。
pub(crate) fn detach_unfinished_boost(entries: &mut [super::Entry]) {
    use super::{Entry, TurnCommit};
    for entry in entries.iter_mut().rev() {
        match entry {
            Entry::Boost {
                change: BoostChange::End { .. },
                ..
            } => break,
            Entry::Message { id, turn, .. }
                if matches!(turn.as_deref(),
                Some(TurnCommit::Boost {checkpoint}) if checkpoint.summary.task_id == *id) =>
            {
                *turn = None;
                break;
            }
            _ => {}
        }
    }
}
