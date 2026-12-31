use super::RewindTail;
use super::SessionRecord;
use super::SessionTable;
use super::archive;
use super::cache_budget::serialized_bytes;
use super::entries::Entry;
use super::entries::GoalSnapshot;
use super::lock;
use super::projection::page_plans;
use super::projection::project_message;
use super::projection::truncate_text;
use super::state::SessionState;
use super::stored::StoredEntry;
use crate::error::CoreError;
use moc_i18n::t;
use moc_protocol::methods::GrillDecision;
use moc_protocol::methods::PlanInfo;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionLoadPageResult;
use moc_protocol::methods::SessionLoadResult;
use moc_protocol::methods::TodoPhase;
use moc_protocol::methods::TranscriptChildCall;
use moc_protocol::methods::TranscriptEntry;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

mod fusion;
mod preview;
mod result_stat;
mod work;
pub(super) use work::TurnMark;

use moc_protocol::methods::{ChatHistoryPreview, HistoryView, HistoryViewTarget};

const MAX_PAGE_ENTRIES: usize = 128;

/// 锁内 O(1) 冻结的分页引用快照：只克隆 `Arc` 句柄与小元数据，展开、截断与序列化全在锁外执行。
pub(crate) struct FrozenPageRefs {
    pub(crate) session: SessionInfo,
    user_image_count: usize,
    has_fusion: bool,
    anchors: Arc<Vec<(usize, String)>>,
    /// 仅当本实例未持有写租约时探测磁盘锁文件，避免将自身持锁投影为外部只读锁。
    lock_file: Option<PathBuf>,
    pub(crate) transcript: Arc<Vec<Arc<TranscriptEntry>>>,
    turns: Arc<Vec<TurnMark>>,
    transcript_positions: Arc<HashMap<String, usize>>,
    transcript_ids_unique: bool,
    plans: Arc<Vec<PlanInfo>>,
    pub(crate) child_calls: Arc<Vec<TranscriptChildCall>>,
    child_calls_by_parent: Arc<HashMap<String, Vec<usize>>>,
    todos: Vec<TodoPhase>,
    goal: Option<GoalSnapshot>,
    goal_rounds_started: u32,
    goal_armed: bool,
    grill_decisions: Vec<GrillDecision>,
    rewind_tail: Option<Arc<RewindTail>>,
}

impl FrozenPageRefs {
    fn transcript_position(&self, id: &str) -> Option<usize> {
        if !self.transcript_ids_unique {
            return self.transcript.iter().rposition(|entry| entry.id == id);
        }
        let position = self.transcript_positions.get(id).copied()?;
        debug_assert!(position < self.transcript.len());
        debug_assert_eq!(self.transcript[position].id, id);
        Some(position)
    }

    fn child_call_indices(&self, parents: &HashSet<&str>, limit: usize) -> Vec<usize> {
        let mut indices: Vec<_> = parents
            .iter()
            .filter_map(|parent| self.child_calls_by_parent.get(*parent))
            .flat_map(|indices| indices.iter().take(limit).copied())
            .collect();
        indices.sort_unstable();
        indices.truncate(limit);
        debug_assert!(indices.iter().all(|index| *index < self.child_calls.len()));
        indices
    }
}

/// 分页投影选项，供 `session/load_page` 与 `session/attach` 复用。
pub(crate) struct LoadPageOptions {
    pub before_entry_id: Option<String>,
    pub max_entries: u32,
    pub max_message_bytes: Option<u32>,
    pub redo_page: Option<moc_protocol::methods::session::RedoPageParams>,
    pub plan_page: Option<moc_protocol::methods::session::PlanPageParams>,
    pub full_messages: bool,
    pub chat_preview: bool,
}

/// 在已持有 `record.state` 锁时 O(1) 冻结分页所需引用，供锁外展开投影。
pub(crate) fn freeze_page_refs(
    record: &SessionRecord,
    state: &SessionState,
    session_id: &str,
    goal_armed: bool,
) -> FrozenPageRefs {
    let tip = state.entries.last().map(StoredEntry::id);
    let rewind_tail = {
        let stash = record.rewind_stash.lock();
        stash
            .last()
            .filter(|tail| tail.first().is_some_and(|first| first.parent_id() == tip))
            .cloned()
    };
    FrozenPageRefs {
        user_image_count: state.user_images.len(),
        session: state.session_info(),
        has_fusion: state.has_fusion,
        anchors: Arc::clone(&state.fusion_anchors),
        lock_file: record
            .lease
            .lock()
            .is_none()
            .then(|| record.paths.lock_file(session_id)),
        transcript: Arc::clone(&state.transcript),
        turns: Arc::clone(&state.history_turns),
        transcript_positions: Arc::clone(&state.transcript_positions),
        transcript_ids_unique: state.transcript_ids_unique,
        plans: Arc::clone(&state.plans),
        child_calls: Arc::clone(&state.child_calls),
        child_calls_by_parent: Arc::clone(&state.child_calls_by_parent),
        todos: state.todos.clone(),
        goal: state.goal.clone(),
        goal_rounds_started: state.goal_rounds_started,
        goal_armed,
        grill_decisions: state.grill_decisions.clone(),
        rewind_tail,
    }
}

/// 在锁外把冻结引用投影为可序列化的 `SessionLoadPageResult`。
pub(crate) fn build_load_page_result(
    frozen: FrozenPageRefs,
    options: LoadPageOptions,
) -> Result<SessionLoadPageResult, CoreError> {
    const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
    const DEFAULT_MESSAGE_BYTES: usize = 64 * 1024;
    const DEFAULT_MESSAGE_BYTES_U32: u32 = 64 * 1024;
    const MAX_MESSAGE_BYTES: usize = 256 * 1024;

    let redo_page = options.redo_page.as_ref();
    let plan_page = options.plan_page.as_ref();
    let full_messages = options.full_messages;

    let end = match options.before_entry_id.as_deref() {
        Some(id) => frozen.transcript_position(id).ok_or_else(|| {
            CoreError::Session(t!("core.err.transcript_msg_missing", id = id).into_owned())
        })?,
        None => frozen.transcript.len(),
    };
    let limit = usize::try_from(options.max_entries)
        .unwrap_or(MAX_PAGE_ENTRIES)
        .clamp(usize::from(plan_page.is_none()), MAX_PAGE_ENTRIES);
    let mut cursor = end;
    let budget = usize::try_from(
        options
            .max_message_bytes
            .unwrap_or(DEFAULT_MESSAGE_BYTES_U32),
    )
    .unwrap_or(DEFAULT_MESSAGE_BYTES)
    .clamp(1024, MAX_MESSAGE_BYTES);
    let mut entries = Vec::new();
    let mut content_truncated = false;
    // 预算计入 JSON 转义和条目元数据；单个超大旧条目保持完整附加信息。
    let mut full_children = Vec::new();
    let mut chat = options.chat_preview.then(ChatHistoryPreview::default);
    let header_bytes = if full_messages { 4usize } else { 2usize };
    let mut page_bytes = header_bytes;
    let history_budget = if redo_page.is_some_and(|page| page.max_entries > 0) {
        if options.chat_preview {
            preview::PAGE_BYTES / 2
        } else {
            MAX_PAGE_BYTES / 2
        }
    } else {
        if options.chat_preview {
            preview::PAGE_BYTES
        } else {
            MAX_PAGE_BYTES
        }
    };
    let mut partial_user = None;
    if let Some(chat) = &mut chat {
        // 只让最近几轮参与实时更新；更早的完整轮次由窗口直接定位。
        let initial = options.before_entry_id.is_none();
        let start = if !frozen.transcript_ids_unique {
            0
        } else if initial {
            frozen
                .turns
                .iter()
                .rev()
                .nth(3)
                .map_or(0, |mark| mark.start)
        } else {
            // 半轮续读只填到该轮开头。更早的轮次已经可以从历史窗口独立读取。
            match frozen.turns.binary_search_by_key(&end, |mark| mark.start) {
                Err(i) if i > 0 => frozen.turns[i - 1].start,
                _ => 0,
            }
        };
        let remaining;
        (entries, cursor, remaining) = preview::chat_page(
            &frozen,
            start,
            end,
            limit,
            history_budget - page_bytes,
            chat,
        );
        page_bytes = history_budget - remaining;
        if cursor > 0 && frozen.transcript_ids_unique {
            let count = frozen.turns.partition_point(|mark| mark.start < cursor);
            if let Some(mark) = frozen.turns.get(count)
                && mark.start < end
            {
                // 字节或条数预算落在半轮时，只保留后方完整轮次。剩下的整轮交给随机访问窗口。
                if mark.start != cursor {
                    *chat = ChatHistoryPreview::default();
                    let remaining;
                    (entries, cursor, remaining) = preview::chat_page(
                        &frozen,
                        mark.start,
                        end,
                        limit,
                        history_budget - header_bytes,
                        chat,
                    );
                    page_bytes = history_budget - remaining;
                }
                chat.earlier_turns = count.try_into().expect("轮次可编码为游标");
                chat.earlier_outline = work::earlier_outline(&frozen, count);
            } else if initial && !entries.is_empty() {
                // 末轮本身超出首屏预算。提问单独投影，不改变正文游标或割裂工具调用与结果。
                let start = frozen.turns[count - 1].start;
                if frozen.transcript[start].is_user_bubble() {
                    let mut user = (*frozen.transcript[start]).clone();
                    let projection = preview::project_entry(&mut user);
                    if !projection.deferred.is_empty() {
                        chat.deferred_entries
                            .insert(user.id.clone(), projection.deferred);
                    }
                    partial_user = Some(Box::new(user));
                    chat.earlier_turns = (count - 1).try_into().expect("轮次可编码为游标");
                    chat.earlier_outline = work::earlier_outline(&frozen, count - 1);
                }
            }
        }
        if initial && cursor > 0 && !entries.is_empty() {
            chat.earlier_changes = work::earlier_changes(&frozen, cursor);
        }
    } else {
        entries.reserve(end.min(limit));
    }
    while chat.is_none() && cursor > 0 && entries.len() < limit {
        let remaining = history_budget.saturating_sub(page_bytes);
        if remaining == 0 {
            break;
        }
        let index = cursor - 1;
        let entry = &frozen.transcript[index];
        let entry_budget = budget.min(remaining);
        let mut projected = (**entry).clone();
        let truncated = if full_messages {
            false
        } else {
            let (message, mut truncated) = project_message(&entry.message, entry_budget);
            projected.message = message;
            if let Some(display) = projected
                .tool
                .as_mut()
                .and_then(|tool| tool.display.as_mut())
            {
                let (preview, cropped) = truncate_text(display, entry_budget);
                *display = preview;
                truncated |= cropped;
            }
            truncated
        };
        fusion::bind_result(&mut projected);
        let mut size = serialized_bytes(&projected).saturating_add(1);
        let children = if full_messages {
            let ids = entry.message.content.tool_call_ids().collect();
            frozen.child_call_indices(&ids, usize::MAX)
        } else {
            Vec::new()
        };
        for &index in &children {
            size = size
                .saturating_add(serialized_bytes(&frozen.child_calls[index]))
                .saturating_add(1);
        }
        if !entries.is_empty() && size > remaining {
            break;
        }
        content_truncated |= truncated;
        cursor = index;
        page_bytes = page_bytes.saturating_add(size);
        full_children.extend(children);
        entries.push(projected);
    }
    if chat.is_none() {
        entries.reverse();
    }
    let child_calls = if options.chat_preview {
        Vec::new()
    } else if full_messages {
        // 一个旧日志可重复引用父调用 ID；输出仍按子调用原顺序去重。
        full_children.sort_unstable();
        full_children.dedup();
        full_children
            .into_iter()
            .map(|index| frozen.child_calls[index].clone())
            .collect()
    } else {
        let ids: HashSet<&str> = entries
            .iter()
            .flat_map(|entry| entry.message.content.tool_call_ids())
            .collect();
        let child_budget = budget.min(8 * 1024);
        frozen
            .child_call_indices(&ids, 64)
            .into_iter()
            .map(|index| &frozen.child_calls[index])
            .map(|call| TranscriptChildCall {
                id: truncate_text(&call.id, child_budget).0,
                parent_tool_call_id: truncate_text(&call.parent_tool_call_id, child_budget).0,
                name: truncate_text(&call.name, child_budget).0,
                arguments: truncate_text(&call.arguments, child_budget).0,
                result: truncate_text(&call.result, child_budget).0,
                status: call.status,
                duration_ms: call.duration_ms,
                diff: call.diff.clone(),
                display: call
                    .display
                    .as_ref()
                    .map(|display| truncate_text(display, child_budget).0),
            })
            .collect()
    };
    let has_more = cursor > 0;
    let mut redo_has_more = false;
    let mut redo_tip_entry_id = None;
    let redo_entries = match frozen.rewind_tail.as_deref() {
        None => Vec::new(),
        Some(tail) => match redo_page {
            None => tail.iter().filter_map(Entry::transcript_entry).collect(),
            Some(page) => {
                redo_tip_entry_id = tail.message_tip.clone();
                let end = match &page.before_entry_id {
                    Some(id) => tail.position(id).ok_or_else(|| {
                        CoreError::Session(
                            t!("core.err.rollforward_msg_missing", id = id).into_owned(),
                        )
                    })?,
                    None => tail.len(),
                };
                let mut candidates = tail[..end]
                    .iter()
                    .rev()
                    .filter(|entry| matches!(entry, Entry::Message { .. }))
                    .peekable();
                let limit = (page.max_entries as usize).min(MAX_PAGE_ENTRIES);
                let mut entries = Vec::with_capacity(limit);
                let mut redo_bytes = 2usize;
                let redo_budget = MAX_PAGE_BYTES
                    .saturating_sub(page_bytes)
                    .max(MAX_PAGE_BYTES / 2);
                while entries.len() < limit && redo_bytes < redo_budget {
                    let Some(entry) = candidates.peek() else {
                        break;
                    };
                    let bytes = serialized_bytes(*entry);
                    if !entries.is_empty() && bytes > redo_budget.saturating_sub(redo_bytes) {
                        break;
                    }
                    // 单条超预算独占候选页，保持既有的完整详情；协议原帧上限仍适用。
                    let entry = candidates.next().expect("已确认候选存在");
                    redo_bytes = redo_bytes.saturating_add(bytes).saturating_add(1);
                    entries.push(entry.transcript_entry().expect("已筛选消息条目"));
                }
                redo_has_more = candidates.peek().is_some();
                entries.reverse();
                entries
            }
        },
    };
    let (plans, plans_before) = match plan_page {
        None => (frozen.plans.as_ref().clone(), None),
        Some(page) => page_plans(&frozen.plans, page)?,
    };
    let mut session = frozen.session;
    session.lock = frozen.lock_file.and_then(lock::read);
    Ok(SessionLoadPageResult {
        session,
        user_image_count: frozen.user_image_count,
        entries,
        partial_user,
        has_more,
        todos: frozen.todos,
        plans,
        plans_before,
        child_calls,
        chat,
        content_truncated,
        redo_entries,
        redo_has_more,
        redo_tip_entry_id,
        goal: crate::goal::view(
            frozen.goal.as_ref(),
            frozen.goal_rounds_started,
            frozen.goal_armed,
        ),
        grill_decisions: frozen.grill_decisions,
    })
}

impl SessionTable {
    /// 批量读取多条子会话最近 128 条展示记录中的末条助手回复：已驻留内存的直接读取，未加载的并行批量扫描。
    pub(crate) async fn last_agent_messages(
        &self,
        session_ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        let mut results = std::collections::HashMap::with_capacity(session_ids.len());
        let mut loaded_records = Vec::new();
        let mut cold_ids = Vec::new();
        {
            let records = self.records.read();
            for id in session_ids {
                if let Some(record) = records.get(id) {
                    loaded_records.push((id.clone(), Arc::clone(record)));
                } else {
                    cold_ids.push(id.clone());
                }
            }
        }
        for (id, record) in loaded_records {
            let entry = record
                .state
                .lock()
                .await
                .transcript
                .iter()
                .rev()
                .take(super::store::AGENT_MESSAGE_WINDOW)
                .find(|entry| entry.message.role == moc_llm::Role::Assistant)
                .cloned();
            if let Some(entry) = entry {
                results.insert(id, entry.message.text());
            }
        }
        if !cold_ids.is_empty() {
            results.extend(self.store.last_agent_messages(&cold_ids).await);
        }
        results
    }

    /// 加载可展示的消息；不进入 transcript 的 entry 只更新会话状态，不出现在列表里。
    pub async fn load(
        &self,
        session_id: &str,
        max_entries: Option<u32>,
    ) -> Result<SessionLoadResult, CoreError> {
        self.load_projected(session_id, max_entries, false).await
    }

    pub(crate) async fn load_projected(
        &self,
        session_id: &str,
        max_entries: Option<u32>,
        omit_auxiliary: bool,
    ) -> Result<SessionLoadResult, CoreError> {
        let record = self.get(session_id).await?;
        let mut state = record.state.lock().await;
        let count = state.transcript.len();
        let start = max_entries
            .and_then(|limit| usize::try_from(limit).ok())
            .map_or(0, |limit| count.saturating_sub(limit));
        let entries = state.transcript[start..]
            .iter()
            .map(|entry| (**entry).clone())
            .collect();
        let cool_end = archive::cold_end(&state);
        for index in start..cool_end {
            state.cool_content(index);
        }
        let mut session = state.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(SessionLoadResult {
            session,
            user_image_count: state.user_images.len(),
            entries,
            truncated: start > 0,
            todos: if omit_auxiliary {
                Vec::new()
            } else {
                state.todos.clone()
            },
            plans: if omit_auxiliary {
                Vec::new()
            } else {
                state.plans.as_ref().clone()
            },
            child_calls: if omit_auxiliary || max_entries == Some(0) {
                Vec::new()
            } else {
                state.child_calls.as_ref().clone()
            },
            goal: if omit_auxiliary {
                None
            } else {
                crate::goal::view(state.goal.as_ref(), state.goal_rounds_started, false)
            },
            grill_decisions: if omit_auxiliary {
                Vec::new()
            } else {
                state.grill_decisions.clone()
            },
        })
    }

    /// 读取大小受限的展示页：超出单条预算的正文、思维链和工具结果不会被完整复制。
    pub async fn load_page(
        &self,
        session_id: &str,
        before_entry_id: Option<&str>,
        max_entries: u32,
        max_message_bytes: Option<u32>,
    ) -> Result<SessionLoadPageResult, CoreError> {
        self.load_pages(
            session_id,
            before_entry_id,
            max_entries,
            max_message_bytes,
            None,
            None,
            false,
        )
        .await
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "对应同一分页请求的正交投影参数，调用方保持旧借用接口"
    )]
    pub(crate) async fn load_pages(
        &self,
        session_id: &str,
        before_entry_id: Option<&str>,
        max_entries: u32,
        max_message_bytes: Option<u32>,
        redo_page: Option<&moc_protocol::methods::session::RedoPageParams>,
        plan_page: Option<&moc_protocol::methods::session::PlanPageParams>,
        full_messages: bool,
    ) -> Result<SessionLoadPageResult, CoreError> {
        let options = LoadPageOptions {
            before_entry_id: before_entry_id.map(str::to_owned),
            max_entries,
            max_message_bytes,
            redo_page: redo_page.cloned(),
            plan_page: plan_page.cloned(),
            full_messages,
            chat_preview: false,
        };
        self.load_pages_with_options(session_id, options).await
    }

    pub(crate) async fn load_pages_with_options(
        &self,
        session_id: &str,
        options: LoadPageOptions,
    ) -> Result<SessionLoadPageResult, CoreError> {
        self.load_page_for(session_id, options, false).await
    }

    pub(crate) async fn load_page_for(
        &self,
        session_id: &str,
        options: LoadPageOptions,
        unified: bool,
    ) -> Result<SessionLoadPageResult, CoreError> {
        let record = self.get(session_id).await?;
        let frozen = {
            let state = record.state.lock().await;
            freeze_page_refs(&record, &state, session_id, false)
        };
        let frozen = if unified {
            frozen.display(self, None).await?
        } else {
            frozen
        };
        moc_shared::task::spawn_blocking(move || build_load_page_result(frozen, options))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))?
    }

    #[cfg(test)]
    pub(crate) async fn history_view(
        &self,
        session_id: &str,
        target: HistoryViewTarget,
    ) -> Result<HistoryView, CoreError> {
        self.history_view_for(session_id, target, false).await
    }

    pub(crate) async fn history_view_for(
        &self,
        session_id: &str,
        target: HistoryViewTarget,
        unified: bool,
    ) -> Result<HistoryView, CoreError> {
        let record = self.get(session_id).await?;
        let frozen = {
            let state = record.state.lock().await;
            freeze_page_refs(&record, &state, session_id, false)
        };
        let frozen = if unified {
            frozen.display(self, None).await?
        } else {
            frozen
        };
        moc_shared::task::spawn_blocking(move || preview::view(&frozen, target))
            .await
            .map_err(|error| CoreError::Session(error.to_string()))?
    }
    pub(crate) fn freeze_page_refs(
        record: &SessionRecord,
        state: &SessionState,
        session_id: &str,
        goal_armed: bool,
    ) -> FrozenPageRefs {
        freeze_page_refs(record, state, session_id, goal_armed)
    }
}
