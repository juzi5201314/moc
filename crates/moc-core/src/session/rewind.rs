use super::SessionTable;
use super::TranscriptEntryId;
use super::entries;
use super::persist_orphans;
use super::stored::StoredEntry;
use crate::error::CoreError;
use moc_i18n::t;
use moc_llm::Role;
use moc_llm::ToolCall;
use moc_protocol::methods::SessionLoadResult;
use moc_protocol::methods::TranscriptEntry;
use std::collections::BTreeSet;

impl SessionTable {
    /// 预校验前滚链与目标条目，返回 `(post_redo_has_fusion, post_redo_referenced_agents)`。
    pub(crate) async fn preview_redo_refs(
        &self,
        session_id: &str,
        entry_id: &TranscriptEntryId,
    ) -> Result<(bool, BTreeSet<String>), CoreError> {
        let record = self.get(session_id).await?;
        let state = record.state.lock().await;
        let tip = state.entries.last().map(StoredEntry::id);
        let stash = record.rewind_stash.lock();
        let chained = stash
            .last()
            .and_then(|tail| tail.first())
            .is_some_and(|first| first.parent_id() == tip);
        if !chained {
            return Err(CoreError::Session(t!("core.err.redo_empty").into_owned()));
        }
        let tail = stash.last().expect("栈顶已校验非空");
        let Some(pos) = tail.position(entry_id.as_str()) else {
            return Err(CoreError::Session(
                t!("core.err.redo_target_missing", id = entry_id.as_str()).into_owned(),
            ));
        };
        let mut restored = state.log_entries();
        restored.extend_from_slice(&tail[..=pos]);
        let has_fusion = state.has_fusion
            || tail[..=pos].iter().any(|entry| {
                matches!(
                    entry,
                    entries::Entry::ModelChange { model, .. }
                        if crate::config::model::is_fusion_selector(model)
                )
            });
        Ok((has_fusion, entries::referenced_agent_ids(&restored)))
    }

    /// 在改写 Lead 日志之前，先停住仍在运行的关联搭档、取得提示锁并确认写租约。
    pub(crate) async fn lock_fusion_sidekicks(
        &self,
        inner: &crate::service::CoreInner,
        lead: &super::SessionRecord,
        frontend: &str,
    ) -> Result<Vec<(String, tokio::sync::OwnedMutexGuard<()>)>, CoreError> {
        self.lock_fusion_sidekicks_for(inner, lead, frontend, None, false)
            .await
    }

    /// `post_redo_refs` 非空时（`redo`）：即使当前尚未进入 Fusion 或搭档当前处于孤儿表，
    /// 只要前滚后会被重新引用，也一并加锁以便回滚/前滚同步。
    pub(crate) async fn lock_fusion_sidekicks_for(
        &self,
        inner: &crate::service::CoreInner,
        lead: &super::SessionRecord,
        frontend: &str,
        post_redo_refs: Option<&BTreeSet<String>>,
        force_fusion: bool,
    ) -> Result<Vec<(String, tokio::sync::OwnedMutexGuard<()>)>, CoreError> {
        let lead_id = {
            let state = lead.state.lock().await;
            if (!force_fusion && !state.has_fusion) || state.session.is_subagent() {
                return Ok(Vec::new());
            }
            state.session.id.clone()
        };
        let orphans = self.orphan_marks(&lead_id).await;
        let mut locks = Vec::new();
        for child in self.peer_summaries(&lead_id).await? {
            let id = child.info.id;
            if child.info.parent_session_id.as_ref() != Some(&lead_id)
                || !crate::agents::roles::is_sidekick(child.info.agent_preset.as_deref())
            {
                continue;
            }
            let retained_after_op = match post_redo_refs {
                Some(refs) => refs.contains(&id),
                None => !orphans.contains(&id),
            };
            if !retained_after_op {
                continue;
            }
            let record = self.get(&id).await?;
            let might_sync = !record.rewind_stash.lock().is_empty()
                || !record.state.lock().await.fusion_anchors.is_empty();
            if !might_sync {
                continue;
            }
            let lock = match record.try_prompt_lock() {
                Ok(lock) => lock,
                Err(_) => {
                    // 后台搭档可能因 Lead 早退（MaxTurns/compacted/LoopDetected）仍在运行；
                    // 先停止并等其收尾，若仍拿不到锁则在修改 Lead 之前失败返回。
                    let _ = crate::agents::stop(inner, lead_id.clone(), id.clone(), None).await;
                    inner.runtime(&id).await.wait_agent_finish().await;
                    record.try_prompt_lock()?
                }
            };
            self.ensure_write_lease(&id, &record, frontend).await?;
            locks.push((id, lock));
        }
        Ok(locks)
    }

    /// 同一个搭档可执行多轮交接。主会话保留了搭档 ID 时，仍需按消息锚点同步
    /// 搭档的上下文、工具结果和用量。整个搭档被撤回时保留原有的孤儿标记。
    pub(crate) async fn sync_fusion_history_locked(
        &self,
        lead: &super::SessionRecord,
        locks: Vec<(String, tokio::sync::OwnedMutexGuard<()>)>,
    ) -> Result<Vec<String>, CoreError> {
        let state = {
            let state = lead.state.lock().await;
            if !state.has_fusion || state.session.is_subagent() {
                return Ok(Vec::new());
            }
            state.clone()
        };
        // Lead 改写后须重新读取孤儿标记，避免把刚被回退孤立的搭档误截成空会话头。
        let orphans = self.orphan_marks(&state.session.id).await;
        let mut changed = Vec::new();
        for (id, _lock) in locks {
            if orphans.contains(&id) {
                continue;
            }
            let record = self.get(&id).await?;
            let _delivery = record.delivery_lock.lock().await;
            let has_tail = !record.rewind_stash.lock().is_empty();
            let needs_sync = has_tail
                || record
                    .state
                    .lock()
                    .await
                    .fusion_anchors
                    .iter()
                    .any(|(_, anchor)| state.transcript_position(anchor).is_none());
            if !needs_sync {
                continue;
            }
            let mut entries = record.state.lock().await.log_entries();
            let cut = |entry: &entries::Entry| {
                matches!(entry,
                    entries::Entry::FusionAnchor { lead_entry_id, .. } if state.transcript_position(lead_entry_id).is_none()
                )
            };
            let (tail, reason) = if let Some(index) = entries.iter().position(cut) {
                (
                    entries.split_off(index),
                    moc_protocol::methods::HistoryResetReason::Rewind,
                )
            } else {
                let Some(tail) = record.rewind_stash.lock().last().cloned() else {
                    continue;
                };
                let end = tail.iter().position(cut).unwrap_or(tail.len());
                if end == 0 || tail[0].parent_id() != entries.last().map(entries::Entry::id) {
                    continue;
                }
                entries.extend_from_slice(&tail[..end]);
                (
                    tail[end..].to_vec(),
                    moc_protocol::methods::HistoryResetReason::Redo,
                )
            };
            let retained = entries::referenced_agent_ids(&entries);
            let mut marks = record.orphaned_agents.lock().clone();
            marks.extend(entries::referenced_agent_ids(&tail));
            marks.retain(|key| !retained.contains(key));
            self.rewrite_with_reason(&id, entries, reason).await?;
            {
                let mut stash = record.rewind_stash.lock();
                if reason == moc_protocol::methods::HistoryResetReason::Redo {
                    stash.pop();
                }
                if !tail.is_empty() {
                    stash.push(std::sync::Arc::new(tail.into()));
                }
            }
            if *record.orphaned_agents.lock() != marks {
                persist_orphans(&record.paths, &marks).await?;
                *record.orphaned_agents.lock() = marks;
            }
            changed.push(id);
        }
        Ok(changed)
    }

    /// 原地回退：把会话历史截回目标消息，不产生新会话。
    ///
    /// 用户消息作为待重新编辑的内容不保留（回到输入框）；助手的工具调用连同紧随其后的
    /// 工具结果一起保留，不留下不完整的工具历史。截掉的尾部压入
    /// [`SessionRecord::rewind_stash`]，供 [`Self::redo`] 前滚。
    pub async fn rewind(
        &self,
        session_id: &str,
        entry_id: &TranscriptEntryId,
    ) -> Result<SessionLoadResult, CoreError> {
        self.rewind_with_limit(session_id, entry_id, None, false)
            .await
    }

    pub(crate) async fn rewind_with_limit(
        &self,
        session_id: &str,
        entry_id: &TranscriptEntryId,
        max_entries: Option<u32>,
        omit_auxiliary: bool,
    ) -> Result<SessionLoadResult, CoreError> {
        let record = self.get(session_id).await?;
        let _delivery = record.delivery_lock.lock().await;
        let (kept, tail) = {
            let state = record.state.lock().await;
            let Some(target) = state
                .entries
                .iter()
                .position(|entry| entry.id() == entry_id.as_str())
            else {
                return Err(CoreError::Session(
                    t!("core.err.rewind_msg_missing", id = entry_id.as_str()).into_owned(),
                ));
            };
            let Some(TranscriptEntry {
                message,
                bash,
                agent,
                goal_round,
                ..
            }) = state.entries[target].message_entry()
            else {
                return Err(CoreError::Session(
                    t!("core.err.rewind_not_message").into_owned(),
                ));
            };
            let mut end = if message.role == Role::User
                && bash.is_none()
                && agent.is_none()
                && goal_round.is_none()
            {
                target
            } else {
                target + 1
            };
            if message.role == Role::Assistant {
                let mut call_ids: Vec<&str> = message.content.tool_call_ids().collect();
                while !call_ids.is_empty() && end < state.entries.len() {
                    if let Some(TranscriptEntry { message: next, .. }) =
                        state.entries[end].message_entry()
                    {
                        if next.role != Role::Tool
                            || !next
                                .content
                                .tool_result_ids()
                                .all(|result_id| call_ids.contains(&result_id))
                        {
                            break;
                        }
                        for result_id in next.content.tool_result_ids() {
                            call_ids.retain(|id| *id != result_id);
                        }
                    }
                    end += 1;
                }
            }
            (
                state.entries[..end]
                    .iter()
                    .map(StoredEntry::to_entry)
                    .collect::<Vec<_>>(),
                state.entries[end..]
                    .iter()
                    .map(StoredEntry::to_entry)
                    .collect::<Vec<_>>(),
            )
        };
        // 尾部引用过、前缀不引用的子代理被孤立：标记后不再进名册，运行中的由
        // service 层停杀；redo 接回引用时摘除标记。RPC spawn 的子代理从不进
        // transcript，两侧都没有引用，天然不受标记影响。标记在截断写入之后
        // 写入，保证「先截断、后标记」的事实顺序。
        let new_orphans: BTreeSet<String> = if tail.is_empty() {
            BTreeSet::new()
        } else {
            let kept_refs = entries::referenced_agent_ids(&kept);
            entries::referenced_agent_ids(&tail)
                .difference(&kept_refs)
                .cloned()
                .collect()
        };
        self.confirm_removed_receipts(session_id, &tail).await?;
        self.rewrite_with_reason(
            session_id,
            kept,
            moc_protocol::methods::HistoryResetReason::Rewind,
        )
        .await?;
        if !tail.is_empty() {
            record
                .rewind_stash
                .lock()
                .push(std::sync::Arc::new(tail.into()));
        }
        if !new_orphans.is_empty() {
            let ids = {
                let mut marks = record.orphaned_agents.lock();
                marks.extend(new_orphans);
                marks.clone()
            };
            persist_orphans(&record.paths, &ids).await?;
        }
        self.load_projected(session_id, max_entries, omit_auxiliary)
            .await
    }

    /// 向前滚：把最近一次回退截掉的尾部接回，到 `entry_id` 为止（含）。
    ///
    /// 只校验栈顶能否接上当前 tip：接不上说明回退后写入了新历史，整条废弃时间线作废。
    /// 目标之后的剩余尾部重新压栈，可以分次前滚。
    pub async fn redo(
        &self,
        session_id: &str,
        entry_id: &TranscriptEntryId,
    ) -> Result<SessionLoadResult, CoreError> {
        self.redo_with_limit(session_id, entry_id, None, false)
            .await
    }

    pub(crate) async fn redo_with_limit(
        &self,
        session_id: &str,
        entry_id: &TranscriptEntryId,
        max_entries: Option<u32>,
        omit_auxiliary: bool,
    ) -> Result<SessionLoadResult, CoreError> {
        let record = self.get(session_id).await?;
        let _delivery = record.delivery_lock.lock().await;
        let entries = {
            let state = record.state.lock().await;
            let tip = state.entries.last().map(StoredEntry::id);
            let mut stash = record.rewind_stash.lock();
            let chained = stash
                .last()
                .and_then(|tail| tail.first())
                .is_some_and(|first| first.parent_id() == tip);
            if !chained {
                stash.clear();
                return Err(CoreError::Session(t!("core.err.redo_empty").into_owned()));
            }
            let tail = stash.last().expect("栈顶已校验非空");
            let Some(pos) = tail.position(entry_id.as_str()) else {
                return Err(CoreError::Session(
                    t!("core.err.redo_target_missing", id = entry_id.as_str()).into_owned(),
                ));
            };
            let mut restored = state.log_entries();
            restored.extend_from_slice(&tail[..=pos]);
            let remainder = tail[pos + 1..].to_vec();
            if remainder.is_empty() {
                stash.pop();
            } else {
                *stash.last_mut().expect("栈顶已校验非空") = std::sync::Arc::new(remainder.into());
            }
            restored
        };
        self.rewrite_with_reason(
            session_id,
            entries.clone(),
            moc_protocol::methods::HistoryResetReason::Redo,
        )
        .await?;
        // 接回来的条目重新引用了子代理，摘掉对应孤儿标记；剩余仍被截断的继续标记。
        let ids = {
            let refs = entries::referenced_agent_ids(&entries);
            let mut marks = record.orphaned_agents.lock();
            if marks.iter().any(|id| refs.contains(id)) {
                marks.retain(|id| !refs.contains(id));
                Some(marks.clone())
            } else {
                None
            }
        };
        if let Some(ids) = ids {
            persist_orphans(&record.paths, &ids).await?;
        }
        self.load_projected(session_id, max_entries, omit_auxiliary)
            .await
    }

    /// 重新作答前置：把 `tool_call_id` 标识的 `ask` 调用截回未回答状态。
    ///
    /// 含该调用的 assistant 消息原样保留；该调用的结果条目及其后全部丢弃——
    /// 不压回退栈：新结果紧接着落库，旧尾部本来就没有可接的位置。同一
    /// assistant 消息里排在该调用之后、结果随尾部被砍的兄弟调用回到「未
    /// 回答」状态，由下一次提示的 pending 修补自动补齐标记。截断引用的子代理
    /// 按与 [`Self::rewind`] 相同的规则标孤儿。返回待重放的调用。
    pub(crate) async fn validate_reask_target(
        &self,
        session_id: &str,
        tool_call_id: &str,
    ) -> Result<(), CoreError> {
        let record = self.get(session_id).await?;
        let state = record.state.lock().await;
        Self::find_reask_target(&state, tool_call_id).map(|_| ())
    }

    fn find_reask_target(
        state: &super::state::SessionState,
        tool_call_id: &str,
    ) -> Result<(ToolCall, usize), CoreError> {
        let pos_call = state
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.message_entry(),
                    Some(TranscriptEntry { message, .. })
                        if message.role == Role::Assistant
                            && message
                                .content
                                .tool_call_ids()
                                .any(|id| id == tool_call_id)
                )
            })
            .ok_or_else(|| {
                CoreError::Session(t!("core.err.rewind_tool_call", id = tool_call_id).into_owned())
            })?;
        let Some(TranscriptEntry { message, .. }) = state.entries[pos_call].message_entry() else {
            unreachable!("position 已锁定 assistant 消息");
        };
        let call = message
            .content
            .with_parts(|parts| {
                parts.iter().find_map(|part| match part {
                    moc_llm::ContentPart::ToolCall(call) if call.id == tool_call_id => {
                        Some(call.clone())
                    }
                    _ => None,
                })
            })
            .expect("position 已锁定调用");
        if call.name != "ask" {
            return Err(CoreError::Session(
                t!("core.err.reask_not_ask", id = call.id, name = call.name).into_owned(),
            ));
        }
        let Some(offset) = state.entries[pos_call + 1..].iter().position(|entry| {
            matches!(
                entry.message_entry(),
                Some(TranscriptEntry { message, .. })
                    if message.role == Role::Tool
                        && message
                            .content
                            .tool_result_ids()
                            .any(|id| id == tool_call_id)
            )
        }) else {
            return Err(CoreError::Session(
                t!("core.err.reask_no_result").into_owned(),
            ));
        };
        Ok((call, pos_call + 1 + offset))
    }

    /// 持有父分支锁但不持有父追加锁。不能让截断后尚未确认的旧报告重新投递。
    async fn confirm_removed_receipts(
        &self,
        parent: &str,
        removed: &[entries::Entry],
    ) -> Result<(), CoreError> {
        for entry in removed {
            let entries::Entry::Message {
                agent_result: Some(meta),
                turn: Some(turn),
                ..
            } = entry
            else {
                continue;
            };
            let entries::TurnCommit::Receipt { key, .. } = turn.as_ref() else {
                continue;
            };
            let Some((child, candidate)) = key.split_once(':') else {
                continue;
            };
            if child != meta.agent_id {
                continue;
            }
            let record = self.get(child).await?;
            if record.parent_id() != Some(parent) {
                continue;
            }
            if record
                .state
                .lock()
                .await
                .delivery
                .outbox
                .iter()
                .any(|item| item.candidate == candidate)
            {
                self.ensure_write_lease(child, &record, "moc-core").await?;
                self.append_once(
                    child,
                    entries::EntryPayload::AgentDelivery {
                        candidate: candidate.to_owned(),
                        acknowledged: true,
                    },
                    None,
                    None,
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn prepare_reask(
        &self,
        session_id: &str,
        tool_call_id: &str,
    ) -> Result<ToolCall, CoreError> {
        let record = self.get(session_id).await?;
        let _delivery = record.delivery_lock.lock().await;
        let (call, kept, tail) = {
            let state = record.state.lock().await;
            let (call, end) = Self::find_reask_target(&state, tool_call_id)?;
            (
                call,
                state.entries[..end]
                    .iter()
                    .map(StoredEntry::to_entry)
                    .collect::<Vec<_>>(),
                state.entries[end..]
                    .iter()
                    .map(StoredEntry::to_entry)
                    .collect::<Vec<_>>(),
            )
        };
        // 孤儿标记规则与 rewind 相同（见 rewind 注释）。
        let new_orphans: BTreeSet<String> = if tail.is_empty() {
            BTreeSet::new()
        } else {
            let kept_refs = entries::referenced_agent_ids(&kept);
            entries::referenced_agent_ids(&tail)
                .difference(&kept_refs)
                .cloned()
                .collect()
        };
        self.confirm_removed_receipts(session_id, &tail).await?;
        self.rewrite_with_reason(
            session_id,
            kept,
            moc_protocol::methods::HistoryResetReason::Reask,
        )
        .await?;
        if !new_orphans.is_empty() {
            let ids = {
                let mut marks = record.orphaned_agents.lock();
                marks.extend(new_orphans);
                marks.clone()
            };
            persist_orphans(&record.paths, &ids).await?;
        }
        Ok(call)
    }
}
