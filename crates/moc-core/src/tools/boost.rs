//! 控制工具不派发任务。只有成功写入外层结果的决定才会被根提示消费。
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::session::{
    entries::{BoostCheckpoint, Entry, TurnCommit},
    stored::StoredEntry,
};
use futures_util::future::BoxFuture;
use moc_llm::{ToolCall, ToolDef};
use moc_protocol::{BoostKind, BoostPhase, ToolStatus};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct BoostTool;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Decision {
    Start {
        kind: BoostKind,
        #[serde(default)]
        context: String,
    },
    Again {
        gap: String,
    },
    Finish {
        evidence: String,
        outcome: Outcome,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Incomplete,
    Blocked,
}

fn decide(cp: &BoostCheckpoint, raw: Value) -> Result<BoostCheckpoint, ToolError> {
    let decision = serde_json::from_value(raw)
        .map_err(|e| ToolError::new("E_BAD_PAYLOAD", format!("Invalid Boost decision: {e}")))?;
    let mut next = cp.clone();
    let summary = &mut next.summary;
    let verified = summary.phase == BoostPhase::Verify && cp.deliveries.iter().all(Option::is_some);
    match decision {
        Decision::Start { kind, context } if summary.phase == BoostPhase::Route => {
            summary.kind = Some(kind);
            next.context = context;
            summary.phase = BoostPhase::Work;
        }
        Decision::Again { gap } if verified && !gap.trim().is_empty() => {
            if summary.max_rounds != 0 && summary.round >= summary.max_rounds {
                return Err(ToolError::new(
                    "E_BOOST_LIMIT",
                    "Round limit reached. Finish with evidence and disclose unresolved gaps.",
                ));
            }
            summary.round = summary
                .round
                .checked_add(1)
                .ok_or_else(|| ToolError::new("E_BOOST_LIMIT", "Round limit reached."))?;
            next.previous = summary.improver.take().zip(next.deliveries[1].take());
            summary.worker = None;
            next.deliveries = [None, None];
            next.gap = gap;
            summary.phase = BoostPhase::Work;
        }
        Decision::Finish { evidence, outcome } if verified && !evidence.trim().is_empty() => {
            next.gap = match outcome {
                Outcome::Passed => format!("Passed: {evidence}"),
                Outcome::Incomplete => format!("Incomplete: {evidence}"),
                Outcome::Blocked => format!("Blocked: {evidence}"),
            };
            summary.phase = BoostPhase::Answer;
        }
        _ => {
            return Err(ToolError::new(
                "E_BOOST_PHASE",
                "Invalid stage or missing evidence. Follow the current Boost instructions.",
            ));
        }
    }
    Ok(next)
}

const ACCEPTED: &str = "Boost decision accepted. End this tool batch now.";

impl Tool for BoostTool {
    fn name(&self) -> &'static str {
        "boost"
    }
    fn description(&self) -> &'static str {
        "Submit one Boost decision alone: start(kind, context?), again(gap) or finish(outcome, evidence)."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "boost",
            schema(
                json!({
                    "action":{"enum":["start","again","finish"]},
                    "kind":{"enum":["code","investigate"]},
                    "context":{"type":"string"}, "gap":{"type":"string"},
                    "outcome":{"enum":["passed","incomplete","blocked"]}, "evidence":{"type":"string"}
                }),
                &["action"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let state = ctx.state.lock().await;
            let bad = || {
                ToolError::new(
                    "E_BOOST_OWNER",
                    "Submit boost alone from the active lead turn.",
                )
            };
            let cp = state.boost.as_ref().ok_or_else(bad)?;
            let owner = StoredEntry::tool_owner(&state.entries).ok_or_else(bad)?;
            let mut calls = owner.message.tool_calls();
            let call = calls.next().ok_or_else(bad)?;
            if ctx.tool_owner.as_deref() != Some(owner.id.as_str())
                || calls.next().is_some()
                || if ctx.nested {
                    call.name != "execute"
                } else {
                    call.name != "boost"
                        || call.id != ctx.tool_call_id
                        || serde_json::from_str::<Value>(&call.arguments).ok().as_ref()
                            != Some(&args)
                }
            {
                return Err(bad());
            }
            if args["action"] == "finish"
                && args["outcome"] == "passed"
                && !crate::tools::acceptance::ready(&state, false)
            {
                return Err(ToolError::new("E_ACCEPTANCE", "Complete plan_check first."));
            }
            decide(cp, args)?;
            Ok(ToolOutcome::success(ACCEPTED))
        })
    }
}

/// 同时核验原始助手条目和 PTC 子调用；脚本抛错或夹带其它调用均不能推进接力。
pub(crate) async fn commit(ctx: &ToolCtx, call: &ToolCall, result: &str) -> Option<TurnCommit> {
    let state = ctx.state.lock().await;
    let cp = state.boost.as_ref()?;
    let owner = StoredEntry::tool_owner(&state.entries)?;
    let mut calls = owner.message.tool_calls();
    if ctx.tool_owner.as_deref() != Some(owner.id.as_str())
        || calls.next()? != call
        || calls.next().is_some()
        || cp.decision.as_ref().is_some_and(|(id, _)| *id == owner.id)
    {
        return None;
    }
    let (arguments, id) = match call.name.as_str() {
        "boost" if result == ACCEPTED => (&call.arguments, call.id.clone()),
        "execute" => {
            let mut children = state
                .entries
                .iter()
                .rev()
                .take_while(|item| item.id() != owner.id)
                .filter_map(|item| match item {
                    StoredEntry::Other(log) => match log.as_ref() {
                        Entry::ChildTool { call: child, .. }
                            if child.parent_tool_call_id == call.id =>
                        {
                            Some(child)
                        }
                        _ => None,
                    },
                    _ => None,
                });
            let child = children.next()?;
            if children.next().is_some()
                || child.name != "boost"
                || child.status != ToolStatus::Completed
                || child.result != ACCEPTED
            {
                return None;
            }
            (&child.arguments, format!("{}:{}", call.id, child.id))
        }
        _ => return None,
    };
    let mut checkpoint = decide(cp, serde_json::from_str(arguments).ok()?).ok()?;
    checkpoint.decision = Some((owner.id.clone(), id));
    Some(TurnCommit::Boost {
        checkpoint: Box::new(checkpoint),
    })
}
