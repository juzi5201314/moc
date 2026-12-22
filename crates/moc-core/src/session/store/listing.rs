//! 会话列表的轻量投影：每个 zstd 帧只暂存最终元数据，校验通过后提交。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use moc_llm::FinishReason;
use moc_protocol::{
    GrillIntensity, PlanStatus, SessionAutonomy, SessionEngine, SessionInfo, SessionPermission,
    SuspendReasonKind,
};

use super::super::entries::{Entry, PersistedEngine};
use super::super::log::{self, LineVisitor, Policy};
use crate::error::CoreError;

/// 冷扫描单条会话的可缓存元信息。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::session) struct CachedListing {
    pub info: SessionInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<SuspendReasonKind>,
    #[serde(default)]
    pub has_message: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired_actor: bool,
    /// 仅复用本进程严格校验过的行位置，不把正文或外部索引写入列表缓存。
    #[serde(skip)]
    pub agent_message: Option<Option<log::LinePosition>>,
}

pub(super) async fn read_session_info(
    path: &Path,
) -> Result<Option<(CachedListing, bool)>, CoreError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || read_session_info_sync(&path))
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
}

fn read_session_info_sync(path: &Path) -> Result<Option<(CachedListing, bool)>, CoreError> {
    let mut listing = Listing {
        path,
        info: None,
        header_seen: false,
        skip: false,
        has_message: false,
        retired_actor: false,
        last_finish_reason: None,
        suspend_reason: None,
        pending: Pending::default(),
        submitted_plans: HashSet::new(),
    };
    log::visit_lines(path, Policy::SkipFrame, &mut listing)?;
    Ok(listing.info.map(|info| {
        (
            CachedListing {
                info,
                last_finish_reason: listing.last_finish_reason,
                suspend_reason: listing.suspend_reason,
                has_message: listing.has_message,
                retired_actor: listing.retired_actor,
                agent_message: None,
            },
            listing.has_message,
        )
    }))
}

/// 忽略大消息字段，不构造正文、工具参数或思维链的对象树。
#[derive(serde::Deserialize)]
struct Metadata {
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
    bash: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    agent: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    reminder: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    finish_reason: Option<FinishReason>,
    #[serde(default)]
    reason: Option<SuspendReasonKind>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    status: Option<PlanStatus>,
}

#[derive(serde::Deserialize)]
struct MessageMeta {
    role: moc_llm::Role,
}

/// 帧大小与消息数量无关：每个字段只保留本帧最后一次变化，不复制已提交的 SessionInfo。
#[derive(Default)]
struct Pending {
    header_seen: bool,
    header: Option<SessionInfo>,
    retired_actor: bool,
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
    engine_locked: bool,
    plan_submitted: HashMap<String, bool>,
    /// 本帧内 `last_finish_reason` 的最后一次变化：`Some(None)` 表示新轮开始清空了旧终态。
    last_finish_reason: Option<Option<FinishReason>>,
    /// 本帧内 `suspend_reason` 的最后一次变化：`Some(None)` 表示新轮开始或重置清空了旧挂起原因。
    suspend_reason: Option<Option<SuspendReasonKind>>,
}

struct Listing<'path> {
    path: &'path Path,
    info: Option<SessionInfo>,
    header_seen: bool,
    skip: bool,
    has_message: bool,
    retired_actor: bool,
    last_finish_reason: Option<FinishReason>,
    suspend_reason: Option<SuspendReasonKind>,
    pending: Pending,
    submitted_plans: HashSet<String>,
}

impl LineVisitor for Listing<'_> {
    fn line(&mut self, line: &[u8], _: log::LinePosition) -> Result<(), CoreError> {
        if !self.header_seen && !self.pending.header_seen {
            self.pending.header_seen = true;
            let header: Entry = serde_json::from_slice(line)
                .map_err(|error| CoreError::Session(format!("{}：{error}", self.path.display())))?;
            self.pending.header = header.session_info(None);
            self.pending.retired_actor =
                matches!(header, Entry::Header { agent: Some(agent), .. } if agent.retired_actor());
            self.pending.skip = self.pending.header.is_none();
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
                tracing::warn!(path = %self.path.display(), %error, "跳过损坏的 transcript 记录");
                return Ok(());
            }
        };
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
                if let Some(message) = metadata.message {
                    if message.role == moc_llm::Role::User
                        && metadata.bash.is_none()
                        && metadata.reminder.is_none()
                    {
                        if metadata.agent.is_none() {
                            self.pending.engine_locked = true;
                        }
                        self.pending.last_finish_reason = Some(None);
                        self.pending.suspend_reason = Some(None);
                    } else if message.role == moc_llm::Role::Tool
                        && metadata.finish_reason != Some(FinishReason::Stop)
                    {
                        self.pending.last_finish_reason = Some(None);
                        self.pending.suspend_reason = Some(None);
                    }
                }
                if let Some(reason) = metadata.finish_reason {
                    if reason == FinishReason::ToolCalls {
                        self.pending.last_finish_reason = Some(None);
                        self.pending.suspend_reason = Some(None);
                    } else {
                        self.pending.last_finish_reason = Some(Some(reason));
                    }
                }
            }
            "session_suspend" => {
                if let Some(reason) = metadata.reason {
                    self.pending.suspend_reason = Some(Some(reason));
                }
            }
            "reset_boundary" => {
                self.pending.last_finish_reason = Some(None);
                self.pending.suspend_reason = Some(None);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish_frame(&mut self, valid: bool) {
        let pending = std::mem::take(&mut self.pending);
        if !valid {
            return;
        }
        if pending.header_seen {
            self.header_seen = true;
            self.info = pending.header;
            self.retired_actor = pending.retired_actor;
            self.skip = pending.skip;
        }
        self.has_message |= pending.has_message;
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
        if !pending.plan_submitted.is_empty() {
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
        if let Some(reason) = pending.suspend_reason {
            self.suspend_reason = reason;
        }
    }
}
