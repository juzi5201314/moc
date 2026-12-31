//! 蜂群规划与只读视图接口：仅一级前端可发起规划，查看接口保持只读无副作用。

use std::path::Path;
use std::sync::Arc;

use moc_protocol::methods::{
    SwarmAction, SwarmControlParams, SwarmKind, SwarmMessagesParams, SwarmMessagesResult,
    SwarmPhase, SwarmStatus, SwarmSummary, SwarmViewResult,
};
use moc_protocol::{RequestContext, RpcError};

use super::board::{
    active, format_evidence, format_member_post, format_recent, is_brief_post,
    leading_evidence_tag, wake_summaries,
};
use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, invalid, scheduler, stale, supported};
use crate::service::operation::OperationContext;
use crate::service::{CoreInner, invalid_params, to_rpc};
use crate::session::state::SessionState;
use crate::{CoreError, ResolvedConfig};

pub(crate) fn check_start(state: &SessionState) -> Result<(), CoreError> {
    let snapshot = crate::service::control::SessionControlSnapshot::from_state(state);
    crate::service::control::check_action(
        &snapshot,
        crate::service::control::SessionAction::SwarmStart,
    )
    .map_err(crate::service::control::ControlConflict::into_core)
}

pub(crate) async fn start(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    goal: String,
    config: &ResolvedConfig,
) -> Result<(), CoreError> {
    let root = &op.session_id;
    let record = inner.sessions.get(root).await?;
    let (model, fresh) = {
        let state = record.state.lock().await;
        check_start(&state)?;
        (
            config
                .resolve_model(&state.model)?
                .actual_selector()
                .to_owned(),
            state.swarm_role().is_none(),
        )
    };
    let mut tx = if fresh {
        let mut initial = State::new(root, goal, model, config.swarm.max_members);
        if !config.swarm.require_approval {
            initial.view.summary.phase = SwarmPhase::Running;
        }
        Tx::lock(inner, root, Some(initial)).await?
    } else {
        let mut tx = Tx::open(inner, root).await?;
        tx.project_recovery();
        if tx.state.view.summary.paused {
            return Err(invalid(moc_i18n::t!("core.swarm.paused")));
        }
        tx.state.view.goal = goal;
        tx.state.view.goal_summary = None;
        tx.state.view.group_summaries.clear();
        tx.state.view.summary.version += 1;
        // 复用已完成蜂群时仍须尊重 require_approval；若已在 Running 态则不降级为 Planning，以免锁定正在运行的工蜂协作。
        tx.state.view.summary.phase = if !config.swarm.require_approval
            || tx.state.view.summary.phase == SwarmPhase::Running
        {
            SwarmPhase::Running
        } else {
            SwarmPhase::Planning
        };
        tx.state.view.decisions.clear();
        // 不重置已有成员的 done：避免已完工且无关的旧角色被重新计入写入冲突告警；
        // 若确需复用同职责成员，协调者定向 @点名时 board::post 会重置其 done。
        tx.state.watch = Default::default();
        tx.state.notified_failed_members.clear();
        tx.state.notified_failed_models.clear();
        tx.state.member_mut(COORDINATOR)?.model = model;
        tx
    };
    tx.arm(op.capabilities.clone());
    tx.store.running.insert(root.clone());
    let lead = tx.state.member_mut(COORDINATOR)?;
    lead.status = SwarmStatus::Working;
    lead.suspended = false;
    lead.reason = None;
    tx.commit().await
}

/// 只查看会话时投影可恢复摘要，绝不布防。返回 `(summary, 挂起工蜂数, 仅调度暂停)`。
pub(crate) async fn attach(inner: &Arc<CoreInner>, sid: &str) -> (Option<SwarmSummary>, u32, bool) {
    let Some(mut summary) = summary(inner, sid).await else {
        return (None, 0, false);
    };
    if summary.phase == SwarmPhase::Off || summary.root_id != sid {
        return (Some(summary), 0, false);
    }
    let Ok(mut tx) = Tx::open(inner, sid).await else {
        return (Some(summary), 0, false);
    };
    tx.project_recovery();
    summary = tx.state.view.summary.clone();
    let count = tx
        .state
        .view
        .members
        .iter()
        .filter(|m| active(m) && m.kind.is_some() && m.suspended)
        .count() as u32;
    let paused_only = summary.phase == SwarmPhase::Running && summary.paused && count == 0;
    (Some(summary), count, paused_only)
}

pub(crate) async fn summary(inner: &CoreInner, sid: &str) -> Option<SwarmSummary> {
    let record = inner.sessions.get(sid).await.ok()?;
    let (parent, group) = {
        let state = record.state.lock().await;
        if !state.session.is_subagent() {
            return state.swarm.as_ref().map(|c| c.summary.clone());
        }
        (
            state.session.parent_session_id.clone()?,
            state.swarm_member()?.swarm_id.clone(),
        )
    };
    let root = inner.sessions.get(&parent).await.ok()?;
    let state = root.state.lock().await;
    let commit = state.swarm.as_ref()?;
    (group == commit.summary.swarm_id && commit.sessions.iter().any(|id| id == sid))
        .then(|| commit.summary.clone())
}

/// 蜂群根会话的只读子代理归档投影：把已淘汰（`Killed`）及已结束/过时蜂群中残留的失败/挂起成员映射为 `Archived`。
pub(crate) struct SwarmAgentProjection {
    pub(super) phase: SwarmPhase,
    pub(super) active_sessions: std::collections::HashSet<String>,
    pub(super) killed_sessions: std::collections::HashSet<String>,
}

impl SwarmAgentProjection {
    pub(crate) fn should_archive(
        &self,
        session_id: &str,
        status: moc_protocol::methods::AgentStatus,
    ) -> bool {
        if self.killed_sessions.contains(session_id) {
            return true;
        }
        if self.phase != SwarmPhase::Off && self.active_sessions.contains(session_id) {
            return false;
        }
        matches!(
            status,
            moc_protocol::methods::AgentStatus::Failed
                | moc_protocol::methods::AgentStatus::Suspended
        )
    }
}

pub(crate) async fn agent_projection(
    inner: &CoreInner,
    root: &str,
) -> Option<SwarmAgentProjection> {
    super::journal::Store::project_agents(inner, root).await
}

/// 活动是瞬时投影：仅在实际展示短语发生变化时推送轻量增量，不再触发整板 `swarm/view` 重拉。
pub(crate) async fn activity_changed(inner: &CoreInner, sid: &str) {
    let Ok(record) = inner.sessions.get(sid).await else {
        return;
    };
    let (parent, swarm_id, member_name) = {
        let state = record.state.lock().await;
        let Some(parent) = state.session.parent_session_id.clone() else {
            return;
        };
        let Some(member) = state.swarm_member() else {
            return;
        };
        (parent, member.swarm_id.clone(), member.name.clone())
    };
    let active_swarm = {
        let Ok(root) = inner.sessions.get(&parent).await else {
            return;
        };
        let state = root.state.lock().await;
        state.swarm.as_ref().is_some_and(|commit| {
            commit.summary.swarm_id == swarm_id
                && commit.summary.phase == SwarmPhase::Running
                && commit.sessions.iter().any(|id| id == sid)
        })
    };
    if !active_swarm {
        return;
    }
    let next_activity = {
        let mut agents = inner.agents.lock().await;
        let Some(rt) = agents
            .items
            .get_mut(sid)
            .filter(|rt| crate::agents::live(rt.info.status))
        else {
            return;
        };
        let live = rt
            .active_tools
            .values()
            .max_by_key(|a| a.started_at)
            .and_then(|a| format_swarm_activity(&a.summary))
            .or_else(|| {
                rt.last_progress
                    .as_ref()
                    .and_then(|p| format_swarm_activity(&p.summary))
            });
        if rt.last_swarm_activity.as_ref() == Some(&live) {
            return;
        }
        rt.last_swarm_activity = Some(live.clone());
        live
    };
    inner.publish_session_update(
        &parent,
        None,
        moc_protocol::methods::SessionUpdate::SwarmActivityChanged {
            swarm_id,
            member: member_name,
            activity: next_activity,
        },
    );
}

/// 只读检查不会进入提示生命周期。历史成员不可继续发现该角色的工具或内置技能。
pub(crate) async fn inspect_role(
    inner: &Arc<CoreInner>,
    sid: &str,
    frontend: &str,
    role: Option<super::Role>,
) -> Option<super::Role> {
    if !supported(frontend) {
        return None;
    }
    if let Some(super::Role::Member(_)) = role {
        let summary = summary(inner, sid).await?;
        if summary.phase == SwarmPhase::Off {
            return None;
        }
        let tx = Tx::open(inner, &summary.root_id).await.ok()?;
        if !tx
            .state
            .view
            .members
            .iter()
            .any(|m| active(m) && m.session_id.as_deref() == Some(sid))
        {
            return None;
        }
    }
    role
}
pub(crate) fn check_frontend(ctx: &RequestContext) -> Result<(), RpcError> {
    if supported(&ctx.client().frontend) {
        Ok(())
    } else {
        Err(invalid_params(
            moc_i18n::t!("core.swarm.unsupported").into_owned(),
        ))
    }
}

/// 看板允许只读订阅查看。开工或治理必须由根会话的在线控制连接发起；
/// 已提交的自动批准与后台调度不依赖连接是否仍在线。
pub(crate) fn controller(
    inner: &CoreInner,
    ctx: &RequestContext,
    id: &str,
) -> Result<(), RpcError> {
    check_frontend(ctx)?;
    if inner.session_hub_if_present(id).is_some_and(|h| {
        h.active_control_connections()
            .contains(&ctx.connection_id())
    }) {
        Ok(())
    } else {
        Err(RpcError::new(
            moc_protocol::RpcErrorCode::SessionLocked.code(),
            "Attach as controller before managing this swarm",
        ))
    }
}
pub(crate) async fn view(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    sid: &str,
) -> Result<SwarmViewResult, RpcError> {
    check_frontend(ctx)?;
    inner.sessions.get(sid).await.map_err(to_rpc)?;
    let Some(summary) = summary(inner, sid).await else {
        return Ok(SwarmViewResult {
            read_only: controller(inner, ctx, sid).is_err(),
            board: None,
        });
    };
    let mut tx = Tx::open(inner, &summary.root_id).await.map_err(to_rpc)?;
    if tx.state.view.summary.swarm_id != summary.swarm_id {
        return Err(to_rpc(stale()));
    }
    let read_only = sid != tx.root
        || summary.phase == SwarmPhase::Off
        || controller(inner, ctx, &tx.root).is_err()
        || inner.sessions.external_lock(&tx.root, &tx.record).is_some();
    if tx.state.view.summary.phase != SwarmPhase::Off {
        let (cwd, model) = {
            let state = tx.record.state.lock().await;
            (state.session.cwd.clone(), state.model.clone())
        };
        if let Err(e) = inner.project_config(Path::new(&cwd)).and_then(|config| {
            tx.state.view.model_roles = config
                .roles
                .swarm_roles()
                .map(|(role, _)| role.to_owned())
                .collect();
            tx.state.member_mut(COORDINATOR)?.model =
                config.resolve_model(&model)?.actual_selector().into();
            if summary.phase == SwarmPhase::Pending {
                tx.state.refresh_draft(&config)?;
            }
            Ok(())
        }) {
            tx.state.view.error = Some(e.to_string());
        }
    }
    tx.project_recovery();
    // 兼容历史日志快照：用完整正文重算本轮证据（过滤正文误匹配的标签，修正旧版 300 字符硬截断）
    // 并回填存活工蜂的已完成态，只读投影不改写磁盘。
    if !tx.state.view.decisions.is_empty() {
        let mut refreshed = Vec::with_capacity(tx.state.view.decisions.len());
        for ev in &tx.state.view.decisions {
            if let Some(post) = tx.store.post_by_seq(ev.seq) {
                let m = &post.message;
                if !m.control && !is_brief_post(m) && leading_evidence_tag(&m.text).is_some() {
                    refreshed.push(moc_protocol::methods::SwarmEvidence {
                        seq: m.seq,
                        text: format_evidence(&m.author, &m.text),
                    });
                }
            } else {
                refreshed.push(ev.clone());
            }
        }
        tx.state.view.decisions = refreshed;
    }
    backfill_done(&mut tx.state, &tx.store.posts);
    tx.state.recompute_warnings();
    tx.state.view.recent = tx
        .store
        .posts
        .iter()
        .rev()
        .filter(|p| !p.message.control)
        .take(3)
        .map(|p| {
            let m = &p.message;
            moc_protocol::methods::SwarmEvidence {
                seq: m.seq,
                text: format_recent(&m.author, &m.text),
            }
        })
        .collect();
    // 单次逆序扫描为每位成员投影最近一条非控制帖，供总览已完成卡与成员名册直接展示。
    let mut last_by_author = std::collections::HashMap::<&str, (u64, String)>::new();
    let member_count = tx.state.view.members.len();
    for post in tx.store.posts.iter().rev() {
        let m = &post.message;
        if m.control || last_by_author.contains_key(m.author.as_str()) {
            continue;
        }
        last_by_author.insert(m.author.as_str(), (m.seq, format_member_post(&m.text)));
        if last_by_author.len() >= member_count {
            break;
        }
    }
    for m in &mut tx.state.view.members {
        m.last_post = last_by_author.get(m.name.as_str()).map(|(seq, text)| {
            moc_protocol::methods::SwarmEvidence {
                seq: *seq,
                text: text.clone(),
            }
        });
    }
    let mut wake_by_member =
        wake_summaries(&tx.store.posts, &tx.state.view.members, &last_by_author);
    drop(tx.store);
    let mut cached_descendants = None;
    reconcile_members_with_summaries(inner, &mut tx.state, &mut cached_descendants).await;

    // 一次加锁取出所有活跃工蜂的实时活动摘要（含自动恢复倒计时），避免在成员循环内反复加锁。
    let now = crate::session::store::now_ms();
    let live_activities: std::collections::HashMap<String, String> = {
        let agents = inner.agents.lock().await;
        tx.state
            .view
            .members
            .iter()
            .filter_map(|m| {
                if m.status != SwarmStatus::Working || m.suspended || m.kind.is_none() {
                    return None;
                }
                let id = m.session_id.as_ref()?;
                let rt = agents.items.get(id)?;
                if rt.info.status == moc_protocol::methods::AgentStatus::Suspended
                    && rt.info.auto_recovering
                {
                    let label = match rt.info.retry_at_ms {
                        Some(at) if at > now => {
                            let secs = at.saturating_sub(now).div_ceil(1000);
                            format!("Auto-retrying in {secs}s")
                        }
                        _ => "Auto-retrying…".to_owned(),
                    };
                    return Some((id.clone(), label));
                }
                if !crate::agents::live(rt.info.status) {
                    return None;
                }
                let activity = rt
                    .active_tools
                    .values()
                    .max_by_key(|a| a.started_at)
                    .and_then(|a| format_swarm_activity(&a.summary))
                    .or_else(|| {
                        rt.last_progress
                            .as_ref()
                            .and_then(|p| format_swarm_activity(&p.summary))
                    })?;
                Some((id.clone(), activity))
            })
            .collect()
    };

    let mut unloaded_stats_needed = false;
    for m in &mut tx.state.view.members {
        if (m.status == SwarmStatus::Working || m.kind.is_none())
            && let Some(id) = &m.session_id
        {
            if m.status == SwarmStatus::Working && !m.suspended && m.kind.is_some() {
                m.activity = live_activities
                    .get(id)
                    .cloned()
                    .or_else(|| wake_by_member.remove(&m.name));
            }
            if m.kind.is_none() {
                let state = tx.record.state.lock().await;
                scheduler::stats(m, &state);
            } else if let Some(record) = inner.sessions.get_loaded(id) {
                let state = record.state.lock().await;
                scheduler::stats(m, &state);
            } else {
                unloaded_stats_needed = true;
            }
        }
    }
    if unloaded_stats_needed {
        let summaries = load_descendant_summary_map(
            inner,
            &tx.state.view.summary.root_id,
            &mut cached_descendants,
        )
        .await;
        for m in &mut tx.state.view.members {
            if m.status == SwarmStatus::Working
                && m.kind.is_some()
                && let Some(id) = &m.session_id
                && inner.sessions.get_loaded(id).is_none()
                && let Some(summary) = summaries.get(id)
            {
                scheduler::stats_from_usage(m, &summary.usage.model_usage);
            }
        }
    }
    for m in &mut tx.state.view.members {
        if m.status == SwarmStatus::Killed && m.brief.chars().count() > 240 {
            m.brief = super::board::truncate_clean(&m.brief, 240);
        }
        if let Some(id) = &m.session_id
            && inner
                .session_hub_if_present(id)
                .is_some_and(|h| h.has_pending_interactions())
        {
            m.reason = Some("waiting_for_user".into());
        }
    }
    Ok(SwarmViewResult {
        read_only,
        board: Some(tx.state.view),
    })
}

async fn load_descendant_summary_map<'a>(
    inner: &Arc<CoreInner>,
    root_id: &str,
    cache: &'a mut Option<
        std::collections::HashMap<String, crate::session::store::PersistedSessionSummary>,
    >,
) -> &'a std::collections::HashMap<String, crate::session::store::PersistedSessionSummary> {
    if cache.is_none() {
        let map = inner
            .sessions
            .descendant_summaries(root_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|summary| (summary.info.id.clone(), summary))
            .collect();
        *cache = Some(map);
    }
    cache.as_ref().expect("后代摘要映射已初始化")
}

#[cfg(test)]
pub(super) async fn reconcile_members(inner: &Arc<CoreInner>, state: &mut State) {
    let mut cache = None;
    reconcile_members_with_summaries(inner, state, &mut cache).await;
}

/// 只读对账未完工活跃工蜂的真实运行态：若子代理已 `Failed` 而名册未反映（如历史快照被洗白），
/// 补齐 `Stopped`、`suspended` 与脱敏原因并刷新脉搏计数。
async fn reconcile_members_with_summaries(
    inner: &Arc<CoreInner>,
    state: &mut State,
    cached_descendants: &mut Option<
        std::collections::HashMap<String, crate::session::store::PersistedSessionSummary>,
    >,
) {
    let failed_agents: std::collections::HashMap<String, Option<String>> = {
        let agents = inner.agents.lock().await;
        state
            .view
            .members
            .iter()
            .filter_map(|m| {
                let id = m.session_id.as_ref()?;
                if !m.kind.is_some_and(|k| !k.auxiliary()) || !active(m) || m.done {
                    return None;
                }
                // 运行中的成员由 after_child 将停工和协调者唤醒一起提交。
                // 此时注册表可能已标记失败，抢先改写名册会短暂误报整群空闲。
                if m.status == SwarmStatus::Working && !m.suspended {
                    return None;
                }
                let rt = agents.items.get(id)?;
                (rt.info.status == moc_protocol::methods::AgentStatus::Failed)
                    .then(|| (id.clone(), rt.info.last_message.clone()))
            })
            .collect()
    };

    let mut pulse_dirty = false;
    let mut cold_candidates = Vec::new();
    for (idx, m) in state.view.members.iter_mut().enumerate() {
        if let Some(id) = &m.session_id
            && m.kind.is_some_and(|k| !k.auxiliary())
            && active(m)
            && !m.done
        {
            if let Some(last_message) = failed_agents.get(id) {
                if m.status != SwarmStatus::Stopped || !m.suspended || m.reason.is_none() {
                    m.status = SwarmStatus::Stopped;
                    m.suspended = true;
                    if m.reason.is_none() {
                        m.reason = last_message.as_deref().map(crate::service::export::redact);
                    }
                    pulse_dirty = true;
                }
            } else if m.status != SwarmStatus::Working && !m.suspended {
                if let Some(record) = inner.sessions.get_loaded(id) {
                    let session_state = record.state.lock().await;
                    if matches!(
                        session_state.last_finish_reason.as_ref(),
                        Some(moc_llm::FinishReason::Other(kind)) if kind == "error"
                    ) {
                        m.status = SwarmStatus::Stopped;
                        m.suspended = true;
                        pulse_dirty = true;
                    }
                } else {
                    cold_candidates.push((idx, id.clone()));
                }
            }
        }
    }
    if !cold_candidates.is_empty() {
        let summaries =
            load_descendant_summary_map(inner, &state.view.summary.root_id, cached_descendants)
                .await;
        for (idx, id) in cold_candidates {
            if let Some(summary) = summaries.get(&id)
                && matches!(
                    summary.last_finish_reason.as_ref(),
                    Some(moc_llm::FinishReason::Other(kind)) if kind == "error"
                )
            {
                let m = &mut state.view.members[idx];
                m.status = SwarmStatus::Stopped;
                m.suspended = true;
                pulse_dirty = true;
            }
        }
    }
    if pulse_dirty {
        state.refresh_pulse();
    }
}

/// 兼容历史日志快照：从最早帖子起回填存活工蜂的已完成态，并识别协调者定向点名重置，
/// 避免被 `view.decisions` 的 64 条展示上限截断。
pub(super) fn backfill_done(state: &mut State, posts: &[super::board::Post]) {
    if !state
        .view
        .members
        .iter()
        .any(|m| active(m) && m.kind.is_some_and(|k| !k.auxiliary()) && !m.done)
    {
        return;
    }
    let mut done_by_member = std::collections::HashMap::<&str, bool>::new();
    for post in posts {
        let m = &post.message;
        if m.control || is_brief_post(m) {
            continue;
        }
        let is_monitor = state
            .view
            .members
            .iter()
            .any(|mem| mem.name == m.author && mem.kind == Some(SwarmKind::Monitor));
        if !is_monitor && !m.broadcast {
            for recipient in &m.recipients {
                done_by_member.insert(recipient.as_str(), false);
            }
        }
        if let Some(tag) = leading_evidence_tag(&m.text) {
            if tag == "[done]" {
                done_by_member.insert(m.author.as_str(), true);
            } else if matches!(tag, "[blocked]" | "[risk]") {
                done_by_member.insert(m.author.as_str(), false);
            }
        }
    }
    for m in &mut state.view.members {
        if active(m)
            && m.kind.is_some_and(|k| !k.auxiliary())
            && !m.done
            && done_by_member
                .get(m.name.as_str())
                .copied()
                .unwrap_or(false)
        {
            m.done = true;
        }
    }
}

/// 将子代理工具进度摘要整理为自然可读的蜂群实时活动短语，屏蔽已无意义的 `swarm_wait`。
pub(super) fn format_swarm_activity(summary: &str) -> Option<String> {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (tool, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let rest = rest.trim();
    let label = match tool {
        "swarm_wait" => return None,
        "read_board" => "Reading the board".to_owned(),
        "post_message" => "Posting to the board".to_owned(),
        "bash" => {
            if rest.is_empty() {
                "Running command".to_owned()
            } else {
                rest.to_owned()
            }
        }
        "execute" => {
            if rest.is_empty() {
                "Running script".to_owned()
            } else {
                rest.to_owned()
            }
        }
        "read" | "edit" | "write" if !rest.is_empty() => {
            let verb = match tool {
                "read" => "Read",
                "edit" => "Edit",
                _ => "Write",
            };
            let target = rest
                .rsplit(['/', '\\'])
                .find(|seg| !seg.is_empty())
                .unwrap_or(rest);
            format!("{verb} {target}")
        }
        "find" if !rest.is_empty() => format!("Find {rest}"),
        "grep" if !rest.is_empty() => format!("Search {rest}"),
        _ => trimmed.to_owned(),
    };
    Some(label)
}

pub(crate) async fn messages(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    q: SwarmMessagesParams,
) -> Result<SwarmMessagesResult, RpcError> {
    check_frontend(ctx)?;
    let summary = summary(inner, &q.session_id)
        .await
        .ok_or_else(|| to_rpc(stale()))?;
    let tx = Tx::open(inner, &summary.root_id).await.map_err(to_rpc)?;
    if q.swarm_id != summary.swarm_id || tx.state.view.summary.swarm_id != q.swarm_id {
        return Err(to_rpc(stale()));
    }
    let mut page = tx.messages(&q, None, 4 * 1024 * 1024);
    if let Some(options) = q.export {
        let frames = super::replay::frames(&tx, &options);
        drop(tx);
        page.messages.clear();
        page.gif = Some(
            moc_shared::task::spawn_blocking(move || super::replay::encode(frames, &options))
                .await
                .map_err(|e| invalid_params(e.to_string()))?
                .map_err(to_rpc)?,
        );
    } else if q.screenshots
        && q.seq.is_some()
        && let Some(post) = page.messages.first()
    {
        use base64::Engine;
        let id = tx
            .state
            .view
            .members
            .iter()
            .find(|m| m.name == post.author)
            .and_then(|m| m.session_id.clone())
            .ok_or_else(|| to_rpc(stale()))?;
        drop(tx);
        let uri = post.screenshot.as_deref().ok_or_else(|| to_rpc(stale()))?;
        let path = resolve_member_screenshot(inner, &id, uri)
            .await
            .map_err(to_rpc)?;
        let media = match path.extension().and_then(|ext| ext.to_str()) {
            Some("jpg" | "jpeg") => "jpeg",
            Some("webp") => "webp",
            Some("gif") => "gif",
            _ => "png",
        };
        let bytes = tokio::fs::read(path).await.map_err(|e| to_rpc(e.into()))?;
        page.preview = Some(format!(
            "data:image/{media};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ));
    }
    Ok(page)
}

const MAX_SCREENSHOT_PREVIEW_BYTES: u64 = 8 * 1024 * 1024;

async fn resolve_member_screenshot(
    inner: &Arc<CoreInner>,
    author_session_id: &str,
    uri: &str,
) -> Result<std::path::PathBuf, CoreError> {
    let author = inner.sessions.get(author_session_id).await?;
    let path = super::tools::screenshot(&author.paths, uri).await?;
    if tokio::fs::metadata(&path).await?.len() > MAX_SCREENSHOT_PREVIEW_BYTES {
        return Err(invalid("Image exceeds the 8 MiB preview limit."));
    }
    Ok(path)
}

/// 校验并定位蜂群指定帖子的截图本地路径（只读，不推进已读游标）。
pub(crate) async fn screenshot_path(
    inner: &Arc<CoreInner>,
    session_id: &str,
    swarm_id: &str,
    seq: u64,
) -> Result<std::path::PathBuf, CoreError> {
    if seq == 0 {
        return Err(stale());
    }
    let summary = summary(inner, session_id).await.ok_or_else(stale)?;
    let tx = Tx::open(inner, &summary.root_id).await?;
    if swarm_id != summary.swarm_id || tx.state.view.summary.swarm_id != swarm_id {
        return Err(stale());
    }
    let post = tx.store.post_by_seq(seq).ok_or_else(stale)?;
    let uri = post
        .message
        .screenshot
        .as_deref()
        .ok_or_else(stale)?
        .to_owned();
    let author_session_id = tx
        .state
        .view
        .members
        .iter()
        .find(|m| m.name == post.message.author)
        .and_then(|m| m.session_id.clone())
        .ok_or_else(stale)?;
    drop(tx);
    resolve_member_screenshot(inner, &author_session_id, &uri).await
}

pub(crate) async fn control(
    inner: &Arc<CoreInner>,
    ctx: &RequestContext,
    p: SwarmControlParams,
) -> Result<SwarmViewResult, RpcError> {
    controller(inner, ctx, &p.session_id)?;
    let record = inner.sessions.get(&p.session_id).await.map_err(to_rpc)?;
    if record.state.lock().await.session.is_subagent() {
        return Err(to_rpc(stale()));
    }
    inner
        .sessions
        .ensure_write_lease(&p.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(to_rpc)?;
    let caps =
        inner.capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
    let _epoch = inner.config_epoch.read().await;
    let mut tx = Tx::open(inner, &p.session_id).await.map_err(to_rpc)?;
    let summary = &tx.state.view.summary;
    if summary.swarm_id != p.swarm_id
        || summary.version != p.version
        || summary.phase == SwarmPhase::Off
        || inner.is_hibernating(&tx.root)
        || inner.shutdown.is_cancelled()
    {
        return Err(to_rpc(stale()));
    }
    if let SwarmAction::Batch {
        names,
        model,
        resume,
    } = &p.action
    {
        tx.batch(names, model.as_deref(), *resume, caps)
            .await
            .map_err(to_rpc)?;
        tx.state.view.summary.version += 1;
        tx.commit().await.map_err(to_rpc)?;
        return view(inner, ctx, &p.session_id).await;
    }
    tx.project_recovery();
    let exiting = matches!(p.action, SwarmAction::Off | SwarmAction::Cancel);
    if !exiting && tx.state.view.summary.paused {
        return Err(to_rpc(invalid(moc_i18n::t!("core.swarm.paused"))));
    }
    let phase = tx.state.view.summary.phase;
    let pending = phase == SwarmPhase::Pending;
    if !exiting && phase == SwarmPhase::Planning {
        return Err(to_rpc(stale()));
    }
    let cwd = record.state.lock().await.session.cwd.clone();
    // 无论模型配置当前是否有效，用户都必须能撤销草案或退出。
    let config = || inner.project_config(Path::new(&cwd)).map_err(to_rpc);
    tx.arm(caps);
    let mut stop = Vec::new();
    let mut retire = Vec::new();
    let mut pause_ids = Vec::new();
    let mut hibernate_guard = None;
    let cancel_root = exiting && tx.store.running.contains(&p.session_id);
    tx.state.view.error = None;
    match p.action {
        SwarmAction::Approve if pending => {
            if let Err(error) = tx.launch(Some(false)).await {
                // 启动校验失败不提交部分名册；仍保留可修正的同一份草案。
                drop(tx);
                scheduler::approval_error(inner, &p.session_id, &p.swarm_id, p.version, &error)
                    .await;
                return Err(to_rpc(error));
            }
        }
        SwarmAction::Revise { feedback } if pending => {
            tx.state.view.summary.phase = SwarmPhase::Planning;
            let lead = tx.state.member_mut(COORDINATOR).map_err(to_rpc)?;
            lead.status = SwarmStatus::Waiting;
            lead.suspended = false;
            lead.reason = None;
            let mut dropped = Vec::new();
            tx.state.view.members.retain(|m| {
                let keep = m.kind.is_none() || m.session_id.is_some();
                if !keep {
                    dropped.push(m.name.clone());
                }
                keep
            });
            for name in dropped {
                tx.state.overrides.remove(&name);
            }
            tx.state
                .workspaces
                .retain(|_, task| task.stage != super::workspace::Stage::Queued);
            tx.state.view.group_summaries.clear();
            tx.state.view.warnings.clear();
            tx.store.submitted_by = None;
            tx.state.mail.insert(
                COORDINATOR.into(),
                Delivery::Task(format!(
                    "Revise the proposed roster and submit a new draft. User feedback: {feedback}"
                )),
            );
        }
        SwarmAction::Cancel | SwarmAction::Off => {
            if matches!(p.action, SwarmAction::Cancel)
                && !matches!(
                    tx.state.view.summary.phase,
                    SwarmPhase::Planning | SwarmPhase::Pending
                )
            {
                return Err(to_rpc(stale()));
            }
            tx.state.view.summary.phase = SwarmPhase::Off;
            tx.state.view.summary.paused = false;
            tx.state.mail.clear();
            tx.state.delivering.clear();
            tx.store.submitted_by = None;
            tx.store.recovering.clear();
            for m in tx.state.view.members.iter_mut().filter(|m| active(m)) {
                let archive_failure = m.kind.is_some()
                    && (m.suspended || (m.status == SwarmStatus::Stopped && !m.done));
                m.status = SwarmStatus::Stopped;
                m.suspended = false;
                if m.kind.is_some() {
                    if archive_failure {
                        retire.extend(m.session_id.clone());
                    } else {
                        stop.extend(m.session_id.clone());
                    }
                }
            }
            tx.control_post(COORDINATOR, "off".into());
        }
        SwarmAction::Model { name, model } => {
            let (unlaunched, had_proposal) = {
                let m = tx.state.member(&name).map_err(to_rpc)?;
                (m.session_id.is_none(), m.proposed_model.is_some())
            };
            tx.state
                .select(config()?.as_ref(), &name, &model, true)
                .map_err(to_rpc)?;
            tx.switch_idle(&name).await.map_err(to_rpc)?;
            if unlaunched
                && had_proposal
                && matches!(phase, SwarmPhase::Running | SwarmPhase::Complete)
            {
                tx.launch(None).await.map_err(to_rpc)?;
            }
        }
        SwarmAction::KindModel { kind, model } => {
            tx.state
                .set_kind_model(config()?.as_ref(), kind, &model)
                .map_err(to_rpc)?;
        }
        SwarmAction::DecideModel { name, accept } => {
            let (model, unlaunched) = {
                let m = tx.state.member_mut(&name).map_err(to_rpc)?;
                let model = m.proposed_model.take().ok_or_else(|| to_rpc(stale()))?;
                (model, m.session_id.is_none())
            };
            if accept {
                tx.state
                    .select(config()?.as_ref(), &name, &model, true)
                    .map_err(to_rpc)?;
                tx.switch_idle(&name).await.map_err(to_rpc)?;
            }
            if unlaunched && matches!(phase, SwarmPhase::Running | SwarmPhase::Complete) {
                tx.launch(None).await.map_err(to_rpc)?;
            }
        }
        SwarmAction::BatchPause { names } if !pending => {
            pause_ids = tx.batch_pause(&names).map_err(to_rpc)?;
            if !pause_ids.is_empty() {
                hibernate_guard = Some(crate::service::pause::HibernateGuard::enter(
                    inner,
                    pause_ids.clone(),
                ));
            }
        }
        SwarmAction::BatchKill { names } if !pending => {
            retire = tx.batch_kill(&names).map_err(to_rpc)?;
            for name in &names {
                tx.control_post(COORDINATOR, format!("kill {name}"));
            }
        }
        SwarmAction::Kill { name } if !pending => {
            retire = tx.state.kill_exact(COORDINATOR, &name).map_err(to_rpc)?;
            for id in &retire {
                tx.store.recovering.remove(id);
            }
            tx.control_post(COORDINATOR, format!("kill {name}"));
        }
        _ => return Err(to_rpc(stale())),
    }
    tx.state.view.summary.version += 1;
    tx.commit().await.map_err(to_rpc)?;
    if cancel_root {
        inner.operations.cancel_main(&p.session_id, None);
        inner.interactions.cancel_all_for_session(&p.session_id);
    }
    scheduler::cancel_sessions(inner, &stop).await;
    scheduler::retire_sessions(inner, &p.session_id, &retire).await;
    if !pause_ids.is_empty() {
        scheduler::pause_sessions(inner, &p.session_id, &pause_ids)
            .await
            .map_err(to_rpc)?;
        drop(hibernate_guard);
    }
    view(inner, ctx, &p.session_id).await
}
