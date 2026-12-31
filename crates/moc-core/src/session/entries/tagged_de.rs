//! `PtcStateChange` 与 `Entry` 的零 `ContentDeserializer` 反序列化实现。
//!
//! `#[derive(Deserialize)]` 对 `#[serde(tag = "...")]` 会为全部可达嵌套 DTO 额外生成
//! 一整套 `serde::private::de::ContentDeserializer` 单态化代码（在 `moc-core` 中仍占
//! ~1.24 MB `.text`）。先解码为 `serde_json::Map<String, Value>` 再在非泛型函数里按标签
//! 分发，可直接复用既有 `serde_json::Value` 反序列化实现，保持线格式、别名、缺省值与
//! `deny_unknown_fields` 语义完全一致。

use serde::de::{self, DeserializeOwned};
use serde_json::{Map, Value};

use super::{Entry, PtcStateChange};

#[inline(never)]
fn deserialize_object_and_tag<'de, D: de::Deserializer<'de>>(
    deserializer: D,
    tag_key: &'static str,
) -> Result<(String, Map<String, Value>), D::Error> {
    let mut map = <Map<String, Value> as serde::Deserialize>::deserialize(deserializer)?;
    let Some(tag_value) = map.remove(tag_key) else {
        return Err(de::Error::missing_field(tag_key));
    };
    let Value::String(tag) = tag_value else {
        return Err(de::Error::custom(format!(
            "invalid type for tag field `{tag_key}`, expected string"
        )));
    };
    Ok((tag, map))
}

#[inline]
fn take_required<T: DeserializeOwned>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> serde_json::Result<T> {
    match map.remove(field) {
        Some(value) => serde_json::from_value(value),
        None => Err(de::Error::missing_field(field)),
    }
}

#[inline]
fn take_required_alias<T: DeserializeOwned>(
    map: &mut Map<String, Value>,
    primary: &'static str,
    alias: &'static str,
) -> serde_json::Result<T> {
    match (map.remove(primary), map.remove(alias)) {
        (Some(_), Some(_)) => Err(de::Error::duplicate_field(primary)),
        (Some(value), None) | (None, Some(value)) => serde_json::from_value(value),
        (None, None) => Err(de::Error::missing_field(primary)),
    }
}

#[inline]
fn take_default<T: DeserializeOwned + Default>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> serde_json::Result<T> {
    match map.remove(field) {
        Some(value) => serde_json::from_value(value),
        None => Ok(T::default()),
    }
}

#[inline(never)]
fn ensure_empty(
    map: &Map<String, Value>,
    expected: &'static [&'static str],
) -> serde_json::Result<()> {
    if let Some(unknown) = map.keys().next() {
        return Err(de::Error::unknown_field(unknown, expected));
    }
    Ok(())
}

#[inline(never)]
fn unknown_variant(tag: &str, expected: &'static [&'static str]) -> serde_json::Error {
    de::Error::unknown_variant(tag, expected)
}

#[inline(never)]
fn take_common(map: &mut Map<String, Value>) -> serde_json::Result<(String, Option<String>, u64)> {
    let id = take_required(map, "id")?;
    let parent_id = take_required(map, "parent_id")?;
    let at_ms = take_required(map, "at_ms")?;
    Ok((id, parent_id, at_ms))
}

impl<'de> serde::Deserialize<'de> for PtcStateChange {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (tag, map) = deserialize_object_and_tag(deserializer, "action")?;
        deserialize_ptc_state_change(&tag, map).map_err(de::Error::custom)
    }
}

#[inline(never)]
fn deserialize_ptc_state_change(
    tag: &str,
    mut map: Map<String, Value>,
) -> serde_json::Result<PtcStateChange> {
    const VARIANTS: &[&str] = &["put", "delete"];
    match tag {
        "put" => {
            let key = take_required(&mut map, "key")?;
            let value = take_required(&mut map, "value")?;
            ensure_empty(&map, &["key", "value"])?;
            Ok(PtcStateChange::Put { key, value })
        }
        "delete" => {
            let key = take_required(&mut map, "key")?;
            ensure_empty(&map, &["key"])?;
            Ok(PtcStateChange::Delete { key })
        }
        other => Err(unknown_variant(other, VARIANTS)),
    }
}

impl<'de> serde::Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (tag, map) = deserialize_object_and_tag(deserializer, "type")?;
        deserialize_entry(&tag, map).map_err(de::Error::custom)
    }
}

const ENTRY_VARIANTS: &[&str] = &[
    "header",
    "message",
    "swarm_commit",
    "goal_change",
    "compaction",
    "engine_change",
    "plan_mode",
    "grill_change",
    "grill_decisions",
    "workflow_activated",
    "autonomy_change",
    "permission_change",
    "model_change",
    "fast_mode_change",
    "title_change",
    "todos",
    "plan",
    "plan_review",
    "plan_activity",
    "boost",
    "turbo",
    "plan_feedback",
    "child_tool",
    "ptc_state",
    "usage",
    "clm_context",
    "reset_boundary",
    "reasoning_boundary",
    "media_boundary",
    "agent_yield",
    "agent_delivery",
    "fusion_anchor",
    "fusion_pending",
    "fusion_handoff",
    "session_suspend",
    "worktree_change",
    "degradation_notice",
    "degradation_dismiss",
];

#[inline(never)]
fn deserialize_entry(tag: &str, mut map: Map<String, Value>) -> serde_json::Result<Entry> {
    if !ENTRY_VARIANTS.contains(&tag) && tag != "mode_change" {
        return Err(unknown_variant(tag, ENTRY_VARIANTS));
    }
    let (id, parent_id, at_ms) = take_common(&mut map)?;
    match tag {
        "header" => {
            let version = take_required(&mut map, "version")?;
            let session_id = take_required(&mut map, "session_id")?;
            let cwd = take_required(&mut map, "cwd")?;
            let model = take_required(&mut map, "model")?;
            let engine = take_required_alias(&mut map, "engine", "mode")?;
            let permission = take_default(&mut map, "permission")?;
            let parent_session_id = take_required(&mut map, "parent_session_id")?;
            let forked_from = take_default(&mut map, "forked_from")?;
            let delegation_depth = take_default(&mut map, "delegation_depth")?;
            let agent = take_default(&mut map, "agent")?;
            let worktree = take_default(&mut map, "worktree")?;
            let title = take_required(&mut map, "title")?;
            let created_at_ms = take_required(&mut map, "created_at_ms")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "version",
                    "session_id",
                    "cwd",
                    "model",
                    "engine",
                    "permission",
                    "parent_session_id",
                    "forked_from",
                    "delegation_depth",
                    "agent",
                    "worktree",
                    "title",
                    "created_at_ms",
                ],
            )?;
            Ok(Entry::Header {
                id,
                parent_id,
                at_ms,
                version,
                session_id,
                cwd,
                model,
                engine,
                permission,
                parent_session_id,
                forked_from,
                delegation_depth,
                agent,
                worktree,
                title,
                created_at_ms,
            })
        }
        "worktree_change" => {
            let cwd = take_required(&mut map, "cwd")?;
            let worktree = take_default(&mut map, "worktree")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "cwd", "worktree"])?;
            Ok(Entry::WorktreeChange {
                id,
                parent_id,
                at_ms,
                cwd,
                worktree,
            })
        }
        "message" => {
            let message = take_required(&mut map, "message")?;
            let tool = take_default(&mut map, "tool")?;
            let recovery = take_default(&mut map, "recovery")?;
            let evidence = take_default(&mut map, "evidence")?;
            let finish_reason = take_default(&mut map, "finish_reason")?;
            let failure = take_default(&mut map, "failure")?;
            let bash = take_default(&mut map, "bash")?;
            let agent = take_default(&mut map, "agent")?;
            let agent_result = take_default(&mut map, "agent_result")?;
            let goal = take_default(&mut map, "goal")?;
            let reminder = take_default(&mut map, "reminder")?;
            let job_notice = take_default(&mut map, "job_notice")?;
            let swarm_wake = take_default(&mut map, "swarm_wake")?;
            let response = take_default(&mut map, "response")?;
            let user_input = take_default(&mut map, "user_input")?;
            let turn = take_default(&mut map, "turn")?;
            let context_anchor = take_default(&mut map, "context_anchor")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "message",
                    "tool",
                    "recovery",
                    "evidence",
                    "finish_reason",
                    "failure",
                    "bash",
                    "agent",
                    "agent_result",
                    "goal",
                    "reminder",
                    "job_notice",
                    "swarm_wake",
                    "response",
                    "user_input",
                    "turn",
                    "context_anchor",
                ],
            )?;
            Ok(Entry::Message {
                id,
                parent_id,
                at_ms,
                message,
                tool,
                recovery,
                evidence,
                finish_reason,
                failure,
                bash,
                agent,
                agent_result,
                goal,
                reminder,
                job_notice,
                swarm_wake,
                response,
                user_input,
                turn,
                context_anchor,
            })
        }
        "swarm_commit" => {
            let commit = take_required(&mut map, "commit")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "commit"])?;
            Ok(Entry::SwarmCommit {
                id,
                parent_id,
                at_ms,
                commit,
            })
        }
        "goal_change" => {
            let goal = take_required(&mut map, "goal")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "goal"])?;
            Ok(Entry::GoalChange {
                id,
                parent_id,
                at_ms,
                goal,
            })
        }
        "compaction" => {
            let method = take_required(&mut map, "method")?;
            let summary = take_required(&mut map, "summary")?;
            let first_kept_id = take_required(&mut map, "first_kept_id")?;
            let tokens_before = take_required(&mut map, "tokens_before")?;
            let tokens_after = take_required(&mut map, "tokens_after")?;
            let duration_ms = take_default(&mut map, "duration_ms")?;
            let instructions = take_required(&mut map, "instructions")?;
            let native = take_default(&mut map, "native")?;
            let model = take_default(&mut map, "model")?;
            let reminder = take_default(&mut map, "reminder")?;
            let pruned_tokens = take_default(&mut map, "pruned_tokens")?;
            let full = take_default(&mut map, "full")?;
            let stages = take_default(&mut map, "stages")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "method",
                    "summary",
                    "first_kept_id",
                    "tokens_before",
                    "tokens_after",
                    "duration_ms",
                    "instructions",
                    "native",
                    "model",
                    "reminder",
                    "pruned_tokens",
                    "full",
                    "stages",
                ],
            )?;
            Ok(Entry::Compaction {
                id,
                parent_id,
                at_ms,
                method,
                summary,
                first_kept_id,
                tokens_before,
                tokens_after,
                duration_ms,
                instructions,
                native,
                model,
                reminder,
                pruned_tokens,
                full,
                stages,
            })
        }
        "engine_change" | "mode_change" => {
            let engine = take_required_alias(&mut map, "engine", "mode")?;
            let plan_active = take_default(&mut map, "plan_active")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "engine", "plan_active"])?;
            Ok(Entry::EngineChange {
                id,
                parent_id,
                at_ms,
                engine,
                plan_active,
            })
        }
        "plan_mode" => {
            let active = take_required(&mut map, "active")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "active"])?;
            Ok(Entry::PlanMode {
                id,
                parent_id,
                at_ms,
                active,
            })
        }
        "grill_change" => {
            let intensity = take_required(&mut map, "intensity")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "intensity"])?;
            Ok(Entry::GrillChange {
                id,
                parent_id,
                at_ms,
                intensity,
            })
        }
        "grill_decisions" => {
            let decisions = take_required(&mut map, "decisions")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "decisions"])?;
            Ok(Entry::GrillDecisions {
                id,
                parent_id,
                at_ms,
                decisions,
            })
        }
        "workflow_activated" => {
            let active = take_required(&mut map, "active")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "active"])?;
            Ok(Entry::WorkflowActivated {
                id,
                parent_id,
                at_ms,
                active,
            })
        }
        "autonomy_change" => {
            let autonomy = take_required(&mut map, "autonomy")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "autonomy"])?;
            Ok(Entry::AutonomyChange {
                id,
                parent_id,
                at_ms,
                autonomy,
            })
        }
        "permission_change" => {
            let permission = take_required(&mut map, "permission")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "permission"])?;
            Ok(Entry::PermissionChange {
                id,
                parent_id,
                at_ms,
                permission,
            })
        }
        "model_change" => {
            let model = take_required(&mut map, "model")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "model"])?;
            Ok(Entry::ModelChange {
                id,
                parent_id,
                at_ms,
                model,
            })
        }
        "fast_mode_change" => {
            let enabled = take_required(&mut map, "enabled")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "enabled"])?;
            Ok(Entry::FastModeChange {
                id,
                parent_id,
                at_ms,
                enabled,
            })
        }
        "title_change" => {
            let title = take_required(&mut map, "title")?;
            let provisional = take_default(&mut map, "provisional")?;
            let automatic = take_default(&mut map, "automatic")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "title",
                    "provisional",
                    "automatic",
                ],
            )?;
            Ok(Entry::TitleChange {
                id,
                parent_id,
                at_ms,
                title,
                provisional,
                automatic,
            })
        }
        "todos" => {
            let phases = take_required(&mut map, "phases")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "phases"])?;
            Ok(Entry::Todos {
                id,
                parent_id,
                at_ms,
                phases,
            })
        }
        "plan" => {
            let plan_id = take_required(&mut map, "plan_id")?;
            let title = take_required(&mut map, "title")?;
            let path = take_required(&mut map, "path")?;
            let markdown = take_required(&mut map, "markdown")?;
            let status = take_required(&mut map, "status")?;
            let version = take_default(&mut map, "version")?;
            let previous_plan_id = take_default(&mut map, "previous_plan_id")?;
            let review = take_default(&mut map, "review")?;
            let contract = take_default(&mut map, "contract")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "plan_id",
                    "title",
                    "path",
                    "markdown",
                    "status",
                    "version",
                    "previous_plan_id",
                    "review",
                    "contract",
                ],
            )?;
            Ok(Entry::Plan {
                id,
                parent_id,
                at_ms,
                plan_id,
                title,
                path,
                markdown,
                status,
                version,
                previous_plan_id,
                review,
                contract,
            })
        }
        "plan_activity" => {
            let activity = take_required(&mut map, "activity")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "activity"])?;
            Ok(Entry::PlanActivity {
                id,
                parent_id,
                at_ms,
                activity,
            })
        }
        "plan_review" => {
            let checkpoint = take_required(&mut map, "checkpoint")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "checkpoint"])?;
            Ok(Entry::PlanReview {
                id,
                parent_id,
                at_ms,
                checkpoint,
            })
        }
        "boost" => {
            let change = take_required(&mut map, "change")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "change"])?;
            Ok(Entry::Boost {
                id,
                parent_id,
                at_ms,
                change,
            })
        }
        "turbo" => {
            let summary = take_required(&mut map, "summary")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "summary"])?;
            Ok(Entry::Turbo {
                id,
                parent_id,
                at_ms,
                summary,
            })
        }
        "plan_feedback" => {
            let plan_id = take_required(&mut map, "plan_id")?;
            let annotations = take_required(&mut map, "annotations")?;
            let note = take_default(&mut map, "note")?;
            ensure_empty(
                &map,
                &["id", "parent_id", "at_ms", "plan_id", "annotations", "note"],
            )?;
            Ok(Entry::PlanFeedback {
                id,
                parent_id,
                at_ms,
                plan_id,
                annotations,
                note,
            })
        }
        "child_tool" => {
            let call = take_required(&mut map, "call")?;
            let review = take_default(&mut map, "review")?;
            let evidence = take_default(&mut map, "evidence")?;
            ensure_empty(
                &map,
                &["id", "parent_id", "at_ms", "call", "review", "evidence"],
            )?;
            Ok(Entry::ChildTool {
                id,
                parent_id,
                at_ms,
                call,
                review,
                evidence,
            })
        }
        "ptc_state" => {
            let parent_tool_call_id = take_required(&mut map, "parent_tool_call_id")?;
            let change = take_required(&mut map, "change")?;
            ensure_empty(
                &map,
                &["id", "parent_id", "at_ms", "parent_tool_call_id", "change"],
            )?;
            Ok(Entry::PtcState {
                id,
                parent_id,
                at_ms,
                parent_tool_call_id,
                change,
            })
        }
        "usage" => {
            let model = take_required(&mut map, "model")?;
            let usage = take_required(&mut map, "usage")?;
            let active_ms = take_required(&mut map, "active_ms")?;
            let ttft_ms = take_default(&mut map, "ttft_ms")?;
            let outcome = take_default(&mut map, "outcome")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "model",
                    "usage",
                    "active_ms",
                    "ttft_ms",
                    "outcome",
                ],
            )?;
            Ok(Entry::Usage {
                id,
                parent_id,
                at_ms,
                model,
                usage,
                active_ms,
                ttft_ms,
                outcome,
            })
        }
        "clm_context" => {
            let content = take_required(&mut map, "content")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "content"])?;
            Ok(Entry::ClmContext {
                id,
                parent_id,
                at_ms,
                content,
            })
        }
        "reset_boundary" => {
            ensure_empty(&map, &["id", "parent_id", "at_ms"])?;
            Ok(Entry::ResetBoundary {
                id,
                parent_id,
                at_ms,
            })
        }
        "reasoning_boundary" => {
            ensure_empty(&map, &["id", "parent_id", "at_ms"])?;
            Ok(Entry::ReasoningBoundary {
                id,
                parent_id,
                at_ms,
            })
        }
        "media_boundary" => {
            let boost = take_default(&mut map, "boost")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "boost"])?;
            Ok(Entry::MediaBoundary {
                id,
                parent_id,
                at_ms,
                boost,
            })
        }
        "agent_yield" => {
            let report = take_required(&mut map, "report")?;
            let result = take_default(&mut map, "result")?;
            let changes = take_default(&mut map, "changes")?;
            let candidate = take_default(&mut map, "candidate")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "report",
                    "result",
                    "changes",
                    "candidate",
                ],
            )?;
            Ok(Entry::AgentYield {
                id,
                parent_id,
                at_ms,
                report,
                result,
                changes,
                candidate,
            })
        }
        "agent_delivery" => {
            let candidate = take_required(&mut map, "candidate")?;
            let acknowledged = take_required(&mut map, "acknowledged")?;
            ensure_empty(
                &map,
                &["id", "parent_id", "at_ms", "candidate", "acknowledged"],
            )?;
            Ok(Entry::AgentDelivery {
                id,
                parent_id,
                at_ms,
                candidate,
                acknowledged,
            })
        }
        "fusion_anchor" => {
            let lead_entry_id = take_required(&mut map, "lead_entry_id")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "lead_entry_id"])?;
            Ok(Entry::FusionAnchor {
                id,
                parent_id,
                at_ms,
                lead_entry_id,
            })
        }
        "fusion_pending" => {
            let agent_id = take_required(&mut map, "agent_id")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "agent_id"])?;
            Ok(Entry::FusionPending {
                id,
                parent_id,
                at_ms,
                agent_id,
            })
        }
        "fusion_handoff" => {
            let handoff_id = take_required(&mut map, "handoff_id")?;
            let agent_id = take_required(&mut map, "agent_id")?;
            let lead_entry_id = take_required(&mut map, "lead_entry_id")?;
            let state = take_default(&mut map, "state")?;
            let context = take_default(&mut map, "context")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "handoff_id",
                    "agent_id",
                    "lead_entry_id",
                    "state",
                    "context",
                ],
            )?;
            Ok(Entry::FusionHandoff {
                id,
                parent_id,
                at_ms,
                handoff_id,
                agent_id,
                lead_entry_id,
                state,
                context,
            })
        }
        "session_suspend" => {
            let reason = take_required(&mut map, "reason")?;
            let detail = take_default(&mut map, "detail")?;
            let terminated_jobs = take_default(&mut map, "terminated_jobs")?;
            ensure_empty(
                &map,
                &[
                    "id",
                    "parent_id",
                    "at_ms",
                    "reason",
                    "detail",
                    "terminated_jobs",
                ],
            )?;
            Ok(Entry::SessionSuspend {
                id,
                parent_id,
                at_ms,
                reason,
                detail,
                terminated_jobs,
            })
        }
        "degradation_notice" => {
            let notice = take_required(&mut map, "notice")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "notice"])?;
            Ok(Entry::DegradationNotice {
                id,
                parent_id,
                at_ms,
                notice,
            })
        }
        "degradation_dismiss" => {
            let wave_id = take_required(&mut map, "wave_id")?;
            ensure_empty(&map, &["id", "parent_id", "at_ms", "wave_id"])?;
            Ok(Entry::DegradationDismiss {
                id,
                parent_id,
                at_ms,
                wave_id,
            })
        }
        _ => unreachable!("tag 已在入口校验"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::entries::{
        EntryPayload, FusionHandoffState, PersistedEngine, ToolRecovery,
    };
    use moc_protocol::methods::{ToolExecution, ToolStatus};

    #[test]
    fn entry_aliases_defaults_and_deny_unknown_fields() {
        let legacy: Entry = serde_json::from_str(
            r#"{"type":"mode_change","id":"e1","parent_id":null,"at_ms":1,"mode":"normal"}"#,
        )
        .expect("旧 mode_change 与 mode 别名必须可读取");
        assert!(matches!(
            legacy,
            Entry::EngineChange {
                engine: PersistedEngine::Standard,
                plan_active: None,
                ..
            }
        ));

        let dup = serde_json::from_str::<Entry>(
            r#"{"type":"engine_change","id":"e1","parent_id":null,"at_ms":1,"engine":"ptc","mode":"normal"}"#,
        );
        assert!(
            dup.unwrap_err().to_string().contains("duplicate field"),
            "engine 与 mode 并存应报 duplicate field"
        );

        let unknown = serde_json::from_str::<Entry>(
            r#"{"type":"reset_boundary","id":"e2","parent_id":null,"at_ms":2,"extra":true}"#,
        );
        assert!(
            unknown.unwrap_err().to_string().contains("unknown field"),
            "deny_unknown_fields 必须拒绝未知字段"
        );

        let compaction: Entry = serde_json::from_str(
            r#"{"type":"compaction","id":"e3","parent_id":"e2","at_ms":3,"method":"soft","summary":"s","first_kept_id":null,"tokens_before":10,"tokens_after":5,"instructions":null,"native":{"old":1}}"#,
        )
        .expect("compaction 兼容旧 native 字段");
        let encoded = serde_json::to_string(&compaction).unwrap();
        assert!(!encoded.contains("\"native\""), "native 序列化应跳过");

        let handoff: Entry = serde_json::from_str(
            r#"{"type":"fusion_handoff","id":"e4","parent_id":"e3","at_ms":4,"handoff_id":"h1","agent_id":"a1","lead_entry_id":"e1"}"#,
        )
        .expect("fusion_handoff 默认 state 为 Running");
        assert!(matches!(
            handoff,
            Entry::FusionHandoff {
                state: FusionHandoffState::Running,
                context: None,
                ..
            }
        ));

        let put: PtcStateChange =
            serde_json::from_str(r#"{"action":"put","key":"k","value":[1,2]}"#).unwrap();
        assert_eq!(
            serde_json::from_str::<PtcStateChange>(&serde_json::to_string(&put).unwrap()).unwrap(),
            put
        );
        assert!(
            serde_json::from_str::<PtcStateChange>(r#"{"action":"delete","key":"k","extra":1}"#)
                .is_err()
        );
    }

    #[test]
    fn tool_recovery_metadata_round_trips_and_old_messages_default_to_none() {
        let entry = Entry::from_payload(
            EntryPayload::ToolMessage {
                evidence: None,
                message: moc_llm::Message::tool_result("call_1", "unknown", true),
                tool: ToolExecution {
                    approval: None,
                    tool_call_id: "call_1".into(),
                    status: ToolStatus::Cancelled,
                    duration_ms: None,
                    diff: None,
                    display: None,
                },
                finish_reason: None,
                recovery: Some(ToolRecovery::OutcomeUnknown),
            },
            "parent".into(),
            1,
        );
        let mut value = serde_json::to_value(&entry).unwrap();
        assert!(matches!(
            serde_json::from_value::<Entry>(value.clone()).unwrap(),
            Entry::Message {
                recovery: Some(ToolRecovery::OutcomeUnknown),
                ..
            }
        ));
        value.as_object_mut().unwrap().remove("recovery");
        assert!(matches!(
            serde_json::from_value::<Entry>(value).unwrap(),
            Entry::Message {
                recovery: None,
                evidence: None,
                ..
            }
        ));
    }
}
