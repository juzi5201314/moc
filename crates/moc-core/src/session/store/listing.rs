//! 会话列表的轻量投影：每个 zstd 帧只暂存最终元数据，校验通过后提交。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use moc_llm::FinishReason;
use moc_protocol::{
    GrillIntensity, PlanStatus, SessionAutonomy, SessionEngine, SessionInfo, SessionPermission,
    SessionSwarmStatus, SuspendReasonKind, SwarmPhase, SwarmPulse,
};

use super::super::entries::{Entry, PersistedEngine};
use super::super::log::{self, LineVisitor, Policy};
use super::super::state::{ModelUsage, SessionUsageSnapshot};
use crate::error::CoreError;

/// 冷扫描单条会话的可缓存元信息。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::session) struct CachedListing {
    pub info: SessionInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finish_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<SuspendReasonKind>,
    #[serde(default)]
    pub has_message: bool,
    #[serde(default)]
    pub pending_delivery: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired_actor: bool,
    #[serde(default, skip_serializing_if = "SessionUsageSnapshot::is_empty")]
    pub usage: SessionUsageSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SessionSwarmStatus>,
    /// 仅复用本进程严格校验过的行位置，不把正文或外部索引写入列表缓存。
    #[serde(skip)]
    pub agent_message: Option<Option<log::LinePosition>>,
}

#[derive(serde::Deserialize)]
struct DeliveryMeta {
    kind: String,
    route: Option<crate::session::entries::DeliveryRoute>,
}

pub(super) fn read_session_info_sync(
    path: &Path,
) -> Result<Option<(CachedListing, bool)>, CoreError> {
    let mut listing = Listing {
        path,
        info: None,
        header_seen: false,
        skip: false,
        has_message: false,
        deliveries: Default::default(),
        retired_actor: false,
        last_finish_reason: None,
        last_finish_at_ms: None,
        suspend_reason: None,
        usage: SessionUsageSnapshot::default(),
        active_swarm: None,
        strict_chain_ok: true,
        last_entry_id: None,
        last_assistant: None,
        assistant_remaining: 0,
        pending: Pending::default(),
        submitted_plans: HashSet::new(),
    };
    log::visit_lines(path, Policy::SkipFrame, &mut listing)?;
    Ok(listing.info.map(|info| {
        let swarm = listing
            .active_swarm
            .and_then(|(swarm_id, revision, mut status)| {
                if status.phase == SwarmPhase::Running
                    && !status.paused
                    && status.pulse.workers.is_none()
                    && status.pulse.members > 1
                    && status.pulse.working == 0
                    && status.pulse.queued == 0
                    && status.pulse.interrupted == 0
                {
                    let sidecar = path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(&info.id);
                    status.pulse.workers =
                        crate::swarm::cold_active_workers(&sidecar, &swarm_id, revision);
                }
                crate::service::events::normalize_swarm_status(status)
            });
        (
            CachedListing {
                info,
                last_finish_reason: listing.last_finish_reason,
                last_finish_at_ms: listing.last_finish_at_ms,
                suspend_reason: listing.suspend_reason,
                has_message: listing.has_message,
                pending_delivery: !listing.deliveries.is_empty(),
                retired_actor: listing.retired_actor,
                usage: listing.usage,
                swarm,
                agent_message: listing.strict_chain_ok.then_some(listing.last_assistant),
            },
            listing.has_message,
        )
    }))
}

/// 忽略大消息字段，不构造正文、工具参数或思维链的对象树。
#[derive(serde::Deserialize)]
struct Metadata {
    #[serde(default)]
    turn: Option<DeliveryMeta>,
    #[serde(default)]
    candidate: Option<String>,
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    at_ms: u64,
    title: Option<String>,
    model: Option<String>,
    #[serde(default, alias = "mode")]
    engine: Option<PersistedEngine>,
    #[serde(default)]
    autonomy: Option<SessionAutonomy>,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    plan_active: Option<bool>,
    #[serde(default)]
    intensity: Option<GrillIntensity>,
    #[serde(default)]
    permission: Option<SessionPermission>,
    #[serde(default)]
    message: Option<MessageMeta>,
    #[serde(default)]
    tool: Option<ToolMeta>,
    #[serde(default)]
    bash: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    agent: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    reminder: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    job_notice: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    swarm_wake: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    finish_reason: Option<FinishReason>,
    #[serde(default)]
    reason: Option<SuspendReasonKind>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    status: Option<PlanStatus>,
    #[serde(default)]
    usage: Option<moc_llm::Usage>,
    #[serde(default)]
    active_ms: Option<u64>,
    #[serde(default)]
    ttft_ms: Option<u64>,
    #[serde(default)]
    outcome: Option<crate::service::CallOutcome>,
    #[serde(default)]
    commit: Option<SwarmCommitMeta>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    worktree: Option<moc_protocol::SessionWorktreeMeta>,
}

#[derive(serde::Deserialize)]
struct MessageMeta {
    role: moc_llm::Role,
}

#[derive(serde::Deserialize)]
struct ToolMeta {
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(serde::Deserialize)]
struct SwarmCommitMeta {
    summary: SwarmSummaryMeta,
}

#[derive(serde::Deserialize)]
struct SwarmSummaryMeta {
    swarm_id: String,
    root_id: String,
    #[serde(default)]
    revision: u64,
    phase: SwarmPhase,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    pulse: SwarmPulse,
}

/// 帧大小与消息数量无关：每个字段只保留本帧最后一次变化，不复制已提交的 SessionInfo。
#[derive(Default)]
struct Pending {
    deliveries: Vec<(String, Option<crate::session::entries::DeliveryRoute>, bool)>,
    header_seen: bool,
    header: Option<SessionInfo>,
    header_id: Option<String>,
    retired_actor: bool,
    swarm_member: Option<crate::swarm::MemberRef>,
    skip: bool,
    has_message: bool,
    updated_at_ms: Option<u64>,
    title: Option<String>,
    model: Option<String>,
    engine: Option<(SessionEngine, bool)>,
    autonomy: Option<SessionAutonomy>,
    plan_active: Option<bool>,
    grill: Option<GrillIntensity>,
    permission: Option<SessionPermission>,
    worktree_update: Option<(String, Option<moc_protocol::SessionWorktreeMeta>)>,
    engine_locked: bool,
    plan_submitted: HashMap<String, bool>,
    archive_plans: bool,
    /// 本帧内 `last_finish_reason` 的最后一次变化：`Some(None)` 表示新轮开始清空了旧终态。
    last_finish_reason: Option<Option<FinishReason>>,
    /// 本帧内 `last_finish_at_ms` 的最后一次变化，与 `last_finish_reason` 同步更新。
    last_finish_at_ms: Option<Option<u64>>,
    /// 本帧内 `suspend_reason` 的最后一次变化：`Some(None)` 表示新轮开始或重置清空了旧挂起原因。
    suspend_reason: Option<Option<SuspendReasonKind>>,
    tool_ms: u64,
    model_usage: BTreeMap<String, ModelUsage>,
    swarm_usage: BTreeMap<String, ModelUsage>,
    /// 本帧内发生过重置或切到新蜂群 ID 时置位，提交时以 `swarm_usage` 覆盖而非合并旧值。
    swarm_reset: bool,
    /// 本帧内激活蜂群的最新投影：`None` 表示未变更，`Some(None)` 表示已重置。
    swarm_state: Option<Option<(String, u64, SessionSwarmStatus)>>,
    chain_broken: bool,
    last_entry_id: Option<String>,
    assistant_state: Option<(Option<log::LinePosition>, usize)>,
}

struct Listing<'path> {
    deliveries: std::collections::HashMap<String, crate::session::entries::DeliveryRoute>,
    path: &'path Path,
    info: Option<SessionInfo>,
    header_seen: bool,
    skip: bool,
    has_message: bool,
    retired_actor: bool,
    last_finish_reason: Option<FinishReason>,
    last_finish_at_ms: Option<u64>,
    suspend_reason: Option<SuspendReasonKind>,
    usage: SessionUsageSnapshot,
    active_swarm: Option<(String, u64, SessionSwarmStatus)>,
    strict_chain_ok: bool,
    last_entry_id: Option<String>,
    last_assistant: Option<log::LinePosition>,
    assistant_remaining: usize,
    pending: Pending,
    submitted_plans: HashSet<String>,
}

impl LineVisitor for Listing<'_> {
    fn line(&mut self, line: &[u8], position: log::LinePosition) -> Result<(), CoreError> {
        if !self.header_seen && !self.pending.header_seen {
            self.pending.header_seen = true;
            let header: Entry = serde_json::from_slice(line)
                .map_err(|error| CoreError::Session(format!("{}：{error}", self.path.display())))?;
            self.pending.header = header.session_info(None);
            self.pending.header_id = Some(header.id().to_owned());
            match &header {
                Entry::Header { version, agent, .. } => {
                    if *version != 1 {
                        self.pending.chain_broken = true;
                    }
                    if let Some(agent) = agent {
                        self.pending.retired_actor = agent.retired_actor();
                        self.pending.swarm_member = agent.swarm.clone();
                    }
                }
                _ => {
                    self.pending.chain_broken = true;
                }
            }
            self.pending.skip = self.pending.header.is_none();
            if self.pending.skip {
                self.pending.chain_broken = true;
            }
            return Ok(());
        }
        if self.skip || self.pending.skip {
            return Ok(());
        }
        let metadata: Metadata = match serde_json::from_slice(line) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 明文的坏记录仍按有内容处理；压缩帧损坏则在 finish_frame 整体丢弃。
                self.pending.has_message = true;
                self.pending.chain_broken = true;
                tracing::warn!(path = %self.path.display(), %error, "跳过损坏的 transcript 记录");
                return Ok(());
            }
        };
        let candidate = metadata
            .turn
            .as_ref()
            .filter(|turn| turn.kind == "candidate");
        if let Some(route) = candidate.and_then(|turn| turn.route)
            && let Some(id) = &metadata.id
        {
            self.pending
                .deliveries
                .push((id.clone(), Some(route), false));
        } else if let Some(id) = metadata.candidate {
            self.pending
                .deliveries
                .push((id, None, metadata.acknowledged));
            if !metadata.acknowledged {
                self.pending.last_finish_reason = Some(Some(FinishReason::Stop));
                self.pending.last_finish_at_ms = Some(Some(metadata.at_ms));
            }
        }
        if self.strict_chain_ok && !self.pending.chain_broken {
            let expected_parent = self
                .pending
                .last_entry_id
                .as_deref()
                .or(self.pending.header_id.as_deref())
                .or(self.last_entry_id.as_deref());
            match (expected_parent, metadata.id, metadata.parent_id) {
                (Some(prev), Some(id), Some(parent_id)) if !id.is_empty() && parent_id == prev => {
                    self.pending.last_entry_id = Some(id);
                    let state = self
                        .pending
                        .assistant_state
                        .get_or_insert((self.last_assistant, self.assistant_remaining));
                    match metadata.kind.as_str() {
                        "message" => match &metadata.message {
                            Some(message) if message.role == moc_llm::Role::Assistant => {
                                *state = (Some(position), super::AGENT_MESSAGE_WINDOW);
                            }
                            Some(_) => {
                                if state.1 > 0 {
                                    state.1 -= 1;
                                    if state.1 == 0 {
                                        state.0 = None;
                                    }
                                }
                            }
                            None => {
                                self.pending.chain_broken = true;
                            }
                        },
                        "compaction" => {
                            if state.1 > 0 {
                                state.1 -= 1;
                                if state.1 == 0 {
                                    state.0 = None;
                                }
                            }
                        }
                        "header" => {
                            self.pending.chain_broken = true;
                        }
                        _ => {}
                    }
                }
                _ => {
                    self.pending.chain_broken = true;
                }
            }
        }
        self.pending.updated_at_ms = Some(metadata.at_ms);
        match metadata.kind.as_str() {
            "title_change" => {
                if let Some(title) = metadata.title {
                    self.pending.title = Some(title);
                }
            }
            "model_change" => {
                if let Some(model) = metadata.model {
                    self.pending.model = Some(model);
                }
            }
            "mode_change" | "engine_change" => {
                if let Some(engine) = metadata.engine {
                    let plan_active = metadata
                        .plan_active
                        .unwrap_or_else(|| engine.legacy_enters_plan());
                    self.pending.engine = Some((engine.engine(), plan_active));
                    // 后来的 engine_change 覆盖此前 plan_mode 的投影。
                    self.pending.plan_active = None;
                    if !plan_active {
                        self.pending.grill = Some(GrillIntensity::Off);
                        self.pending.archive_plans = true;
                        self.pending.plan_submitted.clear();
                    }
                }
            }
            "autonomy_change" => {
                if let Some(autonomy) = metadata.autonomy {
                    self.pending.autonomy = Some(autonomy);
                }
            }
            "plan_mode" => {
                if let Some(active) = metadata.active {
                    self.pending.plan_active = Some(active);
                    if !active {
                        self.pending.grill = Some(GrillIntensity::Off);
                        self.pending.archive_plans = true;
                        self.pending.plan_submitted.clear();
                    }
                }
            }
            "grill_change" => {
                if let Some(intensity) = metadata.intensity {
                    self.pending.grill = Some(intensity);
                }
            }
            "permission_change" => {
                if let Some(permission) = metadata.permission {
                    self.pending.permission = Some(permission);
                }
            }
            "plan" => {
                if let (Some(plan_id), Some(status)) = (metadata.plan_id, metadata.status) {
                    self.pending
                        .plan_submitted
                        .insert(plan_id, status == PlanStatus::Submitted);
                }
            }
            "plan_feedback" => {
                if let Some(plan_id) = metadata.plan_id {
                    self.pending.plan_submitted.insert(plan_id, false);
                }
            }
            "message" => {
                self.pending.has_message = true;
                if metadata.bash.is_none()
                    && let Some(duration_ms) = metadata.tool.and_then(|tool| tool.duration_ms)
                {
                    self.pending.tool_ms = self.pending.tool_ms.saturating_add(duration_ms);
                }
                if let Some(message) = metadata.message {
                    if (message.role == moc_llm::Role::User
                        && metadata.bash.is_none()
                        && metadata.reminder.is_none())
                        || metadata.swarm_wake.is_some()
                    {
                        if metadata.agent.is_none() {
                            self.pending.engine_locked = true;
                        }
                        self.pending.last_finish_reason = Some(None);
                        self.pending.last_finish_at_ms = Some(None);
                        self.pending.suspend_reason = Some(None);
                    } else if metadata.job_notice.is_some()
                        || (message.role == moc_llm::Role::Tool
                            && metadata.finish_reason != Some(FinishReason::Stop))
                    {
                        self.pending.last_finish_reason = Some(None);
                        self.pending.last_finish_at_ms = Some(None);
                        self.pending.suspend_reason = Some(None);
                    }
                }
                if let Some(reason) = metadata.finish_reason {
                    if reason == FinishReason::ToolCalls {
                        self.pending.last_finish_reason = Some(None);
                        self.pending.last_finish_at_ms = Some(None);
                        self.pending.suspend_reason = Some(None);
                    } else {
                        self.pending.last_finish_reason = Some(Some(reason));
                        self.pending.last_finish_at_ms = Some(Some(metadata.at_ms));
                    }
                }
                if candidate.is_some() {
                    self.pending.last_finish_reason = Some(None);
                    self.pending.last_finish_at_ms = Some(None);
                }
            }
            "usage" => {
                if let (Some(model), Some(usage), Some(active_ms)) =
                    (metadata.model, metadata.usage, metadata.active_ms)
                {
                    let request = ModelUsage::from_entry(
                        usage,
                        active_ms,
                        metadata.ttft_ms,
                        metadata.outcome.as_ref(),
                    );
                    self.pending
                        .model_usage
                        .entry(model.clone())
                        .or_default()
                        .merge(&request);
                    let active_swarm = match &self.pending.swarm_state {
                        Some(state) => state.as_ref(),
                        None => self.active_swarm.as_ref(),
                    };
                    if active_swarm.is_some_and(|(_, _, status)| status.phase != SwarmPhase::Off) {
                        self.pending
                            .swarm_usage
                            .entry(model)
                            .or_default()
                            .merge(&request);
                    }
                }
            }
            "swarm_commit" => {
                let session_id = self
                    .pending
                    .header
                    .as_ref()
                    .or(self.info.as_ref())
                    .map(|info| info.id.as_str());
                if let Some(commit) = metadata.commit
                    && Some(commit.summary.root_id.as_str()) == session_id
                {
                    let current_id = match &self.pending.swarm_state {
                        Some(state) => state.as_ref().map(|(id, _, _)| id.as_str()),
                        None => self.active_swarm.as_ref().map(|(id, _, _)| id.as_str()),
                    };
                    if current_id != Some(commit.summary.swarm_id.as_str()) {
                        self.pending.swarm_usage.clear();
                        self.pending.swarm_reset = true;
                    }
                    self.pending.swarm_state = Some(Some((
                        commit.summary.swarm_id,
                        commit.summary.revision,
                        SessionSwarmStatus {
                            phase: commit.summary.phase,
                            paused: commit.summary.paused,
                            pulse: commit.summary.pulse,
                        },
                    )));
                }
            }
            "session_suspend" => {
                if let Some(reason) = metadata.reason {
                    self.pending.suspend_reason = Some(Some(reason));
                }
            }
            "reset_boundary" => {
                self.pending.last_finish_reason = Some(None);
                self.pending.last_finish_at_ms = Some(None);
                self.pending.suspend_reason = Some(None);
                self.pending.swarm_usage.clear();
                self.pending.swarm_reset = true;
                self.pending.swarm_state = Some(None);
            }
            "worktree_change" => {
                if let Some(cwd) = metadata.cwd {
                    self.pending.worktree_update = Some((cwd, metadata.worktree));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish_frame(&mut self, valid: bool) {
        let pending = std::mem::take(&mut self.pending);
        if !valid {
            self.strict_chain_ok = false;
            return;
        }
        if pending.header_seen {
            self.header_seen = true;
            self.info = pending.header;
            self.retired_actor = pending.retired_actor;
            self.usage.swarm_member = pending.swarm_member;
            self.skip = pending.skip;
            if let Some(id) = pending.header_id {
                self.last_entry_id = Some(id);
            }
        }
        if pending.chain_broken {
            self.strict_chain_ok = false;
        } else if self.strict_chain_ok {
            if let Some(id) = pending.last_entry_id {
                self.last_entry_id = Some(id);
            }
            if let Some((pos, rem)) = pending.assistant_state {
                self.last_assistant = pos;
                self.assistant_remaining = rem;
            }
        }
        self.has_message |= pending.has_message;
        for (id, route, ack) in pending.deliveries {
            if let Some(route) = route {
                self.deliveries.insert(id, route);
            } else if ack
                || self.deliveries.get(&id) == Some(&crate::session::entries::DeliveryRoute::Local)
            {
                self.deliveries.remove(&id);
            }
        }
        let Some(info) = self.info.as_mut() else {
            return;
        };
        if let Some(updated) = pending.updated_at_ms {
            info.updated_at_ms = updated;
        }
        if let Some(title) = pending.title {
            info.title = title;
        }
        if let Some(model) = pending.model {
            info.model = model;
        }
        if let Some((engine, plan_active)) = pending.engine {
            info.engine = engine;
            info.plan_active = plan_active;
        }
        if let Some(autonomy) = pending.autonomy {
            info.autonomy = autonomy;
        }
        if let Some(active) = pending.plan_active {
            info.plan_active = active;
        }
        if let Some((cwd, worktree)) = pending.worktree_update {
            info.cwd = cwd;
            info.worktree = worktree;
        }
        if let Some(grill) = pending.grill {
            info.grill = grill;
        }
        if !info.plan_active {
            info.grill = GrillIntensity::Off;
        }
        if let Some(permission) = pending.permission {
            info.permission = permission;
        }
        info.engine_locked |= pending.engine_locked;
        if pending.archive_plans {
            self.submitted_plans.clear();
        }
        if pending.archive_plans || !pending.plan_submitted.is_empty() {
            for (plan_id, submitted) in pending.plan_submitted {
                if submitted {
                    self.submitted_plans.insert(plan_id);
                } else {
                    self.submitted_plans.remove(&plan_id);
                }
            }
            info.pending_plans = self.submitted_plans.len() as u32;
        }
        if let Some(reason) = pending.last_finish_reason {
            self.last_finish_reason = reason;
        }
        if let Some(at_ms) = pending.last_finish_at_ms {
            self.last_finish_at_ms = at_ms;
        }
        if let Some(reason) = pending.suspend_reason {
            self.suspend_reason = reason;
        }
        if pending.tool_ms > 0 {
            self.usage.tool_ms = self.usage.tool_ms.saturating_add(pending.tool_ms);
        }
        for (model, delta) in pending.model_usage {
            self.usage
                .model_usage
                .entry(model)
                .or_default()
                .merge(&delta);
        }
        if pending.swarm_reset {
            self.usage.swarm_usage = pending.swarm_usage;
        } else {
            for (model, delta) in pending.swarm_usage {
                self.usage
                    .swarm_usage
                    .entry(model)
                    .or_default()
                    .merge(&delta);
            }
        }
        if let Some(state) = pending.swarm_state {
            self.active_swarm = state;
        }
    }
}
