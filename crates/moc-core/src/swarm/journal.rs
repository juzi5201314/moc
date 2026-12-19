//! 每个群一份追加日志。每帧先写增量，再写可直接定位的名册快照；
//! 只有根会话分支上的提交指针可达的帧才可重放，不扫描未提交尾段。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use moc_protocol::methods::{SessionUpdate, SwarmBoard, SwarmPhase, SwarmSummary};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::board::Post;
use super::monitor::Watch;
use super::{invalid, stale};
use crate::CoreError;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::SessionRecord;
use crate::session::entries::EntryPayload;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    start: u64,
    snapshot: u64,
    end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub summary: SwarmSummary,
    pub position: Position,
    pub previous: Option<Position>,
    pub sessions: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Delivery {
    Brief,
    Board,
    Job,
    Task(String),
    Retry,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct State {
    pub view: SwarmBoard,
    pub overrides: BTreeMap<String, String>,
    pub mail: BTreeMap<String, Delivery>,
    /// 提示开始与输入写入跨两个日志。只有输入尚未追加时才需要补送原文。
    #[serde(default)]
    pub delivering: BTreeMap<String, (usize, Delivery)>,
    /// 跳读只标记实际读出的帖子；连续前缀推进时收回稀疏项。
    pub ahead: BTreeMap<String, BTreeSet<u64>>,
    pub watch: Watch,
}

#[derive(Serialize, Deserialize)]
struct Delta {
    parent: Option<Position>,
    posts: Vec<Post>,
    call: Option<String>,
}

/// 仅在本进程显式开始、批准或恢复时布防。重连到同一运行时不会另起计时器。
#[derive(Default)]
pub(crate) struct Store {
    commit: Option<Commit>,
    data: Option<State>,
    pub(super) posts: Vec<Post>,
    calls: HashSet<String>,
    pub(super) live: Option<ClientCapabilitySnapshot>,
    pub(super) timer: Option<CancellationToken>,
    pub(super) running: HashSet<String>,
    pub(super) blocked: HashSet<String>,
    /// 只有正在正常收尾的同一次操作才能自动批准，绝不序列化这项资格。
    pub(super) submitted_by: Option<String>,
}

impl Drop for Store {
    fn drop(&mut self) {
        self.disarm();
    }
}

impl Store {
    pub(super) fn session_ids(&self) -> impl Iterator<Item = &String> {
        self.commit.iter().flat_map(|commit| &commit.sessions)
    }
    pub(super) fn disarm(&mut self) {
        self.live = None;
        self.submitted_by = None;
        self.blocked.clear();
        if let Some(timer) = self.timer.take() {
            timer.cancel();
        }
    }

    /// 蜂群是否仍处于进程内活跃或布防态（运行中、排队投递、待自动审批、监控计时或已布防的未收尾阶段）。
    ///
    /// 用于阻止空闲维护误回收根会话运行时而意外解除蜂群布防；
    /// 已完成（`Complete` 且无在途/待投递）、已暂停（`disarm`）或已关闭（`Off`）的蜂群可安全回收。
    pub(crate) fn keeps_runtime_alive(&self) -> bool {
        if !self.running.is_empty()
            || !self.blocked.is_empty()
            || self.timer.is_some()
            || self.submitted_by.is_some()
        {
            return true;
        }
        if self.live.is_none() {
            return false;
        }
        let Some(state) = self.data.as_ref() else {
            // `live` 已置位但尚未写入内存状态时保守保留。
            return true;
        };
        !state.mail.is_empty()
            || matches!(
                state.view.summary.phase,
                SwarmPhase::Planning | SwarmPhase::Running
            )
    }

    fn load(record: &SessionRecord, commit: Commit) -> Result<Self, CoreError> {
        let mut store = Self::default();
        let mut file = File::open(path(record, &commit.summary)?)?;
        let pos = commit.position;
        let mut state = read_state(&mut file, pos.snapshot, pos.end)?;
        if state.view.summary != commit.summary {
            return Err(stale());
        }
        state.recompute_warnings();
        let mut next = Some(pos);
        while let Some(p) = next {
            let delta: Delta = read(&mut file, p.start, p.snapshot)?;
            if delta.parent.is_some_and(|parent| parent.end > p.start) {
                return Err(stale());
            }
            next = delta.parent;
            store.posts.extend(delta.posts.into_iter().rev());
            store.calls.extend(delta.call);
        }
        store.posts.reverse();
        if store.posts.len() as u64 != commit.summary.head {
            return Err(stale());
        }
        store.commit = Some(commit);
        store.data = Some(state);
        Ok(store)
    }
}

fn path(record: &SessionRecord, summary: &SwarmSummary) -> Result<std::path::PathBuf, CoreError> {
    if uuid::Uuid::parse_str(&summary.swarm_id).is_err() {
        return Err(stale());
    }
    Ok(record
        .paths
        .sidecar
        .join("swarm")
        .join(format!("{}.jsonl", summary.swarm_id)))
}

fn read_bytes(file: &mut File, start: u64, end: u64) -> Result<Vec<u8>, CoreError> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end.checked_sub(start).ok_or_else(stale)?)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read<T: serde::de::DeserializeOwned>(
    file: &mut File,
    start: u64,
    end: u64,
) -> Result<T, CoreError> {
    let bytes = read_bytes(file, start, end)?;
    serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))
}

fn read_state(file: &mut File, start: u64, end: u64) -> Result<State, CoreError> {
    let bytes = read_bytes(file, start, end)?;
    parse_state(&bytes)
}

/// 解析状态快照；历史日志中若含已移除的 `"narrator"` 成员，则在内存中平滑过滤，不阻断历史查看。
pub(super) fn parse_state(bytes: &[u8]) -> Result<State, CoreError> {
    if let Ok(state) = serde_json::from_slice::<State>(bytes) {
        return Ok(state);
    }
    let mut raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
    let mut removed = Vec::new();
    if let Some(view) = raw.get_mut("view").and_then(serde_json::Value::as_object_mut) {
        if let Some(members) = view
            .get_mut("members")
            .and_then(serde_json::Value::as_array_mut)
        {
            members.retain(|m| {
                let is_narrator =
                    m.get("kind").and_then(serde_json::Value::as_str) == Some("narrator");
                if is_narrator
                    && let Some(name) = m.get("name").and_then(serde_json::Value::as_str)
                {
                    removed.push(name.to_owned());
                }
                !is_narrator
            });
        }
        if let Some(models) = view
            .get_mut("models")
            .and_then(serde_json::Value::as_object_mut)
        {
            models.remove("narrator");
        }
    }
    if !removed.is_empty()
        && let Some(root) = raw.as_object_mut()
    {
        for map_key in ["overrides", "mail", "delivering", "ahead"] {
            if let Some(map) = root
                .get_mut(map_key)
                .and_then(serde_json::Value::as_object_mut)
            {
                for name in &removed {
                    map.remove(name);
                }
            }
        }
    }
    serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))
}

/// 直到根日志引用成员之前，子会话属于创建事务。失败、取消和部分创建都不能遗留孤儿。
pub(super) struct StagedSessions {
    inner: Arc<CoreInner>,
    pub ids: Vec<String>,
}

impl Drop for StagedSessions {
    fn drop(&mut self) {
        if self.ids.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let inner = self.inner.clone();
        tokio::spawn(async move {
            for id in ids {
                if let Err(error) = inner.sessions.delete(&id).await {
                    tracing::warn!(%id, %error, "回收未提交的蜂群成员失败");
                }
            }
        });
    }
}

/// 工作副本不含历史帖。失败直接丢弃，读者只看到上一次已提交的状态。
pub(super) struct Tx {
    pub inner: Arc<CoreInner>,
    pub root: String,
    pub record: Arc<SessionRecord>,
    pub store: OwnedMutexGuard<Store>,
    pub state: State,
    pub posts: Vec<Post>,
    pub call: Option<String>,
    pub staged: StagedSessions,
    /// 只有恢复意图成功持久化后才重新布防、解除相关供应商熔断。
    pub recovery: Option<ClientCapabilitySnapshot>,
    pub recovered_providers: HashSet<String>,
    fresh: bool,
}

impl Tx {
    pub async fn open(inner: &Arc<CoreInner>, root: &str) -> Result<Self, CoreError> {
        Self::lock(inner, root, None).await
    }

    pub async fn lock(
        inner: &Arc<CoreInner>,
        root: &str,
        initial: Option<State>,
    ) -> Result<Self, CoreError> {
        let runtime = inner.runtime(root).await;
        let mut store = runtime
            .swarm
            .get_or_init(Default::default)
            .clone()
            .lock_owned()
            .await;
        let record = inner.sessions.get(root).await?;
        let marker = record.state.lock().await.swarm.as_deref().cloned();
        if store.commit != marker {
            *store = if let Some(commit) = marker {
                let record = Arc::clone(&record);
                tokio::task::spawn_blocking(move || Store::load(&record, commit))
                    .await
                    .map_err(|e| invalid(e.to_string()))??
            } else {
                Store::default()
            };
        }
        let fresh = initial.is_some();
        if fresh
            && store
                .data
                .as_ref()
                .is_some_and(|s| s.view.summary.phase != SwarmPhase::Off)
        {
            return Err(stale());
        }
        let state = initial.or_else(|| store.data.clone()).ok_or_else(stale)?;
        let staged = StagedSessions {
            inner: inner.clone(),
            ids: Vec::new(),
        };
        Ok(Self {
            inner: inner.clone(),
            root: root.into(),
            record,
            store,
            state,
            posts: Vec::new(),
            call: None,
            staged,
            recovery: None,
            recovered_providers: HashSet::new(),
            fresh,
        })
    }

    pub fn duplicate(&mut self, key: String) -> bool {
        if self.store.calls.contains(&key) {
            return true;
        }
        self.call = Some(key);
        false
    }

    pub fn arm(&mut self, caps: ClientCapabilitySnapshot) {
        self.store.live = Some(caps);
    }

    /// 延续会话追加事务的取消语义：从写附属帧到提交和发布都由同一任务持锁。
    pub async fn commit(self) -> Result<(), CoreError> {
        tokio::spawn(self.persist())
            .await
            .map_err(|e| invalid(e.to_string()))?
    }

    async fn persist(mut self) -> Result<(), CoreError> {
        let previous = self.store.commit.as_ref().map(|c| c.position);
        self.inner
            .sessions
            .ensure_write_lease(&self.root, &self.record, "moc-core")
            .await?;
        self.state.refresh_pulse();
        self.state.recompute_warnings();
        let summary = &mut self.state.view.summary;
        // 旧界面上确认的批量操作不能恢复确认后才中断的其它工作。
        if let Some(old) = self.store.commit.as_ref().map(|c| &c.summary)
            && old.swarm_id == summary.swarm_id
            && old.version == summary.version
            && old.pulse.interrupted != summary.pulse.interrupted
        {
            summary.version += 1;
        }
        summary.revision += 1;
        let summary = summary.clone();
        let file_path = path(&self.record, &summary)?;
        let delta = Delta {
            parent: if self.fresh { None } else { previous },
            posts: self.posts,
            call: self.call,
        };
        let state = self.state;
        let (position, delta, state) =
            tokio::task::spawn_blocking(move || -> Result<_, CoreError> {
                std::fs::create_dir_all(file_path.parent().expect("蜂群附属目录"))?;
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(file_path)?;
                let start = file.metadata()?.len();
                let mut buf = serde_json::to_vec(&delta).map_err(|e| invalid(e.to_string()))?;
                buf.push(b'\n');
                let snapshot = start + buf.len() as u64;
                serde_json::to_writer(&mut buf, &state).map_err(|e| invalid(e.to_string()))?;
                buf.push(b'\n');
                file.write_all(&buf)?;
                file.sync_data()?;
                Ok((
                    Position {
                        start,
                        snapshot,
                        end: start + buf.len() as u64,
                    },
                    delta,
                    state,
                ))
            })
            .await
            .map_err(|e| invalid(e.to_string()))??;
        let commit = Commit {
            summary: summary.clone(),
            position,
            previous,
            sessions: state
                .view
                .members
                .iter()
                .filter_map(|m| m.session_id.clone())
                .collect(),
        };
        self.inner
            .sessions
            .append(
                &self.root,
                EntryPayload::SwarmCommit {
                    commit: Box::new(commit.clone()),
                },
            )
            .await?;
        self.staged.ids.retain(|id| !commit.sessions.contains(id));
        if self.fresh {
            self.store.posts.clear();
            self.store.calls.clear();
            // 启动轮已在锁内登记为协调者；只清掉上一个群的成员预留。
            self.store.running.retain(|id| id == &self.root);
        }
        self.store.posts.extend(delta.posts);
        let resumed = self.recovery.is_some();
        if let Some(caps) = self.recovery {
            self.store.submitted_by = None;
            self.store.live = Some(caps);
            super::recovery::pace(&self.inner, self.recovered_providers);
        }
        self.store.calls.extend(delta.call);
        if summary.phase == SwarmPhase::Off || summary.paused {
            self.store.disarm();
        } else if !state.monitor_enabled()
            && let Some(timer) = self.store.timer.take()
        {
            timer.cancel();
        }
        let dispatch =
            self.store.live.is_some() && (resumed || !state.mail.is_empty()) && !summary.paused;
        self.store.data = Some(state);
        for id in &commit.sessions {
            self.inner.publish_session_update(
                id,
                None,
                SessionUpdate::SwarmChanged {
                    summary: summary.clone(),
                },
            );
        }
        self.store.commit = Some(commit);
        drop(self.store);
        if dispatch {
            super::scheduler::kick(&self.inner, &self.root, &summary.swarm_id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_runtime_alive_protects_armed_or_active_swarm_and_allows_idle_eviction() {
        let mut store = Store::default();
        assert!(!store.keeps_runtime_alive());

        // 仅布防（尚未写入内存态）或处于 Planning / Running 阶段时必须保留运行时。
        store.live = Some(ClientCapabilitySnapshot::default());
        assert!(store.keeps_runtime_alive());

        let mut state = State::new("root", "goal".into(), "demo/m:off".into(), 4);
        state.view.summary.phase = SwarmPhase::Planning;
        store.data = Some(state);
        assert!(store.keeps_runtime_alive());

        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Running;
        assert!(store.keeps_runtime_alive());

        // Pending 仅在待自动审批（submitted_by）时保护；普通静待用户审批可安全回收。
        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Pending;
        assert!(!store.keeps_runtime_alive());
        store.submitted_by = Some("op_1".into());
        assert!(store.keeps_runtime_alive());
        store.submitted_by = None;

        // Complete 若仍有待投递邮箱（如协调者最终汇报）则保护，清空后允许回收避免长期常驻。
        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Complete;
        assert!(!store.keeps_runtime_alive());
        store
            .data
            .as_mut()
            .unwrap()
            .mail
            .insert("coordinator".into(), Delivery::Board);
        assert!(store.keeps_runtime_alive());
        store.data.as_mut().unwrap().mail.clear();
        assert!(!store.keeps_runtime_alive());

        // 即使已解除布防，只要还有在途成员、阻塞等待者或监控计时器仍必须保护。
        store.disarm();
        assert!(!store.keeps_runtime_alive());

        store.running.insert("worker_1".into());
        assert!(store.keeps_runtime_alive());
        store.running.clear();

        store.blocked.insert("worker_1".into());
        assert!(store.keeps_runtime_alive());
        store.blocked.clear();

        store.timer = Some(CancellationToken::new());
        assert!(store.keeps_runtime_alive());
        store.disarm();
        assert!(!store.keeps_runtime_alive());
    }
}
