//! Codex 的时间预算由客户端按提示维护；Native 的时钟和期限由上游管理。
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::future::BoxFuture;
use moc_llm::{PersistentProtocol, ToolDef};
use serde_json::{Value, json};

use crate::tools::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};

#[derive(Clone, Copy)]
pub(crate) struct CodexTurn(DateTime<Utc>);

impl CodexTurn {
    pub(crate) fn new(model: &crate::ResolvedModel) -> Option<Self> {
        (model.thinking_level == crate::ThinkingLevel::Persistent
            && model.llm.wire.persistent_protocol == PersistentProtocol::Codex)
            .then(|| Self(Utc::now() + chrono::Duration::hours(24)))
    }

    pub(super) fn deadline(self) -> String {
        self.0.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    pub(super) fn expired(self) -> bool {
        Utc::now() >= self.0
    }

    pub(crate) fn register(self, tools: &mut Vec<Arc<dyn Tool>>) {
        tools.push(Arc::new(Clock::Current));
        tools.push(Arc::new(Clock::Sleep(self)));
    }

    pub(super) fn instructions(self) -> String {
        format!(
            "Persistent mode is active for this turn only. Finish by {}. \
             Work toward the user's goal, verify results and try another approach when a check fails. \
             The deadline is a limit, not a target. Finish early when done. If blocked, report what remains. \
             Use the clock tools when available to check time or wait for pending work. Reserve time for verification and a final answer.",
            self.deadline()
        )
    }

    pub(super) fn time(self) -> String {
        format!(
            "Current UTC time: {}. Finish by {}.",
            now(),
            self.deadline()
        )
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

const MAX_SLEEP_MS: u64 = 12 * 60 * 60 * 1000;

enum Clock {
    Current,
    Sleep(CodexTurn),
}

impl Tool for Clock {
    fn name(&self) -> &str {
        match self {
            Self::Current => "clock__curr_time",
            Self::Sleep(_) => "clock__sleep",
        }
    }

    fn description(&self) -> &str {
        match self {
            Self::Current => "Read the current UTC time.",
            Self::Sleep(_) => "Wait for pending work. New input interrupts the wait.",
        }
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    // 时钟是本轮专用的只读控制工具，不依赖普通工具的引擎白名单。
    fn permitted_in(&self, _: moc_protocol::SessionEngine, _: crate::service::mode::Mode) -> bool {
        true
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> ToolDef {
        let parameters = match self {
            Self::Current => schema(json!({}), &[]),
            Self::Sleep(_) => schema(
                json!({
                    "duration_ms": {"type":"integer", "minimum":1, "maximum":MAX_SLEEP_MS}
                }),
                &["duration_ms"],
            ),
        };
        ToolDef::new(self.name(), parameters)
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let Self::Sleep(turn) = self else {
                return Ok(ToolOutcome::success(now()));
            };
            let Some(ms @ 1..=MAX_SLEEP_MS) = args["duration_ms"].as_u64() else {
                return Ok(ToolOutcome::failure(
                    "E_ARGS",
                    "duration_ms must be between 1 and 43200000",
                ));
            };
            if Duration::from_millis(ms) >= (turn.0 - Utc::now()).to_std().unwrap_or_default() {
                return Ok(ToolOutcome::failure(
                    "E_DEADLINE",
                    "The wait would reach the turn deadline. Finish with the available results.",
                ));
            }
            let runtime = ctx.core.runtime(&ctx.session_id).await;
            let steering = {
                let queue = runtime.steering.lock().await;
                if !queue.messages.is_empty() {
                    return Ok(ToolOutcome::success("New user input is pending."));
                }
                Arc::clone(&queue.notify).notified_owned()
            };
            let inbox = {
                let queue = runtime.agent_inbox.lock().await;
                if !queue.messages.is_empty() {
                    return Ok(ToolOutcome::success("New agent input is pending."));
                }
                Arc::clone(&queue.notify).notified_owned()
            };
            let start = tokio::time::Instant::now();
            let result = tokio::select! {
                _ = ctx.cancel.cancelled() => return Ok(ToolOutcome::failure("E_CANCELLED", "Wait cancelled.")),
                _ = steering => "New user input is pending.",
                _ = inbox => "New agent input is pending.",
                _ = tokio::time::sleep(Duration::from_millis(ms)) => "Wait completed.",
            };
            Ok(ToolOutcome::success(format!(
                "{result} Elapsed: {} ms. Current UTC time: {}",
                start.elapsed().as_millis(),
                now()
            )))
        })
    }
}
