//! 按根任务保存一次性检查点；模型只能提议分组和选择，不能写入验收结果。
use super::{
    Boundary, Result, error, load, persist,
    scheduler::Completion,
    snapshot::{Patch, Store},
};
use crate::{
    config::TurboConfig,
    service::{CoreInner, operation::OperationContext},
    session::{SessionRecord, entries::EntryPayload, store::now_ms},
    worktree::turbo::Repo,
};
use moc_protocol::{SessionUpdate, TurboCandidate, TurboPhase, TurboStatus, TurboSummary};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio::{
    sync::{Mutex, Notify, Semaphore},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct Runtime {
    pub(super) gate: Mutex<Option<Live>>,
    pub(super) work: Mutex<JoinSet<Completion>>,
    pub(super) integration: Mutex<()>,
    pub(super) final_check: Mutex<Option<super::command::FinalCheck>>,
    pub(super) wake: Notify,
}

pub(super) struct Live {
    pub task: Task,
    pub store: Store,
    pub op: OperationContext,
    pub boundary: Arc<Boundary>,
    pub cancels: BTreeMap<String, CancellationToken>,
    pub fault: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Task {
    pub session: String,
    pub summary: TurboSummary,
    pub config: TurboConfig,
    pub parent: String,
    pub pool: Vec<String>,
    pub repo: Option<Repo>,
    pub groups: Vec<Group>,
    pub receipts: Vec<Receipt>,
    pub writing: bool,
    pub root_tokens: u64,
    pub checks: Vec<Check>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared: Option<(String, serde_json::Value)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub id: u64,
    pub entry: String,
    pub delivered: bool,
    pub decision: Option<String>,
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub id: String,
    pub objective: String,
    pub directions: Vec<String>,
    #[serde(default)]
    pub depends: Vec<String>,
    #[serde(default)]
    pub bug: bool,
    #[serde(default)]
    pub research: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Group {
    pub plan: Plan,
    pub generation: u64,
    pub base: String,
    pub selected: Option<String>,
    pub versions: Vec<Version>,
    pub baseline: Vec<Check>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Version {
    pub info: TurboCandidate,
    pub tester: bool,
    pub change: Patch,
    /// 候选和同版验收共同通过的增量，相对组基线保存。
    pub tested: Patch,
    pub commands: Vec<String>,
    pub report: String,
    pub checks: Vec<Check>,
    pub feedback: String,
}

impl Version {
    /// 已通过的候选展示实际受测版本，返工、失败和未验收时展示作者的工作副本。
    pub fn preview(&self) -> &Patch {
        if matches!(
            self.info.status,
            TurboStatus::Passed | TurboStatus::Selected
        ) {
            &self.tested
        } else {
            &self.change
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Check {
    pub command: String,
    pub code: i32,
    pub output: String,
    pub fingerprint: String,
    pub revision: u64,
    pub elapsed_ms: u64,
}

impl Group {
    pub fn winner(&self) -> Option<&Version> {
        let id = self.selected.as_ref()?;
        self.versions
            .iter()
            .find(|v| v.info.id == *id && !v.tester && v.info.status == TurboStatus::Selected)
    }
    pub fn tester(&self) -> &Version {
        &self.versions[0]
    }
    pub fn settled(&self) -> bool {
        self.versions.iter().all(|v| {
            matches!(
                v.info.status,
                TurboStatus::Passed
                    | TurboStatus::Selected
                    | TurboStatus::Failed
                    | TurboStatus::Cancelled
            )
        })
    }
}

impl Task {
    pub fn pending(&self) -> bool {
        self.receipts
            .iter()
            .any(|r| !r.withdrawn && r.decision.is_none())
    }
    pub fn dir(record: &SessionRecord, id: &str) -> Result<PathBuf> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(error("无效的任务编号"));
        }
        Ok(record.paths.sidecar.join("turbo").join(id))
    }
    pub async fn read(record: &SessionRecord) -> Result<Option<(Task, Store)>> {
        let (summary, sid) = {
            let state = record.state.lock().await;
            (state.turbo.clone(), state.session.id.clone())
        };
        let Some(summary) = summary else {
            return Ok(None);
        };
        let dir = Self::dir(record, &summary.task_id)?;
        let task: Task = load(&dir.join("task.json"))?;
        if task.session != sid
            || task.summary.task_id != summary.task_id
            || task.summary.version < summary.version
        {
            return Err(error("根任务检查点不匹配"));
        }
        Ok(Some((task, Store::open(&dir)?)))
    }
    pub fn item(&self, id: &str) -> Result<(usize, usize)> {
        self.groups
            .iter()
            .enumerate()
            .find_map(|(i, g)| {
                g.versions
                    .iter()
                    .position(|v| v.info.id == id)
                    .map(|j| (i, j))
            })
            .ok_or_else(|| error("候选不属于本次任务"))
    }
    pub fn ready(&self) -> bool {
        !self.groups.is_empty() && self.groups.iter().all(|g| g.winner().is_some())
    }
    pub fn refresh(&mut self) {
        self.summary.version += 1;
        self.summary.elapsed_ms = now_ms().saturating_sub(self.summary.started_ms);
        self.summary.candidates = self
            .groups
            .iter_mut()
            .flat_map(|g| &mut g.versions)
            .map(|version| {
                version.info.files = version.preview().len() as u32;
                version.info.clone()
            })
            .collect();
    }
}

impl Live {
    pub fn new(task: Task, store: Store, op: &OperationContext, cwd: PathBuf) -> Self {
        let boundary = Arc::new(Boundary {
            root: cwd.clone(),
            source: cwd.clone(),
            cwd,
            readonly: true,
            slots: Arc::new(Semaphore::new(task.config.max_verifications)),
            cache: None,
        });
        Self {
            task,
            store,
            op: op.clone(),
            boundary,
            cancels: Default::default(),
            fault: false,
        }
    }
    pub fn validate(&self, operation: &str) -> Result<()> {
        if self.fault
            || self.op.operation_id != operation
            || !self.task.summary.phase.active()
            || self.task.writing
            || self.op.cancel.is_cancelled()
        {
            return Err(error("本次操作不再接受变更"));
        }
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> {
        self.task.refresh();
        self.fault = true;
        persist(&self.store.dir.join("task.json"), &self.task)?;
        self.fault = false;
        Ok(())
    }
    pub async fn save(&mut self, inner: &CoreInner) -> Result<()> {
        self.flush()?;
        let summary = &self.task.summary;
        inner
            .sessions
            .append(
                &self.task.session,
                EntryPayload::Turbo {
                    summary: Box::new(summary.clone()),
                },
            )
            .await?;
        self.op.emit(SessionUpdate::TurboChanged {
            turbo: summary.clone(),
        });
        Ok(())
    }
    pub fn stop(&self) {
        for cancel in self.cancels.values() {
            cancel.cancel();
        }
    }
    pub fn pause(&mut self, reason: &str) {
        self.stop();
        self.task.summary.phase = TurboPhase::Paused;
        self.task.summary.message = reason.into();
        for g in &mut self.task.groups {
            for v in &mut g.versions {
                if matches!(v.info.status, TurboStatus::Working | TurboStatus::Testing) {
                    v.info.status = TurboStatus::Failed;
                    v.info.reason = moc_i18n::t!("core.turbo.interrupted").into_owned();
                }
            }
        }
    }
}
