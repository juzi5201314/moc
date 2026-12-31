//! 验收只引用当前运行内已经落盘的工具结果，不采信模型提供的检查状态。
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::{
    service::contract,
    session::{
        entries::{Entry, PlanActivity},
        state::SessionState,
        stored::StoredEntry,
    },
};
use futures_util::future::BoxFuture;
use moc_protocol::{PlanItemStatus, PlanRun, PlanRunStatus};
use serde_json::{Value, json};

pub struct Acceptance;
pub(crate) fn active(s: &SessionState) -> Option<&PlanRun> {
    s.plan_run.as_ref().filter(|r| {
        !matches!(
            r.status,
            PlanRunStatus::Completed | PlanRunStatus::Cancelled
        )
    })
}
fn evidence(s: &SessionState, run: &PlanRun) -> Vec<(String, String)> {
    // 只在执行边界内做一次顺序关联，避免同名旧调用或重复 ID 提供证据。
    let Some(start)=s.entries.iter().rposition(|e|matches!(e,StoredEntry::Other(x) if matches!(x.as_ref(),Entry::PlanActivity{activity,..} if matches!(activity.as_ref(),PlanActivity::Run(r) if r.run_id==run.run_id && r.status==PlanRunStatus::Starting)))) else{return Vec::new()};
    let mut calls = std::collections::HashMap::new();
    let mut out = Vec::new();
    for e in &s.entries[start + 1..] {
        let Some(m) = e.message_entry() else { continue };
        for call in m.message.tool_calls() {
            calls
                .entry(call.id.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(call.name.as_str()));
        }
        for result in m.message.tool_results() {
            let Some(name) = calls
                .get_mut(result.tool_call_id.as_str())
                .and_then(Option::take)
            else {
                continue;
            };
            // 已确认交付的 Turbo 补丁即受测内容，不因写回自身抹掉证据。
            if m.tool.as_ref().is_some_and(|t| t.diff.is_some())
                && !(name == "turbo"
                    && !result.is_error
                    && run.strategy == moc_protocol::PlanStrategy::Turbo)
            {
                out.clear();
            }
            if result.is_error
                || result.content.trim().is_empty()
                || !matches!(
                    name,
                    "read"
                        | "grep"
                        | "find"
                        | "bash"
                        | "turbo"
                        | "read_board"
                        | "ask"
                        | "wait_agent"
                )
            {
                continue;
            }
            out.push((
                m.id.clone(),
                format!(
                    "{name}: {}",
                    result.content.chars().take(320).collect::<String>()
                ),
            ));
        }
    }
    out
}
pub(crate) fn ready(s: &SessionState, pre_delivery: bool) -> bool {
    let Some(r) = active(s) else { return true };
    let refs = evidence(s, r);
    r.results
        .iter()
        .zip(&r.approval.contract.acceptance)
        .all(|(x, a)| {
            (pre_delivery && a.step.starts_with("[post-delivery]"))
                || x.status == PlanItemStatus::Passed
                    && !x.evidence.is_empty()
                    && x.evidence
                        .iter()
                        .all(|k| refs.iter().any(|(id, _)| id == k))
        })
}
pub(crate) async fn settle(
    inner: &crate::service::CoreInner,
    record: &crate::session::SessionRecord,
    success: bool,
) -> Result<bool, moc_protocol::RpcError> {
    let mut run = {
        let s = record.state.lock().await;
        let Some(r) = active(&s) else {
            return Ok(success);
        };
        let mut r = r.clone();
        let refs = evidence(&s, &r);
        for x in &mut r.results {
            if x.evidence
                .iter()
                .any(|id| !refs.iter().any(|(key, _)| id == key))
            {
                x.status = PlanItemStatus::Pending;
                x.evidence.clear();
            }
        }
        r
    };
    let passed = success
        && run
            .results
            .iter()
            .all(|x| x.status == PlanItemStatus::Passed);
    run.status = if passed {
        PlanRunStatus::Completed
    } else {
        PlanRunStatus::Paused
    };
    run.reason = (!passed).then(|| "acceptance_incomplete".into());
    inner
        .sessions
        .append(
            &run.target_session_id.clone(),
            contract::activity(PlanActivity::Run(run)),
        )
        .await
        .map_err(crate::service::to_rpc)?;
    Ok(passed)
}
impl Tool for Acceptance {
    fn name(&self) -> &'static str {
        "plan_check"
    }
    fn description(&self) -> &'static str {
        "Required before completing an approved plan. Call with {} to list frozen criteria and successful evidence IDs. Submit one item (1-based), status, concrete observation and evidence IDs. Re-check after edits. Missing proof pauses completion."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> moc_llm::ToolDef {
        moc_llm::ToolDef::new(
            self.name(),
            schema(
                json!({"item":{"type":"integer","minimum":1},"status":{"enum":["passed","failed","blocked"]},"observation":{"type":"string"},"evidence":{"type":"array","items":{"type":"string"}}}),
                &[],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let invalid = || {
                ToolError::new(
                    "E_ACCEPTANCE",
                    "Use a current item, concrete observation and successful evidence IDs from plan_check({}).",
                )
            };
            let (mut r, refs) = {
                let s = ctx.state.lock().await;
                let r = active(&s)
                    .filter(|_| !ctx.subagent && !s.plan_active)
                    .ok_or_else(invalid)?;
                (r.clone(), evidence(&s, r))
            };
            if args == json!({}) {
                return Ok(ToolOutcome::success(json!({"criteria":r.approval.contract.acceptance,"results":r.results,"evidence":refs}).to_string()));
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Answer {
                item: usize,
                status: PlanItemStatus,
                observation: String,
                #[serde(default)]
                evidence: Vec<String>,
            }
            let a: Answer = serde_json::from_value(args).map_err(|_| invalid())?;
            if a.observation.trim().len() < 8
                || a.observation.len() > 4096
                || a.evidence.len() > 16
                || a.status == PlanItemStatus::Pending
                || a.status == PlanItemStatus::Passed && a.evidence.is_empty()
                || a.evidence
                    .iter()
                    .any(|id| !refs.iter().any(|(x, _)| x == id))
            {
                return Err(invalid());
            }
            let item = r
                .results
                .get_mut(a.item.checked_sub(1).ok_or_else(invalid)?)
                .ok_or_else(invalid)?;
            item.status = a.status;
            item.observation = a.observation;
            item.evidence = a.evidence;
            r.status = PlanRunStatus::Verifying;
            ctx.sessions
                .append(&ctx.session_id, contract::activity(PlanActivity::Run(r)))
                .await
                .map_err(|e| ToolError::new("E_ACCEPTANCE", e.to_string()))?;
            Ok(ToolOutcome::success("Recorded."))
        })
    }
}
