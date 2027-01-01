//! 子代理相关工具：通过 ToolCtx 调用 core 的代理注册表。

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::methods::{AgentMessageOutcome, AgentMessageResult};
use serde::Deserialize;
use serde_json::Value;

use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};

fn text(value: &str, label: &str) -> Result<String, ToolError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            format!("{label} must not be empty"),
        ));
    }
    Ok(value.to_owned())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnTask {
    task: String,
    title: Option<String>,
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    task: Option<String>,
    tasks: Option<Vec<SpawnTask>>,
    title: Option<String>,
    role: Option<String>,
    context: Option<String>,
}

/// `tasks[]` 批量 spawn 的条数上限。
const MAX_SPAWN_TASKS: usize = 16;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageArgs {
    target: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    agent_id: String,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryArgs {
    agent_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    agent_ids: Option<Vec<String>>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct YieldArgs {
    report: String,
    #[serde(default, deserialize_with = "yield_result")]
    result: Option<Value>,
}

// 显式 null 也是交付值，只有省略字段才表示没有 result。
fn yield_result<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SidekickArgs {
    message: Option<String>,
    block: Option<bool>,
    mode: Option<String>,
}

pub struct SpawnAgentTool;
pub struct ListAgentsTool;
pub struct MessageAgentTool;
pub struct StopAgentTool;
pub struct RetryAgentTool;
pub struct WaitAgentTool;
pub struct YieldTool;
pub struct SidekickTool;

impl Tool for SpawnAgentTool {
    fn name(&self) -> &'static str {
        "spawn_agent"
    }
    fn description(&self) -> &'static str {
        "Delegate a self-contained task to an available fixed role; role selection and coordination rules: tool://agents."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        // `task`/`tasks` 互斥走 `oneOf`；批量上界与空任务在 schema 层直接可见，
        // run() 里的同款检查是执行契约（直接调用不经 schema）。
        ToolDef::new(
            "spawn_agent",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {"type":"string","minLength":1},
                    "tasks": {"type":"array","minItems":1,"maxItems":MAX_SPAWN_TASKS,"items":{
                        "type":"object","properties":{
                            "task":{"type":"string","minLength":1},
                            "title":{"type":"string"},
                            "role":{"type":"string","minLength":1}
                        },"required":["task","role"],"additionalProperties":false}},
                    "title": {"type":"string"},
                    "role":{"type":"string","minLength":1},
                    "context":{"type":"string"}
                },
                "additionalProperties": false,
                "oneOf": [{"required":["task","role"]},{"required":["tasks"]}]
            }),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: SpawnArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let items = match (args.task, args.tasks) {
                (Some(task), None) => vec![SpawnTask {
                    task,
                    title: args.title,
                    role: args.role.ok_or_else(|| {
                        ToolError::new("E_BAD_PAYLOAD", "spawn_agent requires an enabled role")
                    })?,
                }],
                (None, Some(tasks)) => {
                    if tasks.is_empty() || tasks.len() > MAX_SPAWN_TASKS {
                        return Err(ToolError::new(
                            "E_BAD_PAYLOAD",
                            format!("tasks must contain 1..={MAX_SPAWN_TASKS} items"),
                        ));
                    }
                    if args.title.is_some() || args.role.is_some() {
                        return Err(ToolError::new(
                            "E_BAD_PAYLOAD",
                            "title/role belong inside each tasks[] item",
                        ));
                    }
                    tasks
                }
                (Some(_), Some(_)) => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "task and tasks[] are mutually exclusive",
                    ));
                }
                (None, None) => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "spawn_agent requires task or tasks[]",
                    ));
                }
            };
            let mut agents = Vec::with_capacity(items.len());
            let mut errors = Vec::new();
            for (index, item) in items.into_iter().enumerate() {
                if item.task.trim().is_empty() {
                    errors
                        .push(serde_json::json!({"index": index, "error": "task cannot be empty"}));
                    continue;
                }
                let task = match args
                    .context
                    .as_deref()
                    .filter(|context| !context.trim().is_empty())
                {
                    Some(context) => format!("{}\n\n{}", context.trim(), item.task),
                    None => item.task,
                };
                let spec = crate::agents::SpawnSpec {
                    task,
                    title: item.title,
                    profile: crate::agents::SpawnProfile::FixedRole(item.role),
                };
                match crate::agents::spawn(
                    std::sync::Arc::clone(&ctx.core),
                    ctx.op.capabilities.clone(),
                    ctx.session_id.clone(),
                    spec,
                )
                .await
                {
                    Ok(result) => {
                        let mut agent = serde_json::json!({
                            "agent_id": result.agent.id,
                            "status": crate::agents::status_word(result.agent.status),
                            "model": result.agent.model,
                        });
                        if let Some(preset) = result.agent.preset {
                            agent["role"] = serde_json::Value::String(preset);
                        }
                        agents.push(agent);
                    }
                    Err(error) => errors.push(serde_json::json!({
                        "index": index,
                        "error": error.to_string(),
                    })),
                }
            }
            let body = serde_json::json!({"agents": agents, "errors": errors});
            let mut outcome = ToolOutcome::success(body.to_string());
            // 批量全部失败时按错误返回，单项失败保留在 errors 数组里给模型看。
            outcome.is_error = body["agents"].as_array().is_some_and(Vec::is_empty);
            Ok(outcome)
        })
    }
}

impl Tool for ListAgentsTool {
    fn name(&self) -> &'static str {
        "list_agents"
    }
    fn description(&self) -> &'static str {
        "List agents you can message: direct children, or siblings inside a subagent."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new("list_agents", schema(serde_json::json!({}), &[]))
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if !args.as_object().is_some_and(serde_json::Map::is_empty) {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "list_agents takes no arguments",
                ));
            }
            let result = crate::agents::list(&ctx.core, ctx.session_id.clone())
                .await
                .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            Ok(ToolOutcome::success(
                serde_json::to_string(&result.agents).expect("AgentInfo 可序列化"),
            ))
        })
    }
}

impl Tool for MessageAgentTool {
    fn name(&self) -> &'static str {
        "message_agent"
    }
    fn description(&self) -> &'static str {
        "Send clarification or blocker answers. target: agent id, \"parent\", or \"all\" (running children/siblings). Running targets receive at next safe boundary; idle targets wake."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "message_agent",
            schema(
                serde_json::json!({
                    "target":{"type":"string"}, "message":{"type":"string"}
                }),
                &["target", "message"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: MessageArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let result = crate::agents::message(
                std::sync::Arc::clone(&ctx.core),
                ctx.op.capabilities.clone(),
                ctx.session_id.clone(),
                text(&args.target, "target")?,
                text(&args.message, "message")?,
                false,
            )
            .await
            .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            let body = serde_json::to_string(&result).expect("AgentMessageResult 可序列化");
            let mut outcome = ToolOutcome::success(body);
            // 全部失败时标记为错误结果，内容仍是原始回执，模型照样能看到每个目标的失败原因。
            outcome.is_error = all_failed(&result);
            Ok(outcome)
        })
    }
}

/// 所有目标都投递失败时按错误返回：模型必须知道没有任何代理收到消息。
fn all_failed(result: &AgentMessageResult) -> bool {
    !result.receipts.is_empty()
        && result
            .receipts
            .iter()
            .all(|receipt| receipt.outcome == AgentMessageOutcome::Failed)
}

impl Tool for StopAgentTool {
    fn name(&self) -> &'static str {
        "stop_agent"
    }
    fn description(&self) -> &'static str {
        "Cancel a child whose work is no longer needed. A wait timeout alone is not a reason to cancel."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "stop_agent",
            schema(
                serde_json::json!({
                    "agent_id":{"type":"string"}, "reason":{"type":"string"}
                }),
                &["agent_id"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: StopArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let result = crate::agents::stop(
                &ctx.core,
                ctx.session_id.clone(),
                text(&args.agent_id, "agent_id")?,
                args.reason,
            )
            .await
            .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            Ok(ToolOutcome::success(
                serde_json::json!({
                    "stopped": result.stopped,
                    "status": crate::agents::status_word(result.status),
                })
                .to_string(),
            ))
        })
    }
}

impl Tool for RetryAgentTool {
    fn name(&self) -> &'static str {
        "retry_agent"
    }
    fn description(&self) -> &'static str {
        "Retry a failed, stopped, or suspended direct child subagent in place, preserving its full conversation history and completed tool results without respawning."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "retry_agent",
            schema(
                serde_json::json!({
                    "agent_id": {"type": "string", "minLength": 1}
                }),
                &["agent_id"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: RetryArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let agent = crate::agents::retry_agent(
                std::sync::Arc::clone(&ctx.core),
                ctx.op.capabilities.clone(),
                ctx.session_id.clone(),
                text(&args.agent_id, "agent_id")?,
                true,
            )
            .await
            .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            let mut body = serde_json::json!({
                "agent_id": agent.id,
                "status": crate::agents::status_word(agent.status),
                "model": agent.model,
            });
            if let Some(preset) = agent.preset {
                body["role"] = serde_json::Value::String(preset);
            }
            Ok(ToolOutcome::success(body.to_string()))
        })
    }
}

impl Tool for WaitAgentTool {
    fn name(&self) -> &'static str {
        "wait_agent"
    }
    fn description(&self) -> &'static str {
        "Wait for a child to finish or a message to arrive (defaults to running children). Timeout (default 180s) returns a progress checkpoint without stopping the child."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "wait_agent",
            schema(
                serde_json::json!({
                    "agent_ids":{"type":"array","items":{"type":"string"}},
                    "timeout_secs":{"type":"integer","minimum":1}
                }),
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
            let args: WaitArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            if args.timeout_secs == Some(0) {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "timeout_secs must be greater than 0",
                ));
            }
            let progress = crate::agents::WaitProgress {
                op: ctx.op.clone(),
                prompt_id: ctx.prompt_id.clone(),
                tool_call_id: ctx.tool_call_id.clone(),
            };
            let result = match crate::agents::wait_checked(
                &ctx.core,
                &ctx.session_id,
                args.agent_ids,
                args.timeout_secs,
                Some(&progress),
                &ctx.cancel,
            )
            .await
            .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?
            {
                // 审查和自动修订按计划检查点恢复，不会单独重启挂起的助手。
                // 返回挂起状态让调用者自行核实，避免恢复时反复等待同一助手。
                crate::agents::WaitOutcome::AllSuspended(result)
                    if ctx.op.review.is_some() && !ctx.cancel.is_cancelled() =>
                {
                    result
                }
                crate::agents::WaitOutcome::Cancelled(result)
                | crate::agents::WaitOutcome::AllSuspended(result) => {
                    use crate::session::entries::{FusionWait, ToolWait};
                    let agent_ids: Vec<_> =
                        result.agents.into_iter().map(|agent| agent.id).collect();
                    let fusion = FusionWait::current(&*ctx.state.lock().await)
                        .filter(|wait| agent_ids.contains(&wait.agent_id));
                    return Ok(ToolOutcome::suspend_wait(
                        Some(ToolWait::Agents { agent_ids, fusion }),
                        crate::service::prompt::tools::SUSPENDED_WAIT,
                    ));
                }
                crate::agents::WaitOutcome::Ready(result) => result,
            };
            if result.settled && crate::config::model::is_fusion_selector(&ctx.model) {
                crate::agents::sidekick::collection::acknowledge(
                    &ctx.core,
                    &ctx.session_id,
                    &result,
                )
                .await
                .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            }
            let json = serde_json::to_value(&result).expect("AgentWaitResult 可序列化");
            let mut body = json.to_string();
            if let Some(facts) = super::browser::browser_host_facts_summary(ctx, &result).await {
                body.push_str("\n\n");
                body.push_str(&facts);
            }
            let mut outcome = ToolOutcome::success(body);
            outcome.structured_content = Some(json);
            outcome.images = super::browser::inline_report_screenshots(ctx, &result).await;
            Ok(outcome)
        })
    }
}

impl Tool for SidekickTool {
    fn name(&self) -> &'static str {
        "sidekick"
    }
    fn description(&self) -> &'static str {
        "Delegate routine implementation, builds, tests, and verification here by default. Give the objective, file scope, constraints, and acceptance checks. keep (default) continues or adds guidance to running work; compact summarizes first; fresh starts a new session; retry resumes an interrupted run without a message. block=true (default) returns the report. Use block=false only for independent work in the shared workspace, then wait_agent for its ID. Review result.status, changes, and verification."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "sidekick",
            schema(
                serde_json::json!({
                    "message": {"type": "string", "minLength": 1},
                    "block": {"type": "boolean"},
                    "mode": {"type": "string", "enum": ["keep", "compact", "fresh", "retry"]}
                }),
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
            let args: SidekickArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            // mode 与 message 的组合是执行契约：retry 不带消息，其余必须带。
            let mode = match args.mode.as_deref().unwrap_or("keep") {
                "keep" => crate::agents::sidekick::HandoffMode::Keep,
                "compact" => crate::agents::sidekick::HandoffMode::Compact,
                "fresh" => crate::agents::sidekick::HandoffMode::Fresh,
                "retry" => crate::agents::sidekick::HandoffMode::Retry,
                other => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        format!("unknown sidekick mode `{other}`"),
                    ));
                }
            };
            let message = match args.message {
                Some(_) if matches!(mode, crate::agents::sidekick::HandoffMode::Retry) => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "`message` must be empty when mode is \"retry\"",
                    ));
                }
                Some(message) => Some(text(&message, "message")?),
                None if matches!(mode, crate::agents::sidekick::HandoffMode::Retry) => None,
                None => {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "`message` is required unless mode is \"retry\"",
                    ));
                }
            };
            let block = args.block.unwrap_or(true);
            let (subagent, model) = {
                let state = ctx.state.lock().await;
                (state.session.is_subagent(), state.model.clone())
            };
            // 执行门槛独立于可见性过滤：非 Fusion 顶层会话拿到调用也直接拒。
            let fusion = (!subagent && crate::config::model::is_fusion_selector(&model))
                .then(|| ctx.config.resolve_model(&model))
                .transpose()
                .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?
                .and_then(|resolved| resolved.fusion);
            let Some(fusion) = fusion else {
                return Ok(ToolOutcome::failure(
                    "E_MODE",
                    "sidekick is available only in Fusion sessions",
                ));
            };
            let sidekick = ctx
                .config
                .resolve_model(&fusion.sidekick)
                .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            let progress = crate::agents::WaitProgress {
                op: ctx.op.clone(),
                prompt_id: ctx.prompt_id.clone(),
                tool_call_id: ctx.tool_call_id.clone(),
            };
            match crate::agents::sidekick::handoff(
                &ctx.core,
                &ctx.op.capabilities,
                &ctx.session_id,
                &sidekick,
                mode,
                message.as_deref(),
                block,
                &progress,
                &ctx.cancel,
            )
            .await
            {
                Ok(crate::agents::sidekick::Handoff::Json(json)) => {
                    Ok(ToolOutcome::success(json.to_string()))
                }
                Ok(crate::agents::sidekick::Handoff::Suspended { agent_id }) => {
                    use crate::session::entries::{FusionWait, ToolWait};
                    let Some(wait) = FusionWait::current(&*ctx.state.lock().await)
                        .filter(|wait| wait.agent_id == agent_id)
                    else {
                        return Ok(crate::service::prompt::tools::unknown_outcome(
                            &ctx.tool_call_id,
                        ));
                    };
                    Ok(ToolOutcome::suspend_wait(
                        Some(ToolWait::Sidekick(wait)),
                        format!(
                            "{}{agent_id}",
                            crate::service::prompt::tools::SUSPENDED_SIDEKICK_PREFIX
                        ),
                    ))
                }
                Ok(crate::agents::sidekick::Handoff::Cancelled) => {
                    let mut outcome = ToolOutcome::failure(
                        "E_CANCELLED",
                        "Prompt cancelled; the sidekick was stopped. To resume its interrupted work, call sidekick with mode=\"retry\".",
                    );
                    outcome.status = Some(moc_protocol::methods::ToolStatus::Cancelled);
                    Ok(outcome)
                }
                Err(error @ crate::CoreError::Llm(_)) => {
                    ctx.guard.fail_partner_compaction(error, &sidekick.selector);
                    Ok(ToolOutcome::suspend_wait(
                        // 预切换压缩失败时尚未向搭档投递任务。
                        None,
                        crate::service::prompt::tools::SUSPENDED_WAIT,
                    ))
                }
                Err(error) => Err(ToolError::new("E_AGENT", error.to_string())),
            }
        })
    }
}

impl Tool for YieldTool {
    fn name(&self) -> &'static str {
        "yield"
    }
    fn description(&self) -> &'static str {
        "Deliver your complete final report to the parent and end the turn; call once when the task is done."
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        ToolDef::new(
            "yield",
            schema(serde_json::json!({"report":{"type":"string"}}), &["report"]),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let args: YieldArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            let report = text(&args.report, "report")?;
            crate::agents::record_yield(&ctx.core, &ctx.session_id, report, args.result)
                .await
                .map_err(|error| ToolError::new("E_AGENT", error.to_string()))?;
            Ok(ToolOutcome::end_prompt(
                "Final report delivered to the parent agent; this turn ends now.",
            ))
        })
    }
}
