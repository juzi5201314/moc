//! 子日志先提交候选，父日志按交付键收件，最后才从子日志的待投递索引移除。
use super::result::{prepare_result, recorded_changes};
use crate::{
    CoreError,
    service::CoreInner,
    session::{
        SessionRecord,
        entries::{DeliveryRoute, Entry, EntryPayload, PendingInput, TurnCommit},
    },
};
use moc_llm::Message;
use moc_protocol::{AgentResultMeta, AgentStatus, SessionUpdate};
use std::sync::atomic::Ordering;

/// 工具和正文共用收件窗口。不能跨磁盘等待持有 steering 或 inbox 锁。
pub(crate) async fn candidate(
    inner: &CoreInner,
    id: &str,
    tool: bool,
    final_allowed: bool,
) -> Result<Option<TurnCommit>, CoreError> {
    let record = inner.sessions.get(id).await?;
    let input = {
        let state = record.state.lock().await;
        if !state.session.is_subagent() || state.swarm_member().is_some() {
            return Ok(None);
        }
        state
            .child_turn()
            .map(|(id, ..)| id.to_owned())
            .unwrap_or_else(|| state.last_entry_id.clone())
    };
    let runtime = inner.runtime(id).await;
    let (mut steering, mut inbox) = (
        runtime.steering.lock().await,
        runtime.agent_inbox.lock().await,
    );
    let mut pending = Vec::new();
    pending.extend(steering.messages.iter().map(|m| PendingInput {
        id: m.entry_id.clone(),
        message: m.message.clone(),
        agent: None,
    }));
    pending.extend(inbox.messages.iter().map(|m| PendingInput {
        id: m.id.clone(),
        message: m.message.clone(),
        agent: m.meta.clone(),
    }));
    let mut agents = inner.agents.lock().await;
    let agent = agents
        .items
        .get_mut(id)
        .ok_or_else(|| super::invalid("Missing child turn"))?;
    let yielded = if tool {
        Some(
            agent
                .yielded
                .clone()
                .ok_or_else(|| super::invalid("Missing validated yield"))?,
        )
    } else {
        None
    };
    let route = if pending.is_empty() && final_allowed && !agent.cancel.is_cancelled() {
        steering.accepting = None;
        inbox.accepting = false;
        Some(if agent.awaited {
            DeliveryRoute::Local
        } else {
            DeliveryRoute::Parent
        })
    } else {
        agent.yielded = None;
        None
    };
    Ok(Some(TurnCommit::Candidate {
        input,
        yielded,
        route,
        pending,
    }))
}

/// 在原输入的约束下补齐中间候选仍待答复的消息。已落盘的 ID 在回放时已经移除。
pub(crate) async fn restore_pending(
    inner: &CoreInner,
    record: &SessionRecord,
    id: &str,
) -> Result<(), CoreError> {
    let pending = record.state.lock().await.delivery.unanswered.clone();
    if pending.is_empty() {
        return Ok(());
    }
    let orphans = inner.sessions.orphan_marks(id).await;
    for m in pending {
        if m.agent
            .as_ref()
            .is_some_and(|meta| orphans.contains(&meta.from_id))
        {
            continue;
        }
        inner
            .sessions
            .append_injected(id, m.id, m.message, m.agent)
            .await?;
    }
    Ok(())
}

/// 正常收尾和崩溃修复走相同的封口逻辑。新回合启动前必须已修复上一轮。
pub(crate) async fn seal(
    inner: &CoreInner,
    id: &str,
    record: &SessionRecord,
) -> Result<(), CoreError> {
    let unsealed = {
        let state = record.state.lock().await;
        state
            .delivery
            .outbox
            .iter()
            .filter(|item| !item.sealed)
            .map(|item| {
                let entry = &state.entries[item.index];
                let Some(TurnCommit::Candidate { yielded, .. }) = entry.turn() else {
                    unreachable!()
                };
                (item.candidate.clone(), yielded.clone())
            })
            .collect::<Vec<_>>()
    };
    for (candidate, yielded) in unsealed {
        let payload = if let Some(delivery) = yielded {
            let changes = recorded_changes(record).await;
            EntryPayload::AgentYield {
                candidate: Some(candidate),
                report: delivery.report,
                result: delivery.result,
                changes: changes.lines().skip(1).map(str::to_owned).collect(),
            }
        } else {
            EntryPayload::AgentDelivery {
                candidate,
                acknowledged: false,
            }
        };
        inner.sessions.append_once(id, payload, None, None).await?;
    }
    Ok(())
}

pub(crate) async fn deliver(
    inner: &CoreInner,
    parent: &str,
    record: &SessionRecord,
) -> Result<(), CoreError> {
    let (session, pending) = {
        let state = record.state.lock().await;
        if state.delivery.outbox.is_empty() {
            return Ok(());
        }
        (state.session_info(), state.delivery.outbox.clone())
    };
    if record.retired_actor() || session.parent_session_id.as_deref() != Some(parent) {
        return Err(CoreError::ArchivedActor);
    }
    let id = &session.id;
    let parent_record = inner.sessions.get(parent).await?;
    let _branch = parent_record.delivery_lock.lock().await;
    if parent_record.retired_actor() || inner.sessions.orphan_marks(parent).await.contains(id) {
        return Ok(());
    }
    for item in pending.into_iter().filter(|item| item.sealed) {
        let key = format!("{id}:{}", item.candidate);
        let (mut message, structured, changes) = {
            let state = record.state.lock().await;
            let Some(stored) = state
                .entries
                .get(item.index)
                .filter(|entry| entry.id() == item.candidate)
            else {
                return Err(super::invalid(
                    "Subagent delivery is no longer on this branch",
                ));
            };
            let Some(TurnCommit::Candidate { yielded, .. }) = stored.turn() else {
                unreachable!()
            };
            let message = yielded
                .as_ref()
                .map(|y| Message::assistant_text(&y.report))
                .or_else(|| stored.message_entry().map(|e| e.message.clone()));
            let structured = yielded.as_ref().and_then(|y| y.result.clone());
            let changes = state.entries[item.index + 1..]
                .iter()
                .find_map(|entry| match entry {
                    crate::session::stored::StoredEntry::Other(entry) => match entry.as_ref() {
                        Entry::AgentYield {
                            candidate: Some(candidate),
                            changes,
                            ..
                        } if *candidate == item.candidate => Some(changes),
                        _ => None,
                    },
                    _ => None,
                })
                .map(|lines| super::result::change_summary(lines))
                .unwrap_or_default();
            (message, structured, changes)
        };
        let partner = super::roles::is_sidekick(session.agent_preset.as_deref());
        let (_, suffix) = prepare_result(&mut message, &changes, partner);
        let meta = AgentResultMeta {
            agent_id: id.clone(),
            title: session.title.clone(),
            status: AgentStatus::Completed,
            sidekick_status: structured
                .as_ref()
                .filter(|_| partner)
                .and_then(|r| r.get("status")?.as_str())
                .map(str::to_owned),
        };
        let notice =
            suffix.map(|tail| format!("Subagent \"{}\" ({id}) completed{tail}", meta.title));
        let payload = EntryPayload::AgentResult {
            meta: meta.clone(),
            report: message.as_ref().map(Message::text).unwrap_or_default(),
        };
        let entry = inner
            .sessions
            .append_once(
                parent,
                payload,
                None,
                Some(TurnCommit::Receipt { key, notice }),
            )
            .await?;
        if let Some(Entry::Message {
            id: entry_id,
            at_ms,
            message,
            ..
        }) = entry
        {
            inner.publish_session_update(
                parent,
                None,
                SessionUpdate::AgentResult {
                    entry_id,
                    at_ms,
                    meta,
                    body: message.text(),
                },
            );
        }
        // 父追加锁已经释放，分支互斥仍在，不能让回退跨过尚未确认的收件窗口。
        inner
            .sessions
            .append_once(
                id,
                EntryPayload::AgentDelivery {
                    candidate: item.candidate,
                    acknowledged: true,
                },
                None,
                None,
            )
            .await?;
    }
    Ok(())
}

/// 只由可写父会话触发，不为观察者抢租约，不唤醒任何模型。
pub(crate) async fn recover(inner: &CoreInner, parent: &str) -> Result<(), CoreError> {
    let record = inner.sessions.get(parent).await?;
    record.delivery_pending.store(false, Ordering::Release);
    let result = recover_children(inner, parent, &record).await;
    if result.is_err() {
        record.delivery_pending.store(true, Ordering::Release);
    }
    result
}

async fn recover_children(
    inner: &CoreInner,
    parent: &str,
    root: &SessionRecord,
) -> Result<(), CoreError> {
    let orphans = inner.sessions.orphan_marks(parent).await;
    for summary in inner.sessions.child_summaries(parent).await? {
        let session = summary.info;
        if !summary.pending_delivery
            || summary.retired_actor
            || orphans.contains(&session.id)
            || session.parent_session_id.as_deref() != Some(parent)
        {
            continue;
        }
        let record = inner.sessions.get(&session.id).await?;
        let Ok(_lock) = record.try_prompt_lock() else {
            root.delivery_pending.store(true, Ordering::Release);
            continue;
        };
        if inner
            .runtime(&session.id)
            .await
            .agent_finishing
            .load(Ordering::Acquire)
        {
            root.delivery_pending.store(true, Ordering::Release);
            continue;
        }
        inner
            .sessions
            .ensure_write_lease(&session.id, &record, "moc-core")
            .await?;
        seal(inner, &session.id, &record).await?;
        deliver(inner, parent, &record).await?;
    }
    Ok(())
}
