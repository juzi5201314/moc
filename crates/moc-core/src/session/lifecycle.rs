use super::SessionRecord;
use super::SessionTable;
use super::cache_budget::state_cache_bytes;
use super::entries::Entry;
use super::entries::SessionOrigin;
use super::load_orphans;
use super::sanitize_title;
use super::state::SessionState;
use super::store::PersistedSessionSummary;
use super::store::now_ms;
use super::stored::StoredEntry;
use crate::error::CoreError;
use crate::ids;
use moc_i18n::t;
use moc_protocol::methods::SessionEngine;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionPermission;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;

pub(crate) fn root_swarm_status(
    state: &SessionState,
) -> Option<moc_protocol::methods::SessionSwarmStatus> {
    state
        .swarm
        .as_ref()
        .filter(|commit| commit.summary.root_id == state.session.id)
        .and_then(|commit| crate::service::events::swarm_status_of(Some(&commit.summary)))
}

pub(crate) fn root_swarm_status_for_sidecar(
    sidecar: &Path,
    state: &SessionState,
) -> Option<moc_protocol::methods::SessionSwarmStatus> {
    let commit = state
        .swarm
        .as_ref()
        .filter(|commit| commit.summary.root_id == state.session.id)?;
    let mut status = crate::service::events::swarm_status_of(Some(&commit.summary))?;
    if status.phase == moc_protocol::methods::SwarmPhase::Running
        && !status.paused
        && status.pulse.workers.is_none()
        && status.pulse.members > 1
        && status.pulse.working == 0
        && status.pulse.queued == 0
        && status.pulse.interrupted == 0
    {
        status.pulse.workers = crate::swarm::cold_active_workers(
            sidecar,
            &commit.summary.swarm_id,
            commit.summary.revision,
        );
    }
    Some(status)
}

impl SessionTable {
    /// 只登记内存状态；transcript 在第一次 append 时才写盘，空会话不会留下文件。
    /// `compress` 由调用者传入本工作区的有效配置，格式在创建时固定。
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        cwd: impl AsRef<Path>,
        model: &str,
        engine: SessionEngine,
        permission: SessionPermission,
        title: Option<&str>,
        origin: SessionOrigin,
        compress: bool,
    ) -> Result<SessionInfo, CoreError> {
        self.create_with_worktree(
            cwd, model, engine, permission, title, origin, compress, None,
        )
        .await
    }

    /// 创建新会话并可选绑定受管工作树元信息；受管工作树会话按主仓库根分桶，
    /// 避免工作树回收后在 sessions 目录下留下单会话碎片目录。
    #[allow(clippy::too_many_arguments)]
    pub async fn create_with_worktree(
        &self,
        cwd: impl AsRef<Path>,
        model: &str,
        engine: SessionEngine,
        permission: SessionPermission,
        title: Option<&str>,
        origin: SessionOrigin,
        compress: bool,
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
    ) -> Result<SessionInfo, CoreError> {
        let cwd = cwd.as_ref();
        let session_id = if origin
            .agent
            .as_ref()
            .is_some_and(|meta| meta.boost.is_some())
        {
            format!(
                "{}{}",
                ids::BOOST_PREFIX,
                ids::session_id().trim_start_matches(ids::SESSION_PREFIX)
            )
        } else if origin
            .agent
            .as_ref()
            .and_then(|meta| meta.preset.as_deref())
            == Some(crate::agents::preset::PLAN_REVIEWER)
            // 审查者的 Explorer 也属于隔离分支：禁用插件、技能和外部写入式会话控制。
            || origin.parent_session_id.as_deref().is_some_and(|id| id.starts_with(ids::REVIEW_PREFIX))
        {
            format!(
                "{}{}",
                ids::REVIEW_PREFIX,
                ids::session_id().trim_start_matches(ids::SESSION_PREFIX)
            )
        } else {
            ids::session_id()
        };
        let created_at_ms = now_ms();
        let title = title
            .map(sanitize_title)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| t!("core.session.new_title").into_owned());
        let origin_parent = origin.parent_session_id.clone();
        let bucket_cwd = worktree
            .as_ref()
            .filter(|wt| wt.managed)
            .map(|wt| PathBuf::from(&wt.repo_root))
            .unwrap_or_else(|| cwd.to_path_buf());
        let header = Entry::header_with_worktree(
            session_id.clone(),
            cwd.to_string_lossy().into_owned(),
            model.to_owned(),
            engine,
            permission,
            origin,
            worktree,
            title,
            created_at_ms,
        );
        let state = SessionState::new(header.clone())?;
        // 子代理落在父会话目录里，代理树和目录树同构：删除父会话会一并删除整棵子树。
        let paths = match origin_parent.as_deref() {
            Some(parent) => {
                self.store
                    .paths_for_child(&bucket_cwd, parent, &session_id, created_at_ms, compress)
                    .await?
            }
            None if compress => {
                self.store
                    .paths_for_compressed(&bucket_cwd, &session_id, created_at_ms)
            }
            None => self
                .store
                .paths_for(&bucket_cwd, &session_id, created_at_ms),
        };
        let info = state.session_info();
        self.records.write().insert(
            session_id,
            Arc::new(SessionRecord {
                permission: parking_lot::RwLock::new(super::PermissionEpoch::new(state.permission)),
                permission_change: Mutex::new(()),
                state: Arc::new(Mutex::new(state)),
                prompt_lock: Arc::new(Mutex::new(())),
                skills_compacting: AtomicBool::new(false),
                title_generation: Default::default(),
                append_lock: Mutex::new(()),
                delivery_lock: Mutex::new(()),
                delivery_pending: AtomicBool::new(false),
                active: AtomicBool::new(true),
                pinned: AtomicBool::new(true),
                accessed: std::sync::atomic::AtomicU64::new(now_ms()),
                cache_bytes: 0,
                file: Mutex::new(None),
                header,
                paths,
                environment: parking_lot::RwLock::new(moc_shared::environment::current()),
                binding: parking_lot::Mutex::new((1, Some(now_ms()))),
                files: Default::default(),
                ownership: Default::default(),
                lease: parking_lot::Mutex::new(None),
                lease_gate: Default::default(),
                rewind_stash: parking_lot::Mutex::new(Vec::new()),
                orphaned_agents: parking_lot::Mutex::new(BTreeSet::new()),
            }),
        );
        Ok(info)
    }

    /// 返回已加载会话；磁盘会话按需读入。
    pub async fn get(&self, session_id: &str) -> Result<Arc<SessionRecord>, CoreError> {
        self.get_optional(session_id)
            .await?
            .ok_or_else(|| CoreError::Session(format!("SESSION_NOT_FOUND: {session_id}")))
    }

    /// 只有内存和磁盘都没有记录时才返回 None，锁冲突和读取失败原样传播。
    pub(crate) async fn get_optional(
        &self,
        session_id: &str,
    ) -> Result<Option<Arc<SessionRecord>>, CoreError> {
        if let Some(record) = self.records.read().get(session_id).cloned() {
            record.accessed.store(now_ms(), Ordering::Relaxed);
            return Ok(Some(record));
        }
        self.load_record(session_id).await
    }

    // 热命中不携带磁盘加载和缓存驱逐代码；冷状态机不再内联到每个会话调用点。
    #[inline(never)]
    pub(super) async fn load_record(
        &self,
        session_id: &str,
    ) -> Result<Option<Arc<SessionRecord>>, CoreError> {
        let gate = {
            let mut loading = self.loading.lock();
            loading.retain(|_, gate| gate.strong_count() > 0);
            let slot = loading.entry(session_id.to_owned()).or_default();
            if let Some(gate) = slot.upgrade() {
                gate
            } else {
                let gate = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&gate);
                gate
            }
        };
        let _loading = gate.lock().await;
        if let Some(record) = self.records.read().get(session_id).cloned() {
            record.accessed.store(now_ms(), Ordering::Relaxed);
            return Ok(Some(record));
        }
        let Some(paths) = self.store.find(session_id).await? else {
            return Ok(None);
        };
        // 单飞门闩内先取得所有权；只有写入升级才核对队列和修复残尾。
        let ownership = self
            .locking
            .then(|| self.own(paths.lock_file(session_id), "moc-core"))
            .transpose()?;
        let file = self.store.open(&paths).await?;
        let state = self.store.read_state(&paths).await?;
        if state.session.id != session_id {
            return Err(CoreError::Session(
                t!(
                    "core.err.transcript_id_mismatch",
                    id = state.session.id,
                    name = session_id
                )
                .into_owned(),
            ));
        }
        let header = state
            .entries
            .first()
            .map(StoredEntry::to_entry)
            .ok_or_else(|| {
                CoreError::Session(t!("core.err.transcript_no_session_header").into_owned())
            })?;
        let orphaned_agents = load_orphans(&paths).await;
        let (state, cache_bytes) = moc_shared::task::spawn_blocking(move || {
            let bytes = state_cache_bytes(&state);
            (state, bytes)
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?;
        let record = Arc::new(SessionRecord {
            permission: parking_lot::RwLock::new(super::PermissionEpoch::new(state.permission)),
            permission_change: Mutex::new(()),
            state: Arc::new(Mutex::new(state)),
            prompt_lock: Arc::new(Mutex::new(())),
            skills_compacting: AtomicBool::new(false),
            title_generation: Default::default(),
            append_lock: Mutex::new(()),
            delivery_lock: Mutex::new(()),
            delivery_pending: AtomicBool::new(true),
            active: AtomicBool::new(true),
            pinned: AtomicBool::new(false),
            accessed: std::sync::atomic::AtomicU64::new(now_ms()),
            cache_bytes,
            file: Mutex::new(Some(file)),
            header,
            paths,
            environment: Default::default(),
            binding: Default::default(),
            files: Default::default(),
            ownership: parking_lot::Mutex::new(ownership),
            lease: parking_lot::Mutex::new(None),
            lease_gate: Default::default(),
            rewind_stash: parking_lot::Mutex::new(Vec::new()),
            orphaned_agents: parking_lot::Mutex::new(orphaned_agents),
        });
        let mut evicted = Vec::new();
        let record = {
            let mut records = self.records.write();
            let record = Arc::clone(records.entry(session_id.to_owned()).or_insert(record));
            let mut idle: Vec<_> = records
                .iter()
                .filter(|(_, record)| !record.pinned.load(Ordering::Acquire))
                .map(|(id, record)| {
                    (
                        id.clone(),
                        record.accessed.load(Ordering::Relaxed),
                        record.cache_bytes,
                    )
                })
                .collect();
            idle.sort_unstable_by_key(|(_, accessed, _)| *accessed);
            let mut bytes = idle
                .iter()
                .fold(0usize, |sum, (_, _, size)| sum.saturating_add(*size));
            let mut count = idle.len();
            for (id, _, size) in idle {
                if count <= 4 && bytes <= 64 * 1024 * 1024 {
                    break;
                }
                // Arc 只由表持有才可移除：在途 RPC、提示锁或工具仍使用时不能产生第二份 record。
                if records.get(&id).is_some_and(|record| {
                    Arc::strong_count(record) == 1
                        && Arc::strong_count(&record.state) == 1
                        && Arc::strong_count(&record.prompt_lock) == 1
                }) {
                    if let Some(removed) = records.remove(&id) {
                        removed.revoke_permission();
                        evicted.push(removed);
                    }
                    bytes = bytes.saturating_sub(size);
                    count -= 1;
                }
            }
            record
        };
        for removed in &evicted {
            self.cache_record_listing(removed).await;
        }
        Ok(Some(record))
    }

    /// 仅返回当前已驻留内存的会话句柄，绝不触发磁盘冷加载。
    pub(crate) fn get_loaded(&self, session_id: &str) -> Option<Arc<SessionRecord>> {
        self.records.read().get(session_id).cloned()
    }

    /// 把已加载会话的最新摘要与累计用量写回 `SessionStore` 列表缓存，淘汰/卸载后免重扫磁盘。
    pub(crate) async fn cache_record_listing(&self, record: &SessionRecord) {
        // 与 append/rewrite 同一锁顺序，版本和状态必须来自同一次提交。
        let file = record.file.lock().await;
        if let Some(file) = file.as_ref() {
            let state = record.state.lock().await;
            let has_message = state
                .entries
                .iter()
                .any(|stored| stored.message_entry().is_some());
            self.store.cache_listing(
                &record.paths.transcript,
                file.revision(),
                has_message.then(|| super::store::CachedListing {
                    info: state.session_info(),
                    last_finish_reason: state.last_finish_reason.clone(),
                    last_finish_at_ms: state.last_finish_at_ms,
                    suspend_reason: state.last_suspend.as_ref().map(|s| s.reason),
                    has_message,
                    pending_delivery: !state.delivery.outbox.is_empty(),
                    retired_actor: state.retired_actor(),
                    usage: state.usage_snapshot(),
                    swarm: root_swarm_status_for_sidecar(&record.paths.sidecar, &state),
                    agent_message: None,
                }),
            );
        }
    }

    /// 该会话当前标记为孤儿的子代理 id。
    ///
    /// 已加载会话读内存集合；未加载时只读 sidecar 里的标记文件，不加载整个
    /// transcript——名册构建是热路径，不能为这点数据付全量解析的代价。
    pub(crate) async fn orphan_marks(&self, session_id: &str) -> BTreeSet<String> {
        if let Some(record) = self.records.read().get(session_id) {
            return record.orphaned_agents.lock().clone();
        }
        match self.store.find(session_id).await {
            Ok(Some(paths)) => load_orphans(&paths).await,
            _ => BTreeSet::new(),
        }
    }

    /// 对外全局会话列表：只返回顶层会话，排除子代理。
    ///
    /// 磁盘上的日志是跨进程的唯一依据，不能用缓存状态覆盖外部更新；内部代理树构建
    /// 请用 [`Self::known`]。
    pub async fn list(&self) -> Result<Vec<SessionInfo>, CoreError> {
        Ok(self
            .list_with_finish_reasons()
            .await?
            .into_iter()
            .map(|(info, _)| info)
            .collect())
    }

    /// 列出顶层会话及冷恢复摘要（结束原因、蜂群状态与外部锁），供 `session/list` 初始化侧栏。
    ///
    /// 本实例持有的写租约直接在内存中短路，其余会话在单次 `spawn_blocking` 批量探测 `.lock`。
    pub async fn list_root_summaries(
        &self,
    ) -> Result<Vec<super::store::PersistedSessionSummary>, CoreError> {
        let mut sessions = self.list_unlocked_root_summaries().await?;
        self.populate_external_locks(&mut sessions, |summary| &mut summary.info)
            .await?;
        Ok(sessions)
    }

    /// 列出顶层会话，同时返回每条会话最近一次写入的结束原因。
    pub async fn list_with_finish_reasons(
        &self,
    ) -> Result<Vec<(SessionInfo, Option<moc_llm::FinishReason>)>, CoreError> {
        Ok(self
            .list_root_summaries()
            .await?
            .into_iter()
            .map(|summary| (summary.info, summary.last_finish_reason))
            .collect())
    }

    /// 无锁列出顶层会话（供 `session/search` 预筛候选，零 `.lock` 探测）。
    pub(super) async fn list_unlocked(&self) -> Result<Vec<SessionInfo>, CoreError> {
        Ok(self
            .list_unlocked_root_summaries()
            .await?
            .into_iter()
            .map(|summary| summary.info)
            .collect())
    }

    async fn list_unlocked_root_summaries(
        &self,
    ) -> Result<Vec<super::store::PersistedSessionSummary>, CoreError> {
        let records: Vec<_> = self.records.read().values().cloned().collect();
        for record in records {
            self.cache_record_listing(&record).await;
        }
        let summaries = self.store.list_summaries_unlocked().await?;
        Ok(summaries
            .into_iter()
            .filter(|summary| !summary.info.is_subagent())
            .collect())
    }

    /// 跳过本实例持有的写租约，批量探测其余会话的 `.lock` 并回填 `SessionInfo.lock`。
    pub(super) async fn populate_external_locks<T>(
        &self,
        items: &mut [T],
        mut info_of: impl FnMut(&mut T) -> &mut SessionInfo,
    ) -> Result<(), CoreError> {
        if items.is_empty() {
            return Ok(());
        }
        let held_ids: std::collections::HashSet<String> = {
            let records = self.records.read();
            records
                .iter()
                .filter(|&(_, record)| {
                    record.lease.lock().is_some() || record.ownership.lock().is_some()
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        let to_probe: Vec<String> = items
            .iter_mut()
            .map(|item| &info_of(item).id)
            .filter(|id| !held_ids.contains(*id))
            .cloned()
            .collect();
        let mut locks = self.store.probe_locks(to_probe).await?;
        for item in items {
            let info = info_of(item);
            info.lock = if held_ids.contains(&info.id) {
                None
            } else {
                locks.remove(&info.id)
            };
        }
        Ok(())
    }

    /// 已知会话（附带最近终态）：合并磁盘上的会话和内存里已加载的会话，内存记录优先。
    ///
    /// `list` 只看磁盘，而 transcript 要到首次写入 entry 或插件状态时才写入磁盘：
    /// `session/new` 和刚 spawn 的子代理可能只存在于内存里，解析代理关系时仍须可见。
    pub async fn known_with_finish_reasons(
        &self,
    ) -> Result<Vec<(SessionInfo, Option<moc_llm::FinishReason>)>, CoreError> {
        Ok(self
            .known_summaries()
            .await?
            .into_iter()
            .map(|summary| (summary.info, summary.last_finish_reason))
            .collect())
    }

    /// 已知会话完整摘要（含最近终态、挂起原因及是否已持久化消息）；合并磁盘与内存，内存记录优先。
    pub async fn known_summaries(&self) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let summaries = self.store.scan_summaries_unlocked().await?;
        let records = self.records.read().values().cloned().collect();
        Ok(Self::merge_summaries((*summaries).clone(), records).await)
    }

    /// 名册只需自身、父会话和两者的直接子代理，不遍历无关工作区和更深的子树。
    pub(crate) async fn peer_summaries(
        &self,
        session_id: &str,
    ) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let record = self.get(session_id).await?;
        let parent = record.parent_id();
        let mut paths = self
            .store
            .child_journals(&record.paths.sidecar, false)
            .await?;
        if let Some(id) = parent {
            let directory = record
                .paths
                .transcript
                .parent()
                .expect("子代理日志位于父会话目录中");
            paths.extend(self.store.child_journals(directory, false).await?);
            let loaded = self
                .records
                .read()
                .get(id)
                .map(|r| r.paths.transcript.clone());
            let journal = match loaded {
                Some(path) => Some(path),
                None => self.store.parent_journal(directory, id).await?,
            };
            paths.extend(journal);
        }
        self.local_summaries(paths, |id, record| {
            id == session_id
                || parent == Some(id)
                || record
                    .parent_id()
                    .is_some_and(|p| p == session_id || Some(p) == parent)
        })
        .await
    }

    pub(crate) async fn child_summaries(
        &self,
        root_id: &str,
    ) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let root = self.get(root_id).await?;
        let paths = self
            .store
            .child_journals(&root.paths.sidecar, false)
            .await?;
        self.local_summaries(paths, |_, r| r.parent_id() == Some(root_id))
            .await
    }
    /// 子代理目录与会话树同构。恢复时只读这棵树，包括尚未写入磁盘的子会话。
    pub(crate) async fn descendant_summaries(
        &self,
        root_id: &str,
    ) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let root = self.get(root_id).await?;
        let sidecar = &root.paths.sidecar;
        let paths = self.store.child_journals(sidecar, true).await?;
        self.local_summaries(paths, |_, record| {
            record.paths.transcript.starts_with(sidecar)
        })
        .await
    }

    async fn local_summaries(
        &self,
        mut paths: Vec<PathBuf>,
        include: impl Fn(&str, &SessionRecord) -> bool,
    ) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let records: Vec<_> = self
            .records
            .read()
            .iter()
            .filter(|(id, r)| include(id, r))
            .map(|(_, r)| Arc::clone(r))
            .collect();
        // 内存摘要始终覆盖同一日志。先排除这些路径，避免每次追加都使名册重扫活跃日志。
        let loaded: std::collections::HashSet<_> =
            records.iter().map(|r| &r.paths.transcript).collect();
        paths.retain(|path| !loaded.contains(path));
        let summaries = self.store.summaries_for_unlocked(paths).await?;
        Ok(Self::merge_summaries(summaries, records).await)
    }

    async fn merge_summaries(
        summaries: Vec<PersistedSessionSummary>,
        records: Vec<Arc<SessionRecord>>,
    ) -> Vec<PersistedSessionSummary> {
        let mut sessions: HashMap<_, _> = summaries
            .into_iter()
            .map(|summary| (summary.info.id.clone(), summary))
            .collect();
        for record in records {
            let state = record.state.lock().await;
            let info = state.session_info();
            let has_message = state
                .entries
                .iter()
                .any(|stored| stored.message_entry().is_some());
            sessions.insert(
                info.id.clone(),
                PersistedSessionSummary {
                    info,
                    last_finish_reason: state.last_finish_reason.clone(),
                    last_finish_at_ms: state.last_finish_at_ms,
                    suspend_reason: state.last_suspend.as_ref().map(|s| s.reason),
                    has_message,
                    pending_delivery: !state.delivery.outbox.is_empty(),
                    retired_actor: state.retired_actor(),
                    usage: state.usage_snapshot(),
                    swarm: root_swarm_status_for_sidecar(&record.paths.sidecar, &state),
                },
            );
        }
        let mut sessions: Vec<_> = sessions.into_values().collect();
        // 固定顺序：按创建时间排列，子代理的解析顺序因此稳定，等待快照不会随哈希顺序抖动。
        sessions.sort_unstable_by(|left, right| {
            left.info
                .created_at_ms
                .cmp(&right.info.created_at_ms)
                .then_with(|| left.info.id.cmp(&right.info.id))
        });
        sessions
    }

    /// 已知会话：合并磁盘上的会话和内存里已加载的会话，内存记录优先。
    pub async fn known(&self) -> Result<Vec<SessionInfo>, CoreError> {
        Ok(self
            .known_summaries()
            .await?
            .into_iter()
            .map(|summary| summary.info)
            .collect())
    }

    /// 从内存表里卸载会话，不删除 JSONL 和 sidecar。
    pub async fn unload(&self, session_id: &str) -> Result<(), CoreError> {
        let record = self.get(session_id).await?;
        let _prompt = record.try_prompt_lock()?;
        let _change = record.permission_change.lock().await;
        let mut gate = record.lease_gate.lock().await;
        self.check_record(session_id, &record)?;
        self.cache_record_listing(&record).await;
        self.unload_locked(session_id, &record, &mut gate);
        Ok(())
    }

    /// 调用方同时持有提示锁、权限变更锁和生命周期门闩。
    pub(crate) fn unload_locked(
        &self,
        session_id: &str,
        record: &SessionRecord,
        gate: &mut super::queue::QueueState,
    ) {
        record.active.store(false, Ordering::Release);
        record.revoke_permission();
        self.records.write().remove(session_id);
        self.release_locked(record, gate);
    }

    pub async fn delete(&self, session_id: &str) -> Result<(), CoreError> {
        let record = self.get(session_id).await?;
        let _prompt = record.try_prompt_lock()?;
        let _change = record.permission_change.lock().await;
        let mut gate = record.lease_gate.lock().await;
        self.acquire_locked(session_id, &record, "moc-core", &mut gate)
            .await?;
        self.delete_locked(session_id, &record, &mut gate).await
    }

    pub(crate) async fn delete_locked(
        &self,
        session_id: &str,
        record: &SessionRecord,
        gate: &mut super::queue::QueueState,
    ) -> Result<(), CoreError> {
        let _append = record.append_lock.lock().await;
        // 删除期间保持租约：先让文件从磁盘消失，再放开内核锁，否则另一个进程
        // 可能在 release 与 delete 之间抢到租约并开始写一个正在被删除的会话。
        let result = self.store.delete(session_id, &record.paths).await;
        // 删除失败也可能已移除 transcript；必须停用旧记录并释放独立于索引的租约，
        // 避免持有旧句柄的追加请求继续写入已被删除的文件。
        self.unload_locked(session_id, record, gate);
        result
    }
}
