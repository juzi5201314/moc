use super::SessionRecord;
use super::SessionTable;
use super::archive;
use super::entries;
use super::entries::Entry;
use super::entries::EntryPayload;
use super::state::SessionState;
use super::store::SessionFile;
use super::store::now_ms;
use super::stored::StoredEntry;
use crate::error::CoreError;
use moc_i18n::t;
use moc_llm::FinishReason;
use moc_llm::Message;
use moc_protocol::methods::ToolExecution;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// 标题生成读取到的标题与历史尾部。正常追加不会作废快照。
pub(crate) struct TitleSnapshot {
    pub title_id: Option<String>,
    pub tip: Option<(usize, String)>,
    pub generation: u64,
}

impl TitleSnapshot {
    pub(crate) fn new(record: &SessionRecord, state: &SessionState, include_tip: bool) -> Self {
        Self {
            title_id: state.title_entry_id.clone(),
            tip: include_tip.then(|| (state.entries.len() - 1, state.last_entry_id.clone())),
            generation: record.title_generation.load(Ordering::Relaxed),
        }
    }

    /// 新一轮评估取代仍在等待的旧结果，即使本次决定保留原标题。
    pub(crate) fn for_refresh(record: &SessionRecord, state: &SessionState) -> Self {
        record.title_generation.fetch_add(1, Ordering::Relaxed);
        Self::new(record, state, true)
    }
}

impl SessionRecord {
    pub(crate) async fn begin_title_regeneration(
        &self,
    ) -> (
        super::state::SessionMetadata,
        TitleSnapshot,
        Arc<Vec<StoredEntry>>,
    ) {
        // 与提交共用追加锁。手动请求取得快照后，旧的自动标题结果即失效。
        let _append = self.append_lock.lock().await;
        let state = self.state.lock().await;
        self.title_generation.fetch_add(1, Ordering::Relaxed);
        (
            state.metadata(),
            TitleSnapshot::new(self, &state, true),
            Arc::clone(&state.entries),
        )
    }
}
impl SessionTable {
    /// 把内存里已缓冲、尚未写入磁盘的条目（header 之后的簿记链）补写到刚创建的
    /// transcript；后续 append 的 parent_id 才不会指向未写入的条目。
    pub(super) async fn flush_buffered_entries(
        record: &Arc<SessionRecord>,
        file: &SessionFile,
    ) -> Result<(), CoreError> {
        let buffered: Vec<Entry> = {
            let state = record.state.lock().await;
            state
                .entries
                .iter()
                .skip(1)
                .map(StoredEntry::to_entry)
                .collect()
        };
        for stored in &buffered {
            file.append(stored, None).await?;
        }
        Ok(())
    }

    pub(crate) async fn ensure_transcript_header(
        &self,
        record: &Arc<SessionRecord>,
    ) -> Result<(), CoreError> {
        let mut file = record.file.lock().await;
        if file.is_none() {
            let created =
                SessionFile::create_with_header(&record.paths.transcript, &record.header).await?;
            Self::flush_buffered_entries(record, &created).await?;
            *file = Some(created);
        }
        Ok(())
    }

    /// 在追加锁内检查标题和历史，再提交变更。
    pub(crate) async fn apply_generated_title(
        &self,
        record: Arc<SessionRecord>,
        session_id: &str,
        snapshot: TitleSnapshot,
        new_title: &str,
        provisional: bool,
    ) -> Result<Option<Entry>, CoreError> {
        let title = super::sanitize_title(new_title);
        if title.is_empty() {
            return Ok(None);
        }
        let use_lease = self.locking;

        let sid = session_id.to_owned();
        let commit_hook = self.commit_hook();
        moc_shared::task::spawn_result(async move {
            let _append = record.append_lock.lock().await;
            if !record.active.load(Ordering::Acquire) {
                tracing::info!(session_id = %sid, "会话已卸载或删除，跳过模型标题回写");
                return Ok(None);
            }
            let entry = {
                let state = record.state.lock().await;
                if state.title_entry_id != snapshot.title_id
                    || record.title_generation.load(Ordering::Relaxed) != snapshot.generation
                    || snapshot.tip.is_some_and(|(index, id)| {
                        state
                            .entries
                            .get(index)
                            .is_none_or(|entry| entry.id() != id)
                    })
                    || (state.title_automatic
                        && state.session.title == title
                        && state.title_provisional == provisional)
                {
                    return Ok(None);
                }
                Entry::from_payload(
                    EntryPayload::TitleChange {
                        title,
                        provisional,
                        automatic: true,
                    },
                    state.last_entry_id.clone(),
                    now_ms(),
                )
            };
            let _lease = if use_lease {
                Some(record.lease.lock().clone().ok_or_else(|| {
                    CoreError::Session(t!("core.err.title_lease_released").into_owned())
                })?)
            } else {
                None
            };
            let file_slot = record.file.lock().await;
            if let Some(file) = file_slot.as_ref() {
                file.append(&entry, None).await?;
            }
            let mut state = record.state.lock().await;
            state.apply_entry(entry.clone());
            if let Some(hook) = &commit_hook {
                hook(
                    &sid,
                    &state,
                    super::SessionCommitEvent::Appended(entry.clone()),
                );
            }
            record.rewind_stash.lock().clear();
            Ok(Some(entry))
        })
        .await
        .map_err(|error| {
            CoreError::Session(t!("core.err.session_write_interrupted", error = error).into_owned())
        })?
    }

    /// 追加新 entry；持有状态锁时不跨文件 I/O 的 await。
    ///
    /// transcript 文件还不存在时（新会话尚未写盘），非消息条目只应用到内存：
    /// 纯配置变更（换模型/权限/引擎等）的空会话不会在磁盘上留下 JSONL 文件，
    /// 也不会出现在 `session/list` 里。第一条消息到来时才把整链
    /// （header + 已缓冲的簿记条目 + 本条消息）一并写入磁盘。
    pub async fn append(
        &self,
        session_id: &str,
        payload: EntryPayload,
    ) -> Result<Entry, CoreError> {
        self.append_reserved(session_id, payload, None, None).await
    }

    /// 回合约束、候选和收件确认随对应消息一起提交，不另开日志事务。
    pub(crate) async fn append_turn(
        &self,
        session_id: &str,
        payload: EntryPayload,
        turn: super::entries::TurnCommit,
    ) -> Result<Entry, CoreError> {
        self.append_reserved(session_id, payload, None, Some(turn))
            .await
    }
    pub(crate) async fn append_reserved(
        &self,
        session_id: &str,
        payload: EntryPayload,
        reserved: Option<String>,
        turn: Option<entries::TurnCommit>,
    ) -> Result<Entry, CoreError> {
        self.append_once(session_id, payload, reserved, turn)
            .await?
            .ok_or_else(|| CoreError::Session("重复的会话提交".into()))
    }

    pub(crate) async fn append_injected(
        &self,
        session_id: &str,
        id: String,
        message: Message,
        agent: Option<moc_protocol::AgentMessageMeta>,
    ) -> Result<Entry, CoreError> {
        let payload = if agent.is_some() {
            EntryPayload::Message {
                message,
                tool: None,
                finish_reason: None,
                agent,
                goal: None,
            }
        } else {
            EntryPayload::UserInput {
                message,
                source: entries::UserInput::Manual,
            }
        };
        self.append_reserved(session_id, payload, Some(id), None)
            .await
    }

    pub(crate) async fn append_once(
        &self,
        session_id: &str,
        payload: EntryPayload,
        reserved: Option<String>,
        turn: Option<super::entries::TurnCommit>,
    ) -> Result<Option<Entry>, CoreError> {
        let record = self.get(session_id).await?;
        let result_lease = self.locking
            && matches!(
                payload,
                EntryPayload::AgentResult { .. } | EntryPayload::SwarmCommit { .. }
            );
        if result_lease {
            self.ensure_write_lease(session_id, &record, "moc-core")
                .await?;
        }
        record.pinned.store(true, Ordering::Release);
        let sid = session_id.to_owned();
        let commit_hook = self.commit_hook();
        // 写入事务放在独立任务里：即使请求的 future 被丢弃，磁盘和内存的提交也必须完成。
        moc_shared::task::spawn_result(async move {
            let _append = record.append_lock.lock().await;
            let _lease = if result_lease {
                Some(record.lease.lock().clone().ok_or_else(|| {
                    CoreError::Session(t!("core.err.lease_released").into_owned())
                })?)
            } else {
                None
            };
            if !record.active.load(Ordering::Acquire) {
                return Err(CoreError::Session(
                    "SESSION_NOT_FOUND: 会话已卸载或删除".into(),
                ));
            }
            let mut payload = payload;
            let runtime_error = match &mut payload {
                EntryPayload::PromptEnd { error, .. } => error.take(),
                _ => None,
            };
            let entry = {
                let state = record.state.lock().await;
                if !state.delivery.should_write(&payload, turn.as_ref())? {
                    return Ok(None);
                }
                if let EntryPayload::AgentResult { meta, .. } = &payload
                    && record.orphaned_agents.lock().contains(&meta.agent_id)
                {
                    return Ok(None);
                }
                if matches!(
                    turn.as_ref(),
                    Some(
                        entries::TurnCommit::Notifications { .. }
                            | entries::TurnCommit::ReviewReminder { .. }
                    )
                ) && let EntryPayload::Reminder { message, .. } = &payload
                    && let Some(context) = &state.clm_context
                    && context.len()
                        + 1
                        + serde_json::to_string(message)
                            .expect("模型消息必须可序列化")
                            .len()
                        > crate::clm::MAX_CONTEXT_BYTES
                {
                    return Err(CoreError::ContextOverflow(
                        "CLM live context exceeded its byte limit".into(),
                    ));
                }
                if let EntryPayload::SwarmCommit { commit } = &payload
                    && commit.previous != state.swarm.as_deref().map(|c| c.position)
                {
                    return Err(CoreError::Session(
                        moc_i18n::t!("core.swarm.stale").into_owned(),
                    ));
                }
                // 在追加锁内按实际提交顺序定号，撤回或校验失败的输入不占号。
                if let EntryPayload::UserInput { message, .. } = &mut payload {
                    super::images::number(message, state.user_images.len());
                }
                let mut entry = Entry::from_payload(payload, state.last_entry_id.clone(), now_ms());
                if let (Some(reserved), Entry::Message { id, .. }) = (&reserved, &mut entry) {
                    id.clone_from(reserved);
                }
                if let Entry::Message { turn: slot, .. } = &mut entry {
                    *slot = turn.map(Box::new);
                }
                entry
            };
            let mut file_slot = record.file.lock().await;
            if file_slot.is_none()
                && matches!(entry, Entry::Message { .. } | Entry::SwarmCommit { .. })
            {
                let file =
                    SessionFile::create_with_header(&record.paths.transcript, &record.header)
                        .await?;
                // 内存里已缓冲的簿记条目按原序补写，保持 parent_id 链完整。
                Self::flush_buffered_entries(&record, &file).await?;
                *file_slot = Some(file);
            }
            if let Some(file) = file_slot.as_ref() {
                file.append_with_sync(&entry, None, reserved.is_some())
                    .await?;
            }
            let freeze_old = {
                let mut state = record.state.lock().await;
                let moved = matches!(&entry, Entry::WorktreeChange { cwd, .. } if *cwd != state.session.cwd);
                state.apply_entry_with_error(entry.clone(), runtime_error);
                if moved || matches!(entry, Entry::PermissionChange { .. }) {
                    // 切换工作目录后，原工作区的临时目录授权不再适用。
                    record.sync_permission(state.permission, true);
                }
                // 在持有 `record.state` 锁期间同步触发提交钩子，保证历史与运行投影切换无空窗。
                if let Some(hook) = &commit_hook {
                    hook(
                        &sid,
                        &state,
                        super::SessionCommitEvent::Appended(entry.clone()),
                    );
                }
                matches!(
                    &entry,
                    Entry::Compaction { .. } | Entry::ResetBoundary { .. }
                ) || (matches!(&entry, Entry::Message { .. })
                    && (state.unfrozen_bytes >= archive::FREEZE_BYTES
                        || (state.transcript.len() > archive::HOT_MESSAGES
                            && state.transcript.len() % 1024 == 0)))
            };
            if freeze_old {
                let snapshot = record.state.lock().await.clone();
                let frozen = moc_shared::task::spawn_blocking(move || {
                    archive::prepare(&snapshot, 0..archive::cold_end(&snapshot))
                })
                .await;
                match frozen {
                    Ok(Ok(batch)) => batch.apply(&mut *record.state.lock().await),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "检查点已提交，正文冻结失败，保留完整内存正文")
                    }
                    Err(error) => tracing::warn!(%error, "检查点已提交，正文冻结任务失败"),
                }
            }
            // 回退后写入新历史会斩断可前滚的尾部：栈顶接不上新 tip 就整栈作废。
            {
                let mut stash = record.rewind_stash.lock();
                let chained = stash
                    .last()
                    .and_then(|tail| tail.first())
                    .is_some_and(|first| first.parent_id() == Some(entry.id()));
                if !chained {
                    stash.clear();
                }
            }
            Ok(Some(entry))
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
    }

    /// 追加一条消息 entry。
    pub async fn append_message(
        &self,
        session_id: &str,
        message: Message,
        tool: Option<ToolExecution>,
        finish_reason: Option<FinishReason>,
    ) -> Result<Entry, CoreError> {
        self.append(
            session_id,
            EntryPayload::Message {
                message,
                tool,
                finish_reason,
                agent: None,
                goal: None,
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn append_tool_result(
        &self,
        session_id: &str,
        message: Message,
        tool: ToolExecution,
        finish_reason: Option<FinishReason>,
        recovery: Option<entries::ToolRecovery>,
        evidence: Option<Box<entries::ToolEvidence>>,
        turn: Option<entries::TurnCommit>,
    ) -> Result<Entry, CoreError> {
        self.append_reserved(
            session_id,
            EntryPayload::ToolMessage {
                message,
                tool,
                finish_reason,
                recovery,
                evidence,
            },
            None,
            turn,
        )
        .await
    }

    pub(crate) async fn append_user_input(
        &self,
        session_id: &str,
        message: Message,
        source: entries::UserInput,
    ) -> Result<Entry, CoreError> {
        self.append(session_id, EntryPayload::UserInput { message, source })
            .await
    }

    pub(crate) async fn append_queued_input(
        &self,
        session_id: &str,
        message: Message,
        source: entries::UserInput,
        entry_id: String,
    ) -> Result<Entry, CoreError> {
        self.append_reserved(
            session_id,
            EntryPayload::UserInput { message, source },
            Some(entry_id),
            None,
        )
        .await
    }

    /// 追加一次完整的模型响应 entry（带模型、正文段时间窗与可选的上游上下文锚点）。
    pub async fn append_response(
        &self,
        session_id: &str,
        message: Message,
        finish_reason: FinishReason,
        meta: moc_protocol::ResponseMeta,
        context_anchor: Option<entries::PersistedContextAnchor>,
        turn: Option<entries::TurnCommit>,
    ) -> Result<Entry, CoreError> {
        self.append_reserved(
            session_id,
            EntryPayload::Response {
                message,
                finish_reason,
                meta,
                context_anchor,
            },
            None,
            turn,
        )
        .await
    }

    /// 追加一条代理间消息 entry（带来源信息）。
    pub async fn append_agent_message(
        &self,
        session_id: &str,
        message: Message,
        agent: moc_protocol::methods::AgentMessageMeta,
    ) -> Result<Entry, CoreError> {
        self.append(
            session_id,
            EntryPayload::Message {
                message,
                tool: None,
                finish_reason: None,
                agent: Some(agent),
                goal: None,
            },
        )
        .await
    }

    /// 追加一条 goal 续跑消息 entry（带来源信息）。
    pub async fn append_goal_message(
        &self,
        session_id: &str,
        message: Message,
        goal: moc_protocol::methods::GoalRoundMeta,
    ) -> Result<Entry, CoreError> {
        self.append(
            session_id,
            EntryPayload::Message {
                message,
                tool: None,
                finish_reason: None,
                agent: None,
                goal: Some(goal),
            },
        )
        .await
    }

    /// 追加一条蜂群系统唤醒 entry（`Role::Custom` + 结构化元信息）。
    pub async fn append_swarm_wake(
        &self,
        session_id: &str,
        meta: moc_protocol::methods::SwarmWakeMeta,
        body: String,
    ) -> Result<Entry, CoreError> {
        self.append(session_id, EntryPayload::SwarmWake { meta, body })
            .await
    }

    /// 追加一条目标变更 entry；`None` 载荷是清除墓碑。
    pub async fn append_goal_change(
        &self,
        session_id: &str,
        goal: Option<entries::GoalSnapshot>,
    ) -> Result<Entry, CoreError> {
        self.append(session_id, EntryPayload::GoalChange { goal })
            .await
    }

    /// 追加一条运行时提醒 entry。
    ///
    /// 提醒落库后成为历史的一部分，所以只在条目内容变化时写一次；`items` 是本次
    /// 真正写进去的条目摘要，重放时据此判断哪些条目已经在历史里。
    pub async fn append_reminder(
        &self,
        session_id: &str,
        message: Message,
        items: Vec<moc_protocol::ReminderItem>,
    ) -> Result<Entry, CoreError> {
        self.append(session_id, EntryPayload::Reminder { message, items })
            .await
    }

    /// 原子替换 transcript，同时重建内存里的状态。
    pub async fn rewrite(&self, session_id: &str, entries: Vec<Entry>) -> Result<(), CoreError> {
        self.rewrite_current_with_reason(
            session_id,
            None,
            move |_| async move { Ok((entries, ())) },
        )
        .await
    }

    /// 原子替换 transcript 并附带重置原因，在持有状态锁期间同步发出 `HistoryReset`。
    pub(crate) async fn rewrite_with_reason(
        &self,
        session_id: &str,
        entries: Vec<Entry>,
        reason: moc_protocol::methods::HistoryResetReason,
    ) -> Result<(), CoreError> {
        self.rewrite_current_with_reason(session_id, Some(reason), move |_| async move {
            Ok((entries, ()))
        })
        .await
    }

    /// 在同一追加事务内读取当前状态、准备替换条目并重写，避免快照覆盖并发追加。
    /// `prepare` 只用于本地处理与归档，不应等待模型；返回的附带结果在提交成功后交还。
    pub(crate) async fn rewrite_current<T, F, Fut>(
        &self,
        session_id: &str,
        prepare: F,
    ) -> Result<T, CoreError>
    where
        T: Send + 'static,
        F: FnOnce(SessionState) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(Vec<Entry>, T), CoreError>> + Send,
    {
        self.rewrite_current_with_reason(session_id, None, prepare)
            .await
    }

    pub(crate) async fn rewrite_current_with_reason<T, F, Fut>(
        &self,
        session_id: &str,
        reason: Option<moc_protocol::methods::HistoryResetReason>,
        prepare: F,
    ) -> Result<T, CoreError>
    where
        T: Send + 'static,
        F: FnOnce(SessionState) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(Vec<Entry>, T), CoreError>> + Send,
    {
        let record = self.get(session_id).await?;
        let session_id = session_id.to_owned();
        let commit_hook = self.commit_hook();
        // 与 append 一样，提交开始后不随调用方取消，避免磁盘与内存只更新一边。
        moc_shared::task::spawn_result(async move {
            let mut gate = if matches!(
                reason,
                Some(
                    moc_protocol::HistoryResetReason::Rewind
                        | moc_protocol::HistoryResetReason::Redo
                        | moc_protocol::HistoryResetReason::Reask
                )
            ) {
                Some(record.lease_gate.lock().await)
            } else {
                None
            };
            let _append = record.append_lock.lock().await;
            if !record.active.load(Ordering::Acquire) {
                return Err(CoreError::Session(
                    "SESSION_NOT_FOUND: 会话已卸载或删除".into(),
                ));
            }
            let snapshot = record.state.lock().await.clone();
            let (mut entries, output) = prepare(snapshot).await?;
            if gate.is_some() {
                // 回退、重做或重新提问可以保留接力记录，但不能沿用被截断任务的控制权。
                super::entries::detach_unfinished_boost(&mut entries);
                for entry in &mut entries {
                    if let Entry::Message { turn, .. } = entry
                        && matches!(
                            turn.as_deref(),
                            Some(super::entries::TurnCommit::Turbo { .. })
                        )
                    {
                        *turn = None;
                    }
                }
            }
            let replay_entries = entries.clone();
            let mut state =
                moc_shared::task::spawn_blocking(move || archive::replay(replay_entries))
                    .await
                    .map_err(|error| CoreError::Session(error.to_string()))??;
            if state.session.id != session_id {
                return Err(CoreError::Session(
                    "重写 transcript 的会话 ID 不匹配".into(),
                ));
            }
            // 先验证改写能成功，再撤销旧任务授权；即使刚好在改写中崩溃也不能错误续发。
            if let Some(gate) = gate.as_mut() {
                gate.completed = None;
                gate.current = None;
                if gate.disk.waiting.is_some() {
                    let mut next = gate.disk.clone();
                    next.waiting = None;
                    next.pause(moc_protocol::QueuePause::Unverified);
                    gate.publish(&record, next, None).await?;
                    if let Some(hook) = &commit_hook {
                        let state = record.state.lock().await;
                        hook(
                            &session_id,
                            &state,
                            super::SessionCommitEvent::QueueChanged(gate.snapshot()),
                        );
                    }
                }
            }
            let mut file_slot = record.file.lock().await;
            if file_slot.is_none() {
                *file_slot = Some(
                    SessionFile::create_with_header(&record.paths.transcript, &record.header)
                        .await?,
                );
            }
            file_slot
                .as_ref()
                .expect("此处一定已经打开或创建了文件句柄")
                .rewrite(&entries)
                .await?;
            let mut current = record.state.lock().await;
            // 重试、压缩不重置会话。未写入用户消息的提示序号无法从日志推回。
            if reason.is_none() {
                state.prompt_sequence = state.prompt_sequence.max(current.prompt_sequence);
            }
            current.replace_from_replay(state);
            record.sync_permission(current.permission, false);
            if let Some(hook) = &commit_hook {
                hook(
                    &session_id,
                    &current,
                    super::SessionCommitEvent::Rewritten(reason),
                );
            }
            Ok(output)
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
    }

    /// 已持久化时读回磁盘上的全部原始条目，包括其它进程的追加；未持久化时读取内存日志。
    pub async fn read_entries(&self, session_id: &str) -> Result<Vec<Entry>, CoreError> {
        let record = self.get(session_id).await?;
        if record.file.lock().await.is_none() {
            let state = record.state.lock().await;
            return Ok(state.entries.iter().map(StoredEntry::to_entry).collect());
        }
        self.store.read_entries(&record.paths).await
    }
}
