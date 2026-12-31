use super::AgentEntry;
use super::Peers;
use super::ROSTER_LIMIT;
use super::SubagentPrompt;
use super::info_from_session;
use super::invalid;
use super::live;
use super::roles;
use crate::error::CoreError;
use crate::service::CoreInner;
use moc_protocol::methods::AgentInfo;
use moc_protocol::methods::AgentListResult;
use moc_protocol::methods::AgentStatus;
use moc_protocol::methods::AgentStopResult;
use std::path::Path;

pub(super) async fn current_info(
    inner: &CoreInner,
    agent_id: &str,
) -> Result<AgentInfo, CoreError> {
    inner
        .agents
        .lock()
        .await
        .items
        .get(agent_id)
        .map(|runtime| runtime.info.clone())
        .ok_or_else(|| CoreError::Session(format!("SESSION_NOT_FOUND: {agent_id}")))
}

/// 无运行条目时，从已持久化的终态、挂起原因与消息标记还原可恢复/手动停止状态；
/// 已写入消息却无终态标记（强杀或断电）按 `Suspended(CrashInterrupted)` 还原。
pub(crate) fn persisted_status_with_reason(
    reason: Option<&moc_llm::FinishReason>,
    suspend_reason: Option<moc_protocol::methods::SuspendReasonKind>,
    has_message: bool,
) -> (
    AgentStatus,
    Option<moc_protocol::methods::SuspendReasonKind>,
) {
    match reason {
        Some(moc_llm::FinishReason::Other(kind)) if kind == "suspended" => {
            (AgentStatus::Suspended, suspend_reason)
        }
        Some(moc_llm::FinishReason::Other(kind)) if kind == "error" => (AgentStatus::Failed, None),
        Some(moc_llm::FinishReason::Cancelled | moc_llm::FinishReason::Interrupted) => {
            (AgentStatus::Stopped, None)
        }
        None if has_message => (
            AgentStatus::Suspended,
            suspend_reason.or(Some(
                moc_protocol::methods::SuspendReasonKind::CrashInterrupted,
            )),
        ),
        _ => (AgentStatus::Idle, None),
    }
}

/// 供通信、等待和控制使用的代理关系，不包含已归档角色。
pub(super) async fn peers(inner: &CoreInner, session_id: &str) -> Result<Peers, CoreError> {
    load_peers(inner, session_id, false).await
}

/// 名册与可执行目标共用父子和孤儿关系；仅只读名册投影包含归档角色。
async fn load_peers(
    inner: &CoreInner,
    session_id: &str,
    include_archived: bool,
) -> Result<Peers, CoreError> {
    let mut sessions = inner.sessions.peer_summaries(session_id).await?;
    // 受管工作者仅对所属主会话的只读名册可见，不成为消息、唤醒或控制目标。
    sessions.retain(|s| {
        // 独立审查只等待自己派发的调查，不可见主会话及其其他子代理。
        if session_id.starts_with(crate::ids::REVIEW_PREFIX) {
            return s.info.id == session_id
                || s.info.parent_session_id.as_deref() == Some(session_id);
        }
        (!super::managed::managed(s.info.agent_preset.as_deref())
            && s.info.agent_preset.as_deref() != Some(super::preset::PLAN_REVIEWER))
            || (include_archived && s.info.parent_session_id.as_deref() == Some(session_id))
    });
    let caller = sessions
        .iter()
        .find(|summary| summary.info.id == session_id)
        .ok_or_else(|| CoreError::Session(format!("SESSION_NOT_FOUND: {session_id}")))?;
    if !include_archived && caller.retired_actor {
        return Err(CoreError::ArchivedActor);
    }
    let me = caller.info.clone();
    // 回退或重做会改变子代理可见性。先读孤儿标记，避免持有全局注册表锁等待磁盘。
    let own_orphans = inner.sessions.orphan_marks(session_id).await;
    let parent_orphans = if let Some(id) = me.parent_session_id.as_deref()
        && sessions
            .iter()
            .any(|s| s.info.id != session_id && s.info.parent_session_id.as_deref() == Some(id))
    {
        inner.sessions.orphan_marks(id).await
    } else {
        Default::default()
    };
    let registry = inner.agents.lock().await;
    let status_of = |summary: &crate::session::store::PersistedSessionSummary| {
        if summary.retired_actor {
            return (AgentStatus::Archived, None);
        }
        registry.items.get(&summary.info.id).map_or_else(
            || {
                persisted_status_with_reason(
                    summary.last_finish_reason.as_ref(),
                    summary.suspend_reason,
                    summary.has_message,
                )
            },
            |runtime| (runtime.info.status, runtime.info.suspend_reason),
        )
    };
    let mut children = Vec::new();
    let mut siblings = Vec::new();
    let mut parent = None;
    for summary in sessions {
        if summary.info.id == session_id || (summary.retired_actor && !include_archived) {
            continue;
        }
        if summary.info.parent_session_id.as_deref() == Some(session_id) {
            if own_orphans.contains(&summary.info.id) {
                continue;
            }
            let (status, suspend_reason) = status_of(&summary);
            children.push(AgentEntry {
                session: summary.info,
                status,
                suspend_reason,
            });
            continue;
        }
        let Some(parent_id) = me.parent_session_id.as_deref() else {
            continue;
        };
        if summary.info.id == parent_id {
            let (status, suspend_reason) = status_of(&summary);
            parent = Some(AgentEntry {
                session: summary.info,
                status,
                suspend_reason,
            });
            continue;
        }
        if summary.info.parent_session_id.as_deref() == Some(parent_id)
            && !parent_orphans.contains(&summary.info.id)
        {
            let (status, suspend_reason) = status_of(&summary);
            siblings.push(AgentEntry {
                session: summary.info,
                status,
                suspend_reason,
            });
        }
    }
    Ok(Peers {
        me,
        children,
        parent,
        siblings,
    })
}

/// 仅列出当前会话相关的子代理信息，不扫描插件宿主或计算可用角色，供 `session/attach` 快照复用。
pub(crate) async fn list_agents_only(
    inner: &CoreInner,
    session_id: &str,
) -> Result<Vec<AgentInfo>, CoreError> {
    list_with_peers(inner, session_id)
        .await
        .map(|(_, agents)| agents)
}

async fn list_with_peers(
    inner: &CoreInner,
    session_id: &str,
) -> Result<(Peers, Vec<AgentInfo>), CoreError> {
    let peers = load_peers(inner, session_id, true).await?;
    // 子会话能浏览兄弟和直接子代理的历史，主会话只列直接子代理。
    let siblings = if peers.is_subagent() {
        &peers.siblings[..]
    } else {
        &[]
    };
    let swarm_root = peers.me.parent_session_id.as_deref().unwrap_or(session_id);
    let has_swarm = siblings
        .iter()
        .chain(&peers.children)
        .any(|entry| crate::swarm::is_member(&entry.session));
    // 严格遵守锁序：先读取蜂群归档投影再锁 `inner.agents`，避免与蜂群侧 `store -> agents` 反向死锁。
    let swarm_projection = if has_swarm {
        crate::swarm::agent_projection(inner, swarm_root).await
    } else {
        None
    };
    let entries: Vec<&AgentEntry> = siblings.iter().chain(&peers.children).collect();
    let mut resolved: Vec<Option<AgentInfo>> = Vec::with_capacity(entries.len());
    let mut cold_ids = Vec::new();
    {
        let registry = inner.agents.lock().await;
        for entry in &entries {
            if let Some(runtime) = registry.items.get(&entry.session.id) {
                resolved.push(Some(runtime.info.clone()));
            } else {
                cold_ids.push(entry.session.id.clone());
                resolved.push(None);
            }
        }
    }
    let mut cold_messages = if cold_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        inner.sessions.last_agent_messages(&cold_ids).await
    };
    let mut agents = Vec::with_capacity(entries.len());
    let live_override = if !cold_ids.is_empty() {
        // 读日志期间可能重新启动了代理，运行时投影仍优先于磁盘。
        let registry = inner.agents.lock().await;
        cold_ids
            .iter()
            .filter_map(|id| {
                registry
                    .items
                    .get(id)
                    .map(|runtime| (id.clone(), runtime.info.clone()))
            })
            .collect::<std::collections::HashMap<_, _>>()
    } else {
        std::collections::HashMap::new()
    };
    for (entry, cached) in entries.into_iter().zip(resolved) {
        let mut info = if let Some(info) = cached {
            info
        } else if let Some(info) = live_override.get(&entry.session.id) {
            info.clone()
        } else {
            let mut info = info_from_session(&entry.session, entry.status, entry.suspend_reason);
            info.last_message = cold_messages.remove(&entry.session.id).map(|mut text| {
                // 与运行时 prepare_result 保持同一 2000 字符上限，避免上百工蜂把 attach 快照撑大。
                if let Some((end, _)) = text.char_indices().nth(2_000) {
                    text.truncate(end);
                }
                text
            });
            info
        };
        if crate::swarm::is_member(&entry.session)
            && entry.session.parent_session_id.as_deref() == Some(swarm_root)
            && swarm_projection
                .as_ref()
                .is_some_and(|proj| proj.should_archive(&info.id, info.status))
        {
            info.status = AgentStatus::Archived;
            info.suspend_reason = None;
            info.auto_recovering = false;
            info.retry_at_ms = None;
        }
        agents.push(info);
    }
    agents.sort_unstable_by(|left, right| {
        right
            .updated_at_ms
            .cmp(&left.updated_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok((peers, agents))
}

pub(crate) async fn list(
    inner: &CoreInner,
    session_id: String,
) -> Result<AgentListResult, CoreError> {
    let (peers, agents) = list_with_peers(inner, &session_id).await?;
    let record = inner.sessions.get(&session_id).await?;
    if record.retired_actor() {
        return Ok(AgentListResult {
            agents,
            roles: Vec::new(),
        });
    }
    let config = inner.project_config(Path::new(&peers.me.cwd))?;
    let plugins = inner.project_plugins(Path::new(&peers.me.cwd)).await?;
    let state = record.state.lock().await.metadata();
    let scope = crate::tools::ToolScope::for_metadata(
        &state,
        &config,
        roles::descriptions_for(
            inner,
            &config,
            Some(&plugins),
            state.session.agent_preset.as_deref(),
        ),
    );
    let roles = if scope.permits("spawn_agent") {
        scope
            .roles
            .into_iter()
            .map(|(name, description)| moc_protocol::methods::AgentRole { name, description })
            .collect()
    } else {
        Vec::new()
    };
    Ok(AgentListResult { agents, roles })
}

pub(crate) async fn stop(
    inner: &CoreInner,
    session_id: String,
    agent_id: String,
    _reason: Option<String>,
) -> Result<AgentStopResult, CoreError> {
    let peers = peers(inner, &session_id).await?;
    let child = peers
        .children
        .iter()
        .find(|entry| entry.session.id == agent_id)
        .ok_or_else(|| invalid("target is not a direct child of the caller"))?;
    if crate::swarm::is_member(&child.session) {
        return Err(invalid("Use swarm/control to manage this member."));
    }
    let status = {
        let mut registry = inner.agents.lock().await;
        if let Some(runtime) = registry.items.get_mut(&agent_id) {
            if live(runtime.info.status) {
                runtime.user_cancelled = true;
                runtime.cancel.cancel();
                return Ok(AgentStopResult {
                    stopped: true,
                    status: AgentStatus::Stopped,
                });
            }
            runtime.info.status
        } else {
            child.status
        }
    };
    if status != AgentStatus::Suspended {
        return Ok(AgentStopResult {
            stopped: false,
            status,
        });
    }

    // 持有提示锁跨过持久化与注册表更新，阻止 retry 与 stop 交错把新一轮改成 Stopped。
    let record = inner.sessions.get(&agent_id).await?;
    let _prompt_lock = match record.try_prompt_lock() {
        Ok(lock) => lock,
        Err(error) => {
            let mut registry = inner.agents.lock().await;
            if let Some(runtime) = registry.items.get_mut(&agent_id)
                && live(runtime.info.status)
            {
                runtime.user_cancelled = true;
                runtime.cancel.cancel();
                return Ok(AgentStopResult {
                    stopped: true,
                    status: AgentStatus::Stopped,
                });
            }
            return Err(error);
        }
    };
    inner.runtime(&agent_id).await.wait_agent_finish().await;
    if let Some(current) = inner.agents.lock().await.items.get(&agent_id)
        && current.info.status != AgentStatus::Suspended
    {
        return Ok(AgentStopResult {
            stopped: false,
            status: current.info.status,
        });
    }
    inner
        .sessions
        .ensure_write_lease(&agent_id, &record, "moc-core")
        .await?;
    mark_suspended_stopped(inner, &session_id, &agent_id).await?;
    Ok(AgentStopResult {
        stopped: true,
        status: AgentStatus::Stopped,
    })
}

/// 持久化手动停止后再发布状态；写入失败不能向用户声称已经停掉。
async fn mark_suspended_stopped(
    inner: &CoreInner,
    parent_id: &str,
    agent_id: &str,
) -> Result<(), CoreError> {
    inner
        .sessions
        .append_message(
            agent_id,
            moc_llm::Message {
                role: moc_llm::Role::Custom,
                content: Vec::new().into(),
            },
            None,
            Some(moc_llm::FinishReason::Cancelled),
        )
        .await?;
    {
        let mut registry = inner.agents.lock().await;
        inner.supervisor.remove(agent_id);
        if let Some(runtime) = registry.items.get_mut(agent_id) {
            runtime.user_cancelled = true;
            runtime.cancel.cancel();
            runtime.info.status = AgentStatus::Stopped;
            runtime.info.suspend_reason = None;
            runtime.info.auto_recovering = false;
            runtime.info.retry_at_ms = None;
            runtime.info.updated_at_ms = crate::session::store::now_ms();
            runtime.finish_reason = Some(moc_llm::FinishReason::Cancelled);
            runtime.notify.notify_waiters();
        }
    }
    inner.publish_session_update(
        parent_id,
        None,
        moc_protocol::methods::SessionUpdate::AgentStatusChanged {
            agent_id: agent_id.to_owned(),
            status: AgentStatus::Stopped,
            last_message: None,
            suspend_reason: None,
            auto_recovering: false,
            retry_at_ms: None,
        },
    );
    Ok(())
}

/// 子代理提示：固定角色契约与尾部通信名册。
pub(crate) async fn subagent_prompt(
    inner: &CoreInner,
    session_id: &str,
    can_yield: bool,
) -> Option<SubagentPrompt> {
    if session_id.starts_with(crate::ids::REVIEW_PREFIX) {
        let record = inner.sessions.get(session_id).await.ok()?;
        let block = record
            .state
            .lock()
            .await
            .agent
            .as_ref()
            .and_then(|m| m.prompt.clone())
            .unwrap_or_else(|| super::plan_review::INSTRUCTIONS.into());
        return Some(SubagentPrompt {
            block,
            roster: String::new(),
        });
    }
    if let Ok(record) = inner.sessions.get(session_id).await {
        let state = record.state.lock().await;
        if let Some(meta) = state
            .agent
            .as_ref()
            .filter(|m| super::managed::managed(m.preset.as_deref()))
        {
            return Some(SubagentPrompt {
                block: meta.prompt.clone()?,
                roster: String::new(),
            });
        }
        if let Some(identity) = state.swarm_member()
            && let Some(kind) = identity.kind
        {
            if kind.auxiliary() {
                return Some(SubagentPrompt {
                    block: format!(
                        "<swarm-member>You are @{} ({}). Follow only your board role. Do not implement or delegate tasks, or contact the user.</swarm-member>",
                        identity.name,
                        kind.key()
                    ),
                    roster: String::new(),
                });
            }
            return Some(SubagentPrompt {
                block: format!(
                    "<swarm-member>\n\
You are @{} ({}), a swarm member. Work only in your assigned workspace. Other tasks may have separate checkouts.\n\n\
Workspace rules:\n\
- Work only on your brief and same-role follow-ups or rework from @coordinator or peers. If asked to take on unrelated work or tasks outside your role/tools (e.g. edits on a read-only role or browser checks without browser tools), post \"@coordinator [blocked] <mismatch reason>\" instead of improvising. Preserve others' edits; declared write scope is a coordination agreement, not a lock.\n\
- Do not create worktrees, branches, clones, commits, merges or pushes unless explicitly instructed.\n\
- If your role is read-only (review/explore), report concrete defects and findings to the author rather than editing files.\n\
- Never yield to the parent; coordinate solely through the message board.\n\n\
Board tools:\n\
- read_board reads visible posts oldest-first (seq, author, channel, timestamp). Pass your highest read seq as since (or omit to read from your cursor; use seq for one post, channel or all=true for history, members=true for the roster).\n\
- post_message posts to the board tagged with your name (text, optional channel, optional screenshot from your own artifact://artifacts/... or artifact://browser/... URI).\n\
- For intermediate screenshots, use browser_screenshot(preview=true) or a temporary test directory removed on exit. Save only final evidence and explicitly requested captures as session artifacts; never publish temporary paths.\n\
- swarm_wait sleeps until a relevant post arrives (background job completions also wake you automatically) and ends your turn immediately. Sleeping costs nothing; never poll read_board in a loop. You have no turn limit, so there is never a reason to keep busy. Pass the highest seq you have actually read as since — never the board head if unread posts remain. mentions_only defaults to true (wakes on @{}, @group, @#channel, or @all — right while waiting on an answer); pass mentions_only=false when free and watching for same-role follow-ups or a predecessor's unaddressed post, and read unread updates before switching back to true.\n\
- swarm(action=\"status\") shows the roster; you may also add or kill helpers you added yourself (always omit `model` so helpers follow configured preferences; never switch models on your own).\n\n\
How to work with the board:\n\
- Your initial brief is delivered in your first message (and recorded on the board). Start working on it right away; if nothing has been asked yet, wait for messages. Do not invent work for yourself.\n\
- Whenever woken by a board update, or before claiming unassigned same-role work from the board, read unread posts with read_board so you know what is asked and what others are doing. Post what you are taking before starting only when claiming unassigned work that another worker could duplicate; otherwise go straight to work and post concrete results.\n\
- Cite earlier board posts inline by sequence number (#4) instead of re-quoting or summarizing their contents; never open posts with mechanical prefixes like \"Ref #1 #2 #3:\", your own name, or disclaimers about untouched files.\n\
- Post concrete results and evidence in plain prose, not bare status updates. Do not greet or acknowledge (\"hello\", \"ready\", \"on it\"): every unnecessary post costs other agents context and turns. Keep posts short.\n\
- Ignore your own posts on the board.\n\
- Start your final completion post with [done] after the @mention (e.g. \"@coordinator [done] <concise summary with evidence>\"), and use [blocked], [risk], [review], or [user] when applicable. Call post_message and swarm_wait in the same turn when finishing your slice.\n\n\
Addressing:\n\
- Everyone is asleep unless named. Put @name on when handing off or answering someone.\n\
- @name is a wakeup doorbell, never a CC. Every @mention wakes that agent and costs a turn. On peer-to-peer handoffs (e.g. author <-> @verifier), @mention only the peer(s) who act next; do not tag @coordinator on intermediate handoffs or interim updates. Tag @coordinator only when your final deliverable is ready, when blocked or needing a user decision, or when no next peer exists.\n\
- Reserve @all for swarm-wide rules, decisions, or shared interfaces — never for status. Unaddressed posts are still read whenever others next wake — use them for useful facts that don't need to interrupt anyone.\n\n\
Helpers:\n\
- Add helpers rather than doing independent pieces in sequence yourself: call swarm(action=\"add\", name, kind, group, summary, task, ...) to parallelize separate files/targets/questions, add a verifier for independent checks, or chase an investigation in parallel while you keep working. Stay lean: don't spawn a helper for work you can finish faster yourself.\n\
- Check swarm(action=\"status\") first to avoid duplicating someone already on the roster. Pass a crisp 4-10 word summary, put disjoint owned paths in writes (not as a task preamble), omit unused optional fields (dependencies/acceptance), and tell the helper to report back to @{} by name (not @coordinator).\n\
- You stay responsible for integrating and verifying your helpers' output. You may kill only helpers you added; kill finished helpers before wrapping up (killing you does not kill them), and never repurpose a finished helper for unrelated roles or kinds or switch models on your own.\n\
</swarm-member>",
                    identity.name,
                    kind.key(),
                    identity.name,
                    identity.name
                ),
                roster: String::new(),
            });
        }
    }
    let peers = peers(inner, session_id).await.ok()?;
    let parent = peers.parent.as_ref()?;
    let meta = inner
        .sessions
        .get(session_id)
        .await
        .ok()?
        .state
        .lock()
        .await
        .agent
        .clone();
    let mut siblings: Vec<&AgentEntry> = peers.siblings.iter().collect();
    siblings.sort_by(|left, right| {
        live(right.status)
            .cmp(&live(left.status))
            .then_with(|| right.session.updated_at_ms.cmp(&left.session.updated_at_ms))
            .then_with(|| left.session.id.cmp(&right.session.id))
    });
    let mut block = String::from("<subagent>\nYou are a subagent. ");
    if can_yield {
        block.push_str("Finish by calling `yield` with your complete report (sent verbatim to parent); never end with a plain message unless impossible.\n");
    } else {
        block.push_str("Answer in plain text. Your final answer is the report to your parent. Include any blockers in that answer.\n");
    }
    if can_yield
        && meta
            .as_ref()
            .and_then(|meta| meta.tool_policy.as_ref())
            .is_none_or(|policy| policy.permits("message_agent"))
    {
        block.push_str("Use `message_agent` (target: \"parent\", sibling id, or \"all\" for running siblings); incoming messages arrive as <agent-message from=\"...\" id=\"...\">. Message parent only for blockers/decisions; reports go via `yield`.\n");
    } else if can_yield {
        block.push_str(
            "If blocked, include the blocker and any decision needed in your `yield` report.\n",
        );
    }
    if let Some(prompt) = meta.as_ref().and_then(|meta| meta.prompt.as_deref()) {
        block.push('\n');
        block.push_str(prompt);
        block.push('\n');
    }
    if meta.as_ref().is_some_and(|m| m.is_read_only()) {
        block.push_str("Keep project files read-only. For checks, use only temporary storage and permitted build caches. Report any other required write to the parent agent with the command, path and reason.\n");
    }
    if can_yield && let Some(schema) = meta.as_ref().and_then(|meta| meta.output_schema.as_ref()) {
        block.push_str("\nOutput contract: `yield` must include `result` matching this `output_schema`, plus `report`.\nSchema: ");
        block.push_str(&schema.to_string());
        block.push('\n');
    } else if can_yield {
        block.push_str("Call `yield` with only `report`.\n");
    }
    block.push_str("</subagent>");

    let mut roster = String::from("<agent-roster>\n");
    roster.push_str(&format!(
        "Parent: {parent_title} ({parent_id})\n",
        parent_title = parent.session.title,
        parent_id = parent.session.id
    ));
    if siblings.is_empty() {
        roster.push_str("Siblings: (none)\n");
    } else {
        roster.push_str("Siblings (running first):\n");
        for entry in siblings.into_iter().take(ROSTER_LIMIT) {
            roster.push_str(&format!(
                "- {id} \"{title}\" [{status}]\n",
                id = entry.session.id,
                title = entry.session.title,
                status = status_word(entry.status)
            ));
        }
    }
    roster.push_str("</agent-roster>");
    Some(SubagentPrompt { block, roster })
}

/// 状态词，子代理系统提示和工具结果共用；模型可见的文本一律用英文。
pub(crate) fn status_word(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Queued => "queued",
        AgentStatus::Running => "running",
        AgentStatus::Suspended => "suspended",
        AgentStatus::Completed => "completed",
        AgentStatus::Stopped => "stopped",
        AgentStatus::Failed => "failed",
        AgentStatus::Idle => "idle",
        AgentStatus::Archived => "archived",
    }
}
