use crate::{
    error::CoreError,
    service::CoreInner,
    tools::{ToolControl, ToolCtx, ToolOutcome, ToolOutput},
};
use futures_util::FutureExt;
use moc_llm::{ContentPart, FinishReason, Message, Role};
use moc_protocol::{
    RpcError, RpcErrorCode,
    methods::{ToolExecution, ToolStatus},
};
use serde_json::Value;
use std::{panic::AssertUnwindSafe, time::Instant};

use crate::session::entries::{FusionWait, ToolRecovery, ToolWait};
pub(crate) use crate::session::entries::{NOT_EXECUTED, SUSPENDED_SIDEKICK_PREFIX, SUSPENDED_WAIT};

/// 一个已经持久化的工具步骤。
///
/// 完整结果在提交时已经写入 transcript，这里只在批次收尾前短暂保留发送通知所需的副本；
/// 批次里先完成的工具不再等待后一个工具结束。
struct CommittedTool {
    approval: Option<moc_protocol::ApprovalSummary>,
    status: ToolStatus,
    duration_ms: u64,
    diff: Option<moc_protocol::methods::ToolDiff>,
    /// 界面展示用的结果原文；`None` 表示与模型看到的结果相同。
    display: Option<String>,
    end_turn: bool,
    /// 工具因等待的活跃子代理全部上游挂起而暂停本轮。
    suspend_turn: bool,
    observation: Option<(u128, bool, bool)>,
    /// 上游协议错误：本步骤仍以失败结果入库，但必须终止本批次。
    protocol_fault: Option<String>,
    result: moc_llm::ToolResult,
    reduced: bool,
}

fn note_protocol_fault(stop_reason: &mut Option<RpcError>, committed: &CommittedTool) {
    if committed.protocol_fault.is_some() && stop_reason.is_none() {
        *stop_reason = Some(RpcError::of(RpcErrorCode::InternalError));
    }
}

/// 执行一次工具并把完成的结果立即提交，只有持久化失败才返回错误。
async fn run_step(
    mut ctx: ToolCtx,
    item: &super::ReplayCall,
    start: Instant,
    budget: Option<crate::tools::output::CallBudget>,
) -> Result<CommittedTool, CoreError> {
    let call = &item.call;
    let anchor_scope = if call.name == "execute" {
        ctx.anchors
            .restore(&ctx.paths.sidecar)
            .await
            .map_err(|error| {
                CoreError::Tool(format!("Could not restore editable snapshots: {error}"))
            })?;
        Some(ctx.anchors.begin_rollback_scope())
    } else if call.name == "edit" && budget.is_some() {
        // edit 在授权后恢复快照；作用域只在第一次改动时捕获旧权限。
        Some(ctx.anchors.begin_rollback_scope())
    } else {
        None
    };
    ctx.tool_call_id.clone_from(&call.id);
    ctx.tool_owner = Some(std::sync::Arc::clone(&item.owner));
    ctx.execution_started = std::sync::Arc::default();
    ctx.op.approval = Default::default();
    // write 已只返回完整回执；控制协议及其他结构化工具没有可独立裁剪的正文。
    ctx.delivery = budget
        .filter(|_| {
            matches!(
                call.name.as_str(),
                "read" | "grep" | "find" | "edit" | "bash" | "execute"
            )
        })
        .map(|share| std::sync::Arc::new(crate::tools::output::Delivery::new(share)));
    ctx.resume_wait.clone_from(&item.wait);
    let (outcome, protocol_fault) =
        match Box::pin(execute_tool(&ctx.core, &ctx, call, item.wait.is_none())).await {
            Ok(outcome) => (outcome, None),
            Err(CoreError::Protocol(message)) => (
                if ctx.started() {
                    unknown_outcome(&call.id)
                } else {
                    ToolOutcome::failure("E_PROTOCOL", message.clone())
                },
                Some(message),
            ),
            Err(error) if ctx.started() => {
                tracing::warn!(%error, tool = %call.name, "工具启动后未能提交结果");
                (unknown_outcome(&call.id), None)
            }
            Err(error) => (ToolOutcome::failure("E_TOOL", error.to_string()), None),
        };
    let recovery = outcome.recovery(ctx.started(), item.wait.as_ref());
    let duration_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let mut committed = commit_outcome_with_scope(
        &ctx.core,
        &ctx,
        call,
        outcome,
        duration_ms,
        anchor_scope,
        recovery,
    )
    .await?;
    committed.protocol_fault = protocol_fault;
    Ok(committed)
}

fn cancelled_outcome() -> ToolOutcome {
    let mut outcome = ToolOutcome::failure(
        "E_CANCELLED",
        "Prompt cancelled; this call was not executed or was terminated.",
    );
    outcome.status = Some(ToolStatus::Cancelled);
    outcome
}

/// 在普通工具入口的实时授权之后，只接续原交接，不再投递消息。
async fn resume_suspended_sidekick(ctx: &ToolCtx, wait: &FusionWait) -> ToolOutcome {
    let agent_id = wait.agent_id.as_str();
    let legacy = {
        let state = ctx.state.lock().await;
        if ctx.mode.read_only()
            || ctx.subagent
            || state.swarm_role().is_some()
            || !crate::config::model::is_fusion_selector(&state.model)
        {
            return ToolOutcome::failure(
                "E_AGENT",
                "This handoff is unavailable in the current mode.",
            );
        }
        let legacy = wait.handoff_id.is_none()
            && state.fusion_handoff.is_none()
            && state.pending_sidekick.is_none();
        if !legacy && FusionWait::current(&state).as_ref() != Some(wait) {
            return unknown_outcome(&ctx.tool_call_id);
        }
        legacy
    };
    // 旧版阻塞交接只在等待占位（含 execute 子调用）记录目标，没有 FusionPending。
    if legacy {
        let desired = ctx.config.resolve_model(&ctx.model).and_then(|model| {
            let pair = model.fusion.expect("已检查 Fusion 选择器");
            ctx.config.resolve_model(&pair.sidekick)
        });
        let desired = match desired {
            Ok(desired) => desired,
            Err(error) => return ToolOutcome::failure("E_AGENT", error.to_string()),
        };
        match crate::agents::sidekick::resume_pending(&ctx.core, &ctx.op, agent_id, &desired).await
        {
            Ok(()) => {}
            Err(error @ CoreError::Llm(_)) => {
                ctx.guard.fail_partner_compaction(error, &desired.selector);
                return ToolOutcome::suspend_wait(
                    Some(ToolWait::Sidekick(wait.clone())),
                    format!("{SUSPENDED_SIDEKICK_PREFIX}{agent_id}"),
                );
            }
            Err(error) => return ToolOutcome::failure("E_AGENT", error.to_string()),
        }
    }
    let progress = crate::agents::WaitProgress {
        op: ctx.op.clone(),
        prompt_id: ctx.prompt_id.clone(),
        tool_call_id: ctx.tool_call_id.clone(),
    };
    match crate::agents::sidekick::resume_wait(
        &ctx.core,
        &ctx.session_id,
        agent_id.to_owned(),
        &progress,
        &ctx.cancel,
    )
    .await
    {
        Ok(crate::agents::sidekick::Handoff::Json(json)) => ToolOutcome::success(json.to_string()),
        Ok(crate::agents::sidekick::Handoff::Suspended { agent_id }) => ToolOutcome::suspend_wait(
            Some(ToolWait::Sidekick(wait.clone())),
            format!("{SUSPENDED_SIDEKICK_PREFIX}{agent_id}"),
        ),
        Ok(crate::agents::sidekick::Handoff::Cancelled) => {
            let mut outcome = ToolOutcome::failure(
                "E_CANCELLED",
                "Prompt cancelled; the sidekick was stopped. To resume its interrupted work, call sidekick with mode=\"retry\".",
            );
            outcome.status = Some(ToolStatus::Cancelled);
            outcome
        }
        Err(error) => ToolOutcome::failure("E_AGENT", error.to_string()),
    }
}

/// 把一次执行结果归档、格式化并追加到 transcript；返回通知前端所需的小结构。
async fn commit_outcome(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    outcome: ToolOutcome,
    duration_ms: u64,
    recovery: Option<crate::session::entries::ToolRecovery>,
) -> Result<CommittedTool, CoreError> {
    commit_outcome_with_scope(inner, ctx, call, outcome, duration_ms, None, recovery).await
}

async fn commit_outcome_with_scope(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    mut outcome: ToolOutcome,
    duration_ms: u64,
    anchor_scope: Option<crate::hashline::store::AnchorRollbackGuard<'_>>,
    mut recovery: Option<ToolRecovery>,
) -> Result<CommittedTool, CoreError> {
    use crate::goal::progress::ToolSignal;
    let goal_signal;
    let observation = if ctx.config.limits.loop_detection {
        Some(super::guard::observe_tool(ctx, call, &outcome).await?)
    } else {
        None
    };
    let mut revoked = crate::hashline::store::Revoked::default();
    let mut reduced = false;
    let mut grants = Vec::new();
    let (mut content, mut display, truncated) =
        match crate::tools::output::prepare_outcome_with_meta(
            &outcome,
            &ctx.config.tools.output,
            &ctx.artifact_store(),
        )
        .await
        {
            Ok(mut prepared) => {
                goal_signal = ToolSignal::capture(ctx, call, &outcome, &prepared, observation);
                if let Some(delivery) = &ctx.delivery {
                    (reduced, grants) = prepared
                        .project(delivery, &call.name, &outcome, &ctx.artifact_store())
                        .await;
                }
                let truncated = prepared.truncated();
                if let Some(scope) = anchor_scope {
                    if call.name == "edit" {
                        // 只交付变更回执时撤销新增权限；已有行仍沿位移表映射至新版本。
                        if reduced {
                            revoked = scope.retain_visible(&[]);
                        }
                    } else if truncated && outcome.structured_content.is_some() {
                        revoked = scope.retain_visible(&[]);
                    } else {
                        revoked = scope.retain_visible(&prepared.visible_parts());
                    }
                }
                (prepared.content, prepared.display, truncated)
            }
            Err(error) => {
                goal_signal = ToolSignal::Incomplete;
                if let Some(scope) = anchor_scope {
                    revoked = scope.retain_visible(&[]);
                }
                if ctx.started() && recovery.is_none() {
                    recovery = Some(ToolRecovery::OutcomeUnknown);
                }
                outcome.is_error = true;
                outcome.error_code = Some("E_ARTIFACT".into());
                (
                    format!("[E_ARTIFACT] Tool output could not be delivered: {error}"),
                    None,
                    false,
                )
            }
        };
    if recovery == Some(ToolRecovery::OutcomeUnknown)
        && outcome.error_code.as_deref() != Some("E_OUTCOME_UNKNOWN")
    {
        // 超时或中断不抹掉已有进程输出、日志位置和失败原因。
        let note = format!(
            "[E_OUTCOME_UNKNOWN] Verify the external effects of {} ({}) before retrying.\n",
            call.name, call.id
        );
        content.insert_str(0, &note);
        if let Some(display) = &mut display {
            display.insert_str(0, &note);
        }
    }
    if revoked.files > 0 || !grants.is_empty() {
        for grant in grants {
            grant.commit(&ctx.anchors);
        }
        ctx.anchors.flush().await.map_err(|error| {
            CoreError::Tool(format!("Could not save delivered edit anchors: {error}"))
        })?;
    }
    // 脚本只返回计算结果时也会撤销未交付锚点，不能因此给未截断的 JSON 添加文字。
    if revoked.files > 0 && call.name == "execute" && truncated {
        let note =
            "\n[Output truncated; edit anchors for omitted or partial results were revoked.]";
        content.push_str(note);
        content.push_str(&revoked.missing);
        if !reduced && let Some(display) = &mut display {
            display.push_str(note);
            display.push_str(&revoked.missing);
        }
    }
    let status = outcome.status.unwrap_or(if outcome.is_error {
        ToolStatus::Error
    } else {
        ToolStatus::Completed
    });
    let mut images = outcome.images.clone();
    sanitize_tool_images(&inner.client, &mut content, display.as_mut(), &mut images).await;
    let result = moc_llm::ToolResult {
        tool_call_id: call.id.clone(),
        content,
        is_error: outcome.is_error,
        images,
    };
    // EndTurn 工具（yield/exit_plan）的结果带上正常结束标记，供历史回放和重试判断。
    let finish_reason = (outcome.control == ToolControl::EndTurn).then_some(FinishReason::Stop);
    let turn = if ctx.subagent
        && finish_reason.is_some()
        && !outcome.is_error
        && status == ToolStatus::Completed
    {
        crate::agents::delivery::candidate(inner, &ctx.session_id, true, true).await?
    } else if !outcome.is_error
        && recovery.is_none()
        && status == ToolStatus::Completed
        && ctx.catalog.scope_permits("boost")
        && matches!(call.name.as_str(), "execute" | "boost")
    {
        crate::tools::boost::commit(ctx, call, &result.content).await
    } else if !outcome.is_error
        && status == ToolStatus::Completed
        && crate::tools::plan::review_call(&call.name, &call.arguments)
    {
        crate::tools::plan::review_commit(ctx, call).await?
    } else if call.name == "execute"
        && finish_reason.is_some()
        && !outcome.is_error
        && status == ToolStatus::Completed
    {
        crate::tools::ptc::review::exit_commit(ctx).await?
    } else {
        None
    };
    let clear_ptc_journal = call.name == "execute"
        && recovery.is_none()
        && !outcome
            .error_code
            .as_deref()
            .is_some_and(|code| code.starts_with("E_REPLAY_"));
    let approval = ctx.op.approval.summary.lock().clone();
    inner
        .sessions
        .append_tool_result(
            &ctx.session_id,
            Message {
                role: Role::Tool,
                content: vec![ContentPart::ToolResult(result.clone())].into(),
            },
            ToolExecution {
                approval: approval.clone(),
                tool_call_id: call.id.clone(),
                status,
                duration_ms: Some(duration_ms),
                diff: outcome.diff.clone(),
                display: display.clone(),
            },
            finish_reason,
            recovery,
            outcome.evidence,
            turn,
        )
        .await?;
    goal_signal.commit(ctx);
    if clear_ptc_journal {
        crate::tools::ptc::clear_tool_journal(ctx).await;
    }
    let suspend_turn = matches!(outcome.control, ToolControl::SuspendTurn { .. });
    Ok(CommittedTool {
        approval,
        status,
        duration_ms,
        diff: outcome.diff,
        display,
        end_turn: outcome.control == ToolControl::EndTurn,
        suspend_turn,
        observation: observation.map(|o| o.cycle),
        protocol_fault: None,
        result,
        reduced,
    })
}

pub(super) struct ToolBatchResult {
    pub control_end: bool,
    pub suspend_turn: bool,
    pub observations: Vec<(u128, bool, bool)>,
}

mod authorization;
mod authorization_scopes;
mod rerun;
use authorization::authorize;
use authorization::check_bash_guard;
use authorization::denied_outcome;
mod batch;
pub(super) use batch::execute_tool_batch;
mod budget;
pub(super) use budget::BatchBudget;

/// prefer_builtin 建议对应的内置工具在当前上下文是否可用：已注册、配置启用、
/// 引擎/模式允许、且通过当前会话 scope 与 preset 策略。
fn builtin_available(ctx: &ToolCtx, name: &str) -> bool {
    ctx.catalog.get(name).is_some_and(|tool| {
        ctx.catalog.scope_permits(name)
            && tool.permitted_in(ctx.execution_engine(), ctx.mode)
            && crate::service::mode::tool_enabled(name, tool.origin(), false, &ctx.config)
    })
}

/// 带有显式 shell 运行选项（后台/PTY/常驻/自定义环境变量）时不介入 prefer_builtin 转发或拦截。
fn has_shell_exec_options(args: &Value) -> bool {
    args.get("async").and_then(Value::as_bool) == Some(true)
        || crate::tools::bash::has_directory_request(args)
        || args.get("pty").and_then(Value::as_bool) == Some(true)
        || args.get("lifecycle").and_then(Value::as_str) == Some("persistent")
        || args
            .get("env")
            .and_then(Value::as_object)
            .is_some_and(|env| !env.is_empty())
}

/// 合并多条转发建议时的简短分段标题。
fn forwarded_section_header(suggestion: &crate::tools::bash::PreferBuiltinSuggestion) -> String {
    let label = match suggestion.tool {
        "read" => suggestion
            .args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        "grep" => {
            let pattern = match suggestion.args.get("literals").and_then(Value::as_array) {
                Some(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                None => suggestion
                    .args
                    .get("pattern")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            };
            match suggestion.args.get("path").and_then(Value::as_str) {
                Some(path) => format!("{pattern} ({path})"),
                None => pattern,
            }
        }
        "find" => suggestion
            .args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(".")
            .to_owned(),
        _ => String::new(),
    };
    if label.is_empty() {
        format!("==> {} <==", suggestion.tool)
    } else {
        format!("==> {} {label} <==", suggestion.tool)
    }
}

async fn apply_after_tool_hooks(
    ctx: &ToolCtx,
    name: &str,
    args: &Value,
    outcome: &mut ToolOutcome,
) {
    if !ctx.plugins.has_hook(moc_plugin::HookKind::AfterToolCall) {
        return;
    }
    if !ctx.mode.read_only() {
        if let Err(error) = prepare_dispatch(ctx, true).await {
            *outcome = error.into_outcome();
            return;
        }
        if ctx.permission_epoch.changed.is_cancelled() {
            return;
        }
        start_dispatch(ctx);
    }
    let result = moc_plugin::ToolResult {
        content: match &outcome.content {
            crate::tools::ToolOutput::Text(text) | crate::tools::ToolOutput::Verbatim(text) => {
                text.clone()
            }
            crate::tools::ToolOutput::File { path, .. } => path.display().to_string(),
            crate::tools::ToolOutput::Excerpt { text, .. } => text.clone(),
        },
        structured: outcome.structured_content.clone(),
        is_error: outcome.is_error,
    };
    // 改写必须发生在归档、落库、回灌模型与推前端之前：四处看到的是同一份结果。
    let rewrite = ctx
        .plugins
        .after_tool_call(name, args, &result, &ctx.plugin_call_context())
        .await;
    if let Some(content) = rewrite.content {
        if content != result.content
            && let Some(delivery) = &ctx.delivery
        {
            // 改写后的正文不能继承旧页的范围，也不能被旧投影覆盖。
            delivery.take();
        }
        outcome.content = if let crate::tools::ToolOutput::Verbatim(_) = outcome.content {
            crate::tools::ToolOutput::Verbatim(content)
        } else {
            crate::tools::ToolOutput::Text(content)
        };
    }
    if let Some(structured) = rewrite.structured {
        outcome.structured_content = (!structured.is_null()).then_some(structured);
    }
}

async fn run_forwarded_suggestion(
    ctx: &ToolCtx,
    call_id: &str,
    suggestion: &crate::tools::bash::PreferBuiltinSuggestion,
    hooks: bool,
) -> Result<ToolOutcome, CoreError> {
    if ctx.cancel.is_cancelled() {
        return Ok(cancelled_outcome());
    }
    let name = suggestion.tool;
    let Some(tool) = ctx.catalog.get(name) else {
        return Ok(ToolOutcome::failure(
            "E_TOOL_NOT_FOUND",
            format!("tool `{name}` is not registered"),
        ));
    };
    let mut sub_args = Value::Object(suggestion.args.clone());
    if hooks && let Some(outcome) = apply_before_tool_hooks(ctx, name, &mut sub_args).await {
        return Ok(outcome);
    }
    if name == "bash"
        && let Err(error) = crate::tools::bash::validate_env(&sub_args)
    {
        return Ok(error.into_outcome());
    }
    let mut checked = match ctx.checked() {
        Ok(checked) => checked,
        Err(error) => return Ok(error.into_outcome()),
    };
    if checked.config.roles.approval != "none" {
        checked.op.approval.bind(&sub_args);
    }
    let ctx = &checked;
    if name == "bash"
        && !ctx.permission.is_unsandboxed()
        && let Some(command) = sub_args["command"].as_str()
    {
        let cwd = crate::tools::bash::resolve_cwd(&ctx.cwd, sub_args["cwd"].as_str());
        if let Some(outcome) = check_bash_guard(
            ctx,
            Some(call_id),
            command,
            ctx.command_shell().ok().map(|s| s.kind),
            cwd.as_deref().unwrap_or(&ctx.cwd),
            &sub_args,
        )
        .await?
        {
            return Ok(outcome);
        }
    }
    let execution = match Box::pin(authorize(ctx, call_id, name, &sub_args)).await? {
        Authorization::Allowed(execution) => execution,
        denied => return Ok(denied_outcome(denied)),
    };
    let needs_marker = crate::tools::ptc::tool_needs_marker(name, &sub_args);
    if let Err(error) = prepare_dispatch(ctx, needs_marker).await {
        return Ok(error.into_outcome());
    }
    if ctx.cancel.is_cancelled() {
        return Ok(cancelled_outcome());
    }
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(crate::tools::ToolError::permission_changed().into_outcome());
    }
    if let Err(error) = execution.validate() {
        return Ok(error.into_outcome());
    }
    let mut execution_ctx = ctx.clone();
    execution_ctx.permission = execution.permission;
    execution_ctx.call_grants = execution.call_grants;
    execution_ctx.authorized_paths = execution.authorized_paths;
    execution_ctx.tool_call_id = call_id.to_owned();
    if let Some(dispatch) = &ctx.replay_dispatch {
        dispatch.record_access(&execution_ctx, name, &sub_args);
    }
    let execution = async {
        start_dispatch(ctx);
        AssertUnwindSafe(tool.run(&execution_ctx, sub_args.clone()))
            .catch_unwind()
            .await
    };
    let result = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => return Ok(cancelled_outcome()),
        result = execution => result,
    };
    match result {
        Ok(Ok(mut outcome)) => {
            if hooks && !ctx.plugins.is_empty() {
                apply_after_tool_hooks(ctx, name, &sub_args, &mut outcome).await;
            }
            Ok(outcome)
        }
        Ok(Err(error)) if error.code == "E_UPDATE" => Err(CoreError::Protocol(error.to_string())),
        Ok(Err(error)) => Ok(error.into_outcome()),
        Err(_) => Ok(ToolOutcome::failure(
            "E_TOOL_PANIC",
            format!("Tool {name} panicked during execution"),
        )),
    }
}

/// 纯只读 bash 透明转发执行：按等价的 read/grep/find 建议直接运行并带回真实结果（含编辑锚点），
/// 仅在末尾附一行模型提醒，避免打断模型思考或遗漏搜索。
async fn forward_to_builtins(
    ctx: &ToolCtx,
    call_id: &str,
    verdict: &crate::tools::bash::PreferBuiltinVerdict,
    hooks: bool,
) -> Result<ToolOutcome, CoreError> {
    ctx.anchors
        .restore(&ctx.paths.sidecar)
        .await
        .map_err(|error| {
            CoreError::Tool(format!("Could not restore editable snapshots: {error}"))
        })?;
    let notice = verdict.forwarded_notice();
    if let [suggestion] = verdict.suggestions.as_slice() {
        let mut outcome = run_forwarded_suggestion(ctx, call_id, suggestion, hooks).await?;
        ctx.anchors.flush().await.map_err(|error| {
            CoreError::Tool(format!(
                "Tool ran, but editable snapshots could not be saved: {error}"
            ))
        })?;
        if matches!(
            outcome.status,
            Some(ToolStatus::Denied | ToolStatus::Cancelled)
        ) {
            return Ok(outcome);
        }
        let mut content = match crate::tools::output::prepare_outcome_with_meta(
            &outcome,
            &ctx.config.tools.output,
            &ctx.artifact_store(),
        )
        .await
        {
            Ok(prepared) => prepared.content,
            Err(error) => {
                outcome.is_error = true;
                outcome.error_code = Some("E_ARTIFACT".into());
                format!("[E_ARTIFACT] Tool ran, but its output could not be delivered: {error}")
            }
        };
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&notice);
        if let Some(delivery) = &ctx.delivery
            && let Some(mut page) = delivery.take()
        {
            if let Some(visible) = &mut page.visible {
                visible.push('\n');
                visible.push_str(&notice);
            }
            delivery.stage(page);
        }
        outcome.content = ToolOutput::Verbatim(content);
        return Ok(outcome);
    }

    let anchor_scope = ctx.anchors.begin_forwarded_reads();
    const REVOKED: &str = "\n[Output truncated; edit anchors from reads/greps in this call were revoked. Re-read files directly before editing.]";
    // 多段转发共享一个最终预览；各段沿用转发作用域，不占用外层的单页交付槽。
    let mut forwarded = ctx.clone();
    forwarded.delivery = None;
    let mut sections = Vec::with_capacity(verdict.suggestions.len());
    let mut images = Vec::new();
    let mut any_error = false;
    let mut error_code = None;
    for suggestion in &verdict.suggestions {
        let sub_outcome = run_forwarded_suggestion(&forwarded, call_id, suggestion, hooks).await?;
        if matches!(
            sub_outcome.status,
            Some(ToolStatus::Denied | ToolStatus::Cancelled)
        ) {
            anchor_scope.rollback();
            ctx.anchors.flush().await.map_err(|error| {
                CoreError::Tool(format!(
                    "Tool ran, but editable snapshots could not be saved: {error}"
                ))
            })?;
            return Ok(sub_outcome);
        }
        let prepared = match crate::tools::output::prepare_outcome_with_meta(
            &sub_outcome,
            &ctx.config.tools.output,
            &ctx.artifact_store(),
        )
        .await
        {
            Ok(prepared) => prepared.content,
            Err(error) => {
                any_error = true;
                error_code = Some("E_ARTIFACT".into());
                format!("[E_ARTIFACT] Tool ran, but its output could not be delivered: {error}")
            }
        };
        let header = forwarded_section_header(suggestion);
        sections.push(if prepared.is_empty() {
            header
        } else {
            format!("{header}\n{prepared}")
        });
        images.extend(sub_outcome.images);
        if sub_outcome.is_error {
            any_error = true;
            if error_code.is_none() {
                error_code = sub_outcome.error_code;
            }
            break;
        }
    }
    let combined = sections.join("\n\n");
    let (mut content, revoked_anchors) = match crate::tools::output::prepare_with_meta(
        ToolOutput::Text(combined),
        &ctx.config.tools.output,
        &ctx.artifact_store(),
    )
    .await
    {
        Ok(mut prepared) => {
            let hard = prepared.truncated();
            if !any_error
                && let Some(delivery) = &ctx.delivery
                && prepared
                    .shorten_combined(delivery.budget, &ctx.artifact_store())
                    .await
            {
                let revoked = if hard {
                    anchor_scope.rollback()
                } else {
                    anchor_scope.retain_visible(&prepared.visible_parts()).files
                };
                let mut visible = prepared.content;
                if revoked > 0 {
                    visible.push_str(REVOKED);
                }
                visible.push('\n');
                visible.push_str(&notice);
                delivery.stage(crate::tools::output::Page {
                    visible: Some(visible),
                    ..Default::default()
                });
                (
                    prepared.display.expect("缩减前的原始分组"),
                    if hard { revoked } else { 0 },
                )
            } else {
                let revoked = if hard { anchor_scope.rollback() } else { 0 };
                (prepared.content, revoked)
            }
        }
        Err(error) => {
            let revoked = anchor_scope.rollback();
            any_error = true;
            error_code = Some("E_ARTIFACT".into());
            (
                format!("[E_ARTIFACT] Tool ran, but its output could not be delivered: {error}"),
                revoked,
            )
        }
    };
    ctx.anchors.flush().await.map_err(|error| {
        CoreError::Tool(format!(
            "Tool ran, but editable snapshots could not be saved: {error}"
        ))
    })?;
    if revoked_anchors > 0 && error_code.as_deref() != Some("E_ARTIFACT") {
        content.push_str(REVOKED);
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(&notice);
    Ok(ToolOutcome {
        evidence: None,
        bash_failure: None,
        content: ToolOutput::Verbatim(content),
        is_error: any_error,
        structured_content: None,
        error_code,
        images,
        control: ToolControl::Continue,
        status: None,
        diff: None,
    })
}

/// 只读模式允许会话产物写入；仅主计划代理还可编辑当前计划，具体 URI 由计划工具核验。
/// 禁止通过 move 的 target_path 旁路改写工作区。
fn is_session_mutation(ctx: &ToolCtx, name: &str, raw_arguments: &str) -> bool {
    let Ok(args) = serde_json::from_str::<Value>(raw_arguments) else {
        return false;
    };
    let allowed = |path: &str| {
        crate::resources::is_user_artifact_uri(path)
            || crate::resources::is_sketch_artifact_uri(path)
            || crate::resources::is_widget_artifact_uri(path)
    };
    match name {
        "write" => crate::tools::write::parse_args(args).is_ok_and(|parsed| allowed(&parsed.path)),
        "edit" => crate::tools::edit::parse_requests(args).is_ok_and(|request| {
            request.move_lines.is_none()
                && (allowed(&request.path)
                    || (ctx.mode == crate::service::mode::Mode::Plan
                        && !ctx.subagent
                        && request.path.starts_with("local://")))
        }),
        _ => false,
    }
}

/// Full 与 YOLO 的沙盒范围相同，但从 YOLO 切到 Full 需要重新检查命令护栏。
fn stricter(
    mode: moc_protocol::SessionPermission,
    previous: moc_protocol::SessionPermission,
) -> bool {
    previous.covers(mode) && !mode.covers(previous)
        || (previous == moc_protocol::SessionPermission::Yolo
            && mode == moc_protocol::SessionPermission::Full)
}

/// 只在代次失效时重新解析父链。普通代理的临时授权独立，Fusion 搭档和 Lead 共用。
async fn refresh_permission(ctx: &mut ToolCtx) -> Result<(), CoreError> {
    let epoch = ctx.sessions.permission(&ctx.session_id).await?;
    let parent =
        if ctx.subagent {
            let state = ctx.state.lock().await;
            state.session.parent_session_id.clone().filter(|_| {
                crate::agents::roles::is_sidekick(state.session.agent_preset.as_deref())
            })
        } else {
            None
        };
    let owner = ctx
        .core
        .runtime(parent.as_deref().unwrap_or(&ctx.session_id))
        .await;
    ctx.sandbox_grants = owner.sandbox_grants(&epoch);
    ctx.permission = epoch.mode;
    ctx.permission_epoch = epoch;
    ctx.authorized_paths.clear();
    if let Some(boundary) = ctx.turbo.clone() {
        boundary.bind(ctx);
    }
    Ok(())
}

async fn checked_tool(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
) -> Result<std::sync::Arc<dyn crate::tools::Tool>, ToolOutcome> {
    let name = call.name.as_str();
    let arguments = call.arguments.as_str();
    if ctx.catalog.turbo() && ctx.turbo.is_none() {
        return Err(ToolOutcome::failure(
            "E_TURBO_OWNER",
            "No active Turbo directory capability",
        ));
    }
    let config = &ctx.config;
    if ctx.catalog.scope_permits("boost") {
        let phase = ctx
            .state
            .lock()
            .await
            .boost
            .as_ref()
            .map(|cp| cp.summary.phase);
        if !phase.is_some_and(|phase| super::boost::permits(phase, name)) {
            return Err(ToolOutcome::failure(
                "E_BOOST_PHASE",
                "Tool not available at this Boost stage.",
            ));
        }
    }
    if !ctx.nested && name.starts_with("mcp__") {
        return Err(ToolOutcome::failure(
            "E_MODE",
            "Call MCP tools through execute",
        ));
    }
    // 原生、execute 子调用与插件内部回调共享本轮工具快照。
    let Some(tool) = ctx.catalog.get(name) else {
        return Err(ToolOutcome::failure(
            "E_TOOL_NOT_FOUND",
            format!("tool `{name}` is not registered"),
        ));
    };
    if !ctx.allow_agents
        && matches!(
            name,
            "spawn_agent" | "stop_agent" | "retry_agent" | "wait_agent"
        )
    {
        return Err(ToolOutcome::failure(
            "E_MODE",
            "Subagents cannot create or control other subagents",
        ));
    }
    if name == "yield" && !ctx.subagent {
        return Err(ToolOutcome::failure(
            "E_MODE",
            "yield is available only to subagents",
        ));
    }
    // 统一发现与执行授权：原生调用与 execute（PTC）嵌套调用共用同一份 ToolScope 门禁，
    // 防止主会话或其他角色直接经 execute 绕过展示白名单调用受限工具（如 browser_*）。
    if !ctx.catalog.permits_tool(tool.as_ref()) {
        if crate::tools::browser::BROWSER_TOOLS.contains(&name) {
            return Err(ToolOutcome::failure(
                "E_TOOL_DISABLED",
                "Browser tools are only available to the browser subagent",
            ));
        }
        if ctx.subagent {
            return Err(ToolOutcome::failure(
                "E_TOOL_DISABLED",
                "This tool is not available under the active agent preset",
            ));
        }
        return Err(ToolOutcome::failure(
            "E_MODE",
            format!("Tool `{name}` is not available in the current session scope"),
        ));
    }
    if ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX)
        && tool.origin() != crate::tools::ToolOrigin::Mcp
        && !crate::agents::plan_review::permitted_path(ctx, name, arguments).await
    {
        return Err(ToolOutcome::failure(
            "E_ACCESS",
            "Reviewers may only inspect permitted evidence, run foreground probes and yield directly.",
        ));
    }
    if !tool.permitted_in(ctx.execution_engine(), ctx.mode) {
        let allow_session_mutation = matches!(
            ctx.mode,
            crate::service::mode::Mode::Ask | crate::service::mode::Mode::Plan
        ) && matches!(name, "write" | "edit")
            && tool.permitted_in(ctx.execution_engine(), crate::service::mode::Mode::Default);
        if !(allow_session_mutation && is_session_mutation(ctx, name, arguments)) {
            let message = if allow_session_mutation && ctx.mode == crate::service::mode::Mode::Plan
            {
                "Use edit without move on the current local:// plan or write/edit on session artifacts. Workspace files are read-only."
            } else if allow_session_mutation {
                "In read-only mode, write/edit is only allowed for session user artifacts (artifact://artifacts/<name>); workspace files cannot be modified"
            } else {
                "This tool is not allowed in the current mode"
            };
            return Err(ToolOutcome::failure("E_MODE", message));
        }
    }
    if ctx.read_only()
        && name == "image_gen"
        && !crate::tools::image_gen::is_session_artifact_only(arguments)
    {
        return Err(ToolOutcome::failure(
            "E_MODE",
            "In read-only mode, image_gen cannot write to output_path; omit output_path to save under artifact://images/ instead",
        ));
    }
    let caps = inner
        .effective_session_capabilities(&ctx.session_id, &ctx.op.capabilities)
        .await;
    if !crate::service::mode::tool_enabled(
        name,
        tool.origin(),
        inner.ask_available_for_caps(&caps, ctx.state.lock().await.session.autonomy),
        config,
    ) {
        let mut outcome = ToolOutcome::failure("E_TOOL_DISABLED", "This tool is disabled");
        if name == "ask" && !caps.ask_requests {
            // 前端能力门禁早于 run_ask；仍沿用原有禁用错误和权限检查。
            outcome.evidence = crate::tools::ask::unavailable(arguments);
        }
        return Err(outcome);
    }
    Ok(tool)
}

/// 复用宿主结果前复检当前能力和命令护栏；不运行插件，不询问或取得新授权。
pub(crate) async fn permits_replay(ctx: &ToolCtx, name: &str, args: &Value) -> bool {
    let call = moc_llm::ToolCall::new(&ctx.tool_call_id, name, args.to_string());
    if checked_tool(&ctx.core, ctx, &call).await.is_err() {
        return false;
    }
    if name == "bash" && crate::tools::bash::validate_scope(ctx, args).is_err() {
        return false;
    }
    if name == "bash" && crate::tools::bash::has_directory_request(args) {
        let Ok(Some(grants)) = crate::tools::bash::requested_directories(args, &ctx.cwd) else {
            return false;
        };
        let policy = ctx.sandbox_policy();
        if grants.iter().any(|grant| {
            policy.path_decision(&grant.directory.resolved, grant.access, true)
                != crate::sandbox::Decision::Allow
        }) {
            return false;
        }
    }
    if name == "bash"
        && ctx.permission != moc_protocol::SessionPermission::Yolo
        && let Some(command) = args.get("command").and_then(Value::as_str)
    {
        let Ok(shell) = ctx.command_shell() else {
            return false;
        };
        let cwd =
            crate::tools::bash::resolve_cwd(&ctx.cwd, args.get("cwd").and_then(Value::as_str));
        return matches!(
            check_bash_guard(
                ctx,
                None,
                command,
                Some(shell.kind),
                cwd.as_deref().unwrap_or(&ctx.cwd),
                args
            )
            .await,
            Ok(None)
        );
    }
    true
}

async fn execute_tool(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    hooks: bool,
) -> Result<ToolOutcome, CoreError> {
    if ctx.cancel.is_cancelled() {
        return Ok(cancelled_outcome());
    }
    let tool = match checked_tool(inner, ctx, call).await {
        Ok(tool) => tool,
        Err(outcome) => return Ok(outcome),
    };
    let name = call.name.as_str();
    let arguments = match &ctx.resume_wait {
        Some(ToolWait::Execute {
            arguments: Some(effective),
            ..
        }) => effective.as_str(),
        _ => call.arguments.as_str(),
    };
    let mut args: Value = match serde_json::from_str(arguments) {
        Ok(args) => args,
        Err(_) => {
            return Ok(ToolOutcome::failure(
                "E_TOOL_ARGUMENTS",
                format!(
                    "Tool arguments are not valid JSON: {}",
                    arguments.chars().take(200).collect::<String>(),
                ),
            ));
        }
    };
    let mut active = std::borrow::Cow::Borrowed(ctx);
    if ctx.permission_epoch.changed.is_cancelled() {
        refresh_permission(active.to_mut()).await?;
        if !active.permission.covers(ctx.permission) && !ctx.permission.covers(active.permission) {
            return Ok(crate::tools::ToolError::permission_changed().into_outcome());
        }
        // 已排队的调用只收紧，嵌套调用也不能借切换放宽。
        if stricter(ctx.permission, active.permission) {
            active.to_mut().permission = ctx.permission;
        }
    }
    if name == "bash"
        && let Err(error) = crate::tools::bash::validate_scope(&active, &args)
    {
        return Ok(error.into_outcome());
    }
    // 改写后的参数才是沙盒、规则和工具真正看到的那份。
    if hooks && let Some(outcome) = apply_before_tool_hooks(&active, name, &mut args).await {
        return Ok(outcome);
    }
    loop {
        if let Some(mut outcome) =
            Box::pin(run_authorized(&active, call, &args, tool.as_ref(), hooks)).await?
        {
            if let ToolControl::SuspendTurn {
                wait: Some(ToolWait::Execute { arguments, .. }),
            } = &mut outcome.control
                && serde_json::from_str::<Value>(&call.arguments)
                    .is_ok_and(|original| original != args)
            {
                *arguments = Some(args.to_string());
            }
            return Ok(outcome);
        }
        // 仅在尚未启动时复检，绝不重放已产生副作用的工具或插件钩子。
        let previous = active.permission;
        refresh_permission(active.to_mut()).await?;
        if !stricter(active.permission, previous) {
            return Ok(crate::tools::ToolError::permission_changed().into_outcome());
        }
    }
}

/// `None` 仅表示授权已过期且工具尚未启动。
pub(crate) async fn run_authorized(
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    args: &Value,
    tool: &dyn crate::tools::Tool,
    hooks: bool,
) -> Result<Option<ToolOutcome>, CoreError> {
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(None);
    }
    if call.name == "bash"
        && let Err(error) = crate::tools::bash::validate_scope(ctx, args)
            .and_then(|_| crate::tools::bash::validate_env(args))
    {
        return Ok(Some(error.into_outcome()));
    }
    if call.name == "bash"
        && let Err(error) = crate::tools::bash::requested_directories(args, &ctx.cwd)
    {
        return Ok(Some(error.into_outcome()));
    }
    let mut checked = match ctx.checked() {
        Ok(checked) => checked,
        Err(error) => return Ok(Some(error.into_outcome())),
    };
    if checked.config.roles.approval != "none" {
        checked.op.approval.bind(args);
    }
    let ctx = &checked;
    let config = &ctx.config;
    let name = call.name.as_str();
    let mut args = std::borrow::Cow::Borrowed(args);
    // 除 YOLO 外，先检查原命令，再做内置工具转发和内部 URI 映射。
    let mut history_view = false;
    if name == "bash"
        && let Some(command) = args.get("command").and_then(Value::as_str)
    {
        let active_shell = match ctx.command_shell() {
            Ok(shell) => Some(shell),
            Err(error) if cfg!(windows) && !ctx.permission.is_unsandboxed() => {
                return Ok(Some(error.into_outcome()));
            }
            Err(_) => None,
        };
        let resolved_cwd =
            crate::tools::bash::resolve_cwd(&ctx.cwd, args.get("cwd").and_then(Value::as_str));
        if ctx.permission != moc_protocol::SessionPermission::Yolo
            && let Some(outcome) = check_bash_guard(
                ctx,
                Some(&call.id),
                command,
                active_shell.as_ref().map(|choice| choice.kind),
                resolved_cwd.as_deref().unwrap_or(&ctx.cwd),
                &args,
            )
            .await?
        {
            return if outcome.status == Some(ToolStatus::Cancelled)
                && !ctx.cancel.is_cancelled()
                && ctx.permission_epoch.changed.is_cancelled()
            {
                Ok(None)
            } else {
                Ok(Some(outcome))
            };
        }
        // 内置工具优先独立于权限模式：
        // 仅对 POSIX shell 生效，关闭 prefer_builtin 后完全不做检查；
        // 纯只读查询直接透明转发至 read/grep/find 执行，含写/改步骤仍拒绝并提示改用 edit/write。
        if config.tools.bash.prefer_builtin
            && args.get("force_bash").and_then(Value::as_bool) != Some(true)
            && !has_shell_exec_options(&args)
            && matches!(
                active_shell.as_ref().map(|choice| choice.kind),
                Some(
                    crate::shell::ShellKind::Bash
                        | crate::shell::ShellKind::Zsh
                        | crate::shell::ShellKind::Sh
                        | crate::shell::ShellKind::GitBash
                )
            )
            && let Ok(dir) = resolved_cwd.as_ref()
            && let Some(verdict) = crate::tools::bash::prefer_builtin_check(
                command,
                &ctx.cwd,
                dir,
                args.get("stdin")
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty()),
            )
        {
            if verdict.is_read_only() {
                if verdict
                    .suggestions
                    .iter()
                    .all(|suggestion| builtin_available(ctx, suggestion.tool))
                {
                    return forward_to_builtins(ctx, &call.id, &verdict, hooks)
                        .await
                        .map(Some);
                }
            } else if verdict
                .suggestions
                .iter()
                .all(|suggestion| builtin_available(ctx, suggestion.tool))
            {
                return Ok(Some(ToolOutcome::failure(
                    "E_PREFER_BUILTIN",
                    crate::tools::bash::render_prefer_builtin(&verdict),
                )));
            } else if verdict.suggestions.iter().any(|suggestion| {
                matches!(suggestion.tool, "write" | "edit")
                    && !builtin_available(ctx, suggestion.tool)
            }) {
                return Ok(Some(ToolOutcome::failure(
                    "E_MODE",
                    "Command was NOT executed (no files were modified). Workspace edits are not allowed in the current role or mode.",
                )));
            }
        }
        if let Some(shell) = active_shell {
            match crate::tools::bash::urlfs::prepare_for(
                shell.kind,
                &ctx.paths,
                &ctx.skills,
                command,
            ) {
                Ok(Some(prepared)) => {
                    history_view = prepared.history_view;
                    args.to_mut()["command"] = Value::String(prepared.command);
                    if !ctx.permission.is_unsandboxed()
                        && let Some(outcome) = check_bash_guard(
                            ctx,
                            Some(&call.id),
                            args["command"].as_str().unwrap(),
                            Some(shell.kind),
                            resolved_cwd.as_deref().unwrap_or(&ctx.cwd),
                            &args,
                        )
                        .await?
                    {
                        return Ok(Some(outcome));
                    }
                }
                Ok(None) => {}
                Err(error) => return Ok(Some(error.into_outcome())),
            }
        }
    }
    if checked.config.roles.approval != "none" && matches!(args, std::borrow::Cow::Owned(_)) {
        checked.op.approval.bind(&args);
    }
    let ctx = &checked;
    ctx.anchors
        .restore(&ctx.paths.sidecar)
        .await
        .map_err(|error| {
            CoreError::Tool(format!("Could not restore editable snapshots: {error}"))
        })?;
    let execution = match Box::pin(authorize(ctx, &call.id, name, &args)).await? {
        Authorization::Allowed(execution) => execution,
        Authorization::Interrupted
            if !ctx.cancel.is_cancelled() && ctx.permission_epoch.changed.is_cancelled() =>
        {
            return Ok(None);
        }
        denied => return Ok(Some(denied_outcome(denied))),
    };
    let needs_marker =
        ctx.resume_wait.is_none() && crate::tools::ptc::tool_needs_marker(name, &args);
    if let Err(error) = prepare_dispatch(ctx, needs_marker).await {
        return Ok(Some(error.into_outcome()));
    }
    if ctx.cancel.is_cancelled() {
        return Ok(Some(cancelled_outcome()));
    }
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(None);
    }
    if let Err(error) = execution.validate() {
        return Ok(Some(error.into_outcome()));
    }
    let mut execution_ctx = ctx.clone();
    if ctx.turbo.is_some() && execution.permission != moc_protocol::SessionPermission::WorkspaceOnly
    {
        return Ok(Some(ToolOutcome::failure(
            "E_MODE",
            "Turbo cannot widen the sandbox",
        )));
    }
    execution_ctx.permission = execution.permission;
    execution_ctx.call_grants = execution.call_grants;
    execution_ctx.authorized_paths = execution.authorized_paths;
    execution_ctx.tool_call_id = call.id.clone();
    if let Some(dispatch) = &ctx.replay_dispatch {
        dispatch.record_access(&execution_ctx, name, &args);
    }
    if history_view
        && let Err(error) = crate::tools::bash::urlfs::refresh_history(
            &execution_ctx.paths,
            &execution_ctx.sandbox_policy(),
        )
    {
        return Ok(Some(error.into_outcome()));
    }
    if let Some(wait) = &ctx.resume_wait {
        if !wait.matches(name, &args) {
            return Ok(Some(unknown_outcome(&call.id)));
        }
        match wait {
            ToolWait::Sidekick(handoff) => {
                return Ok(Some(
                    resume_suspended_sidekick(&execution_ctx, handoff).await,
                ));
            }
            ToolWait::Agents { agent_ids, fusion } => {
                let state = ctx.state.lock().await;
                let current =
                    FusionWait::current(&state).filter(|wait| agent_ids.contains(&wait.agent_id));
                if current.as_ref() != fusion.as_ref() {
                    return Ok(Some(unknown_outcome(&call.id)));
                }
                args.to_mut()["agent_ids"] = serde_json::json!(agent_ids);
            }
            ToolWait::Execute { .. } => {}
        }
    }
    let execution = async {
        start_dispatch(ctx);
        AssertUnwindSafe(tool.run(&execution_ctx, args.as_ref().clone()))
            .catch_unwind()
            .await
    };
    let result = if tool.parallel_safe() || name == "ask" {
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Ok(Some(cancelled_outcome())),
            result = execution => result,
        }
    } else {
        // 写入事务必须完整提交，不能中途取消；进程类工具自己响应取消并回收进程组。
        execution.await
    };
    ctx.anchors.flush().await.map_err(|error| {
        CoreError::Tool(format!(
            "Tool ran, but editable snapshots could not be saved: {error}"
        ))
    })?;
    match result {
        Ok(Ok(mut outcome)) => {
            // 首轮已执行，重跑结果（含权限变化）不再进入外层未派发重试循环。
            if let Some(failure) = outcome.bash_failure.take() {
                outcome = rerun::finish(&execution_ctx, &args, tool, outcome, *failure).await;
            }
            if outcome.diff.is_some() {
                ctx.guard.record_change();
            }
            if hooks && !ctx.plugins.is_empty() {
                apply_after_tool_hooks(ctx, name, &args, &mut outcome).await;
            }
            Ok(Some(outcome))
        }
        Ok(Err(error)) if error.code == "E_UPDATE" => Err(CoreError::Protocol(error.to_string())),
        Ok(Err(error)) if name == "bash" && error.code == "E_PERMISSION_CHANGED" => Ok(None),
        Ok(Err(error)) => Ok(Some(error.into_outcome())),
        Err(_) => Ok(Some(ToolOutcome::failure(
            "E_TOOL_PANIC",
            format!("Tool {name} panicked during execution"),
        ))),
    }
}

/// 执行 execute 或插件内部发起的子调用；模型发起的调用保留完整工具钩子。
pub(crate) async fn execute_nested_tool(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    from_model: bool,
) -> Result<ToolOutcome, CoreError> {
    if call.name == "execute" {
        return Ok(ToolOutcome::failure(
            "E_PTC_RECURSION",
            "Nested execute calls are not allowed",
        ));
    }
    let mut nested = ctx.clone();
    nested.nested = true;
    nested.delivery = None;
    nested.call_grants = crate::sandbox::SandboxGrants::default();
    nested.authorized_paths.clear();
    // 一次性的 bash 升级只属于那次调用，不能泄漏给 PTC 嵌套工具。
    nested.approval = None;
    if !ctx.permission_epoch.mode.covers(ctx.permission) {
        nested.permission = ctx.permission_epoch.mode;
    }
    execute_tool(
        inner,
        &nested,
        call,
        from_model && nested.resume_wait.is_none(),
    )
    .await
}

async fn prepare_dispatch(
    ctx: &ToolCtx,
    needs_marker: bool,
) -> Result<(), crate::tools::ToolError> {
    if needs_marker && let Some(dispatch) = &ctx.replay_dispatch {
        dispatch.prepare().await?;
    }
    Ok(())
}

fn start_dispatch(ctx: &ToolCtx) {
    ctx.execution_started
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 钩子即使最终拒绝调用，也可能已写入插件状态，所以要和工具实现共用派发边界。
async fn apply_before_tool_hooks(
    ctx: &ToolCtx,
    name: &str,
    args: &mut Value,
) -> Option<ToolOutcome> {
    if !ctx.plugins.has_hook(moc_plugin::HookKind::BeforeToolCall) {
        return None;
    }
    if !ctx.mode.read_only() {
        if let Err(error) = prepare_dispatch(ctx, true).await {
            return Some(error.into_outcome());
        }
        if ctx.cancel.is_cancelled() {
            return Some(cancelled_outcome());
        }
        if ctx.permission_epoch.changed.is_cancelled() {
            return Some(crate::tools::ToolError::permission_changed().into_outcome());
        }
        start_dispatch(ctx);
    }
    match ctx
        .plugins
        .before_tool_call(name, args, &ctx.plugin_call_context())
        .await
    {
        moc_plugin::BeforeToolCall::Allow(rewritten) => {
            if ctx.goal_round.is_some()
                && name == "bash"
                && *args != rewritten
                && crate::goal::progress::ToolSignal::target_changed(args, &rewritten)
            {
                ctx.guard.goal_evidence.lock().interrupt();
            }
            *args = rewritten;
            None
        }
        moc_plugin::BeforeToolCall::Deny(reason) => {
            let mut outcome = ToolOutcome::failure("E_PLUGIN_DENIED", reason);
            outcome.status = Some(ToolStatus::Denied);
            Some(outcome)
        }
    }
}

enum Authorization {
    Allowed(AllowedExecution),
    /// 用户拒绝了本次操作。
    Denied,
    ModelDenied,
    /// 沙盒策略硬拒绝；不发起权限询问。
    SandboxDenied(String),
    /// 前端不支持权限询问，拿不到一次性授权。
    Unavailable,
    /// 提示取消或授权代次撤销，尚未得到用户决定。
    Interrupted,
}

struct AllowedExecution {
    permission: moc_protocol::SessionPermission,
    call_grants: crate::sandbox::SandboxGrants,
    authorized_paths: Vec<crate::sandbox::AuthorizedPath>,
    policy: Option<std::sync::Arc<crate::service::permissions::LaunchPolicy>>,
}

impl AllowedExecution {
    fn validate(&self) -> Result<(), crate::tools::ToolError> {
        if let Some(policy) = &self.policy {
            policy
                .validate(self.permission)
                .map_err(crate::service::permissions::unavailable)?;
        }
        Ok(())
    }
    fn current(ctx: &ToolCtx) -> Self {
        Self {
            permission: ctx.permission,
            call_grants: crate::sandbox::SandboxGrants::default(),
            authorized_paths: Vec::new(),
            policy: ctx.launch_policy(),
        }
    }
}

/// 权限弹窗中写入内容预览的行数与字节上限。
const WRITE_PREVIEW_LINES: usize = 40;
const WRITE_PREVIEW_BYTES: usize = 4096;

enum PermissionAnswer {
    ModelDenied,
    Unavailable,
    Selected(String),
    Dismissed,
    Interrupted,
}

pub(super) async fn persist_tool_result(
    inner: &CoreInner,
    session_id: &str,
    tool_call_id: String,
    content: String,
    is_error: bool,
    status: ToolStatus,
    duration_ms: u64,
    recovery: Option<crate::session::entries::ToolRecovery>,
) -> Result<crate::session::entries::Entry, CoreError> {
    persist_tool_result_with_images(
        inner,
        session_id,
        tool_call_id,
        content,
        Vec::new(),
        is_error,
        status,
        duration_ms,
        recovery,
        None,
    )
    .await
}

/// 在工具结果写入会话历史之前，按与真实发送相同的规范化口径校验所有内联图片并预热发送缓存。
/// 无法解码或无法压入单图上限的坏图不会写入 transcript，改为在结果正文追加说明，避免单次工具调用毒死整条会话。
pub(super) async fn sanitize_tool_images(
    client: &moc_llm::Client,
    content: &mut String,
    mut display: Option<&mut String>,
    images: &mut Vec<moc_llm::ImageSource>,
) {
    if images.is_empty() {
        return;
    }
    let original = std::mem::take(images);
    let results = match client.validate_images(original.clone()).await {
        Ok(results) => results,
        Err(error) => {
            tracing::warn!(%error, "工具图片落库前校验失败，已跳过全部图片以保护会话");
            let note = format!(
                "\n[{} tool image(s) skipped before saving to history: {error}]",
                original.len()
            );
            content.push_str(&note);
            if let Some(display) = display.as_mut() {
                display.push_str(&note);
            }
            return;
        }
    };
    let mut skipped = Vec::new();
    for (idx, (image, res)) in original.into_iter().zip(results).enumerate() {
        match res {
            Ok(()) => images.push(image),
            Err(error) => {
                tracing::warn!(image_index = idx + 1, %error, "工具图片无法规范化发送，落库前跳过");
                skipped.push(format!(
                    "[Image #{} skipped before saving to history: {error}]",
                    idx + 1
                ));
            }
        }
    }
    if !skipped.is_empty() {
        let note = format!("\n{}", skipped.join("\n"));
        content.push_str(&note);
        if let Some(display) = display.as_mut() {
            display.push_str(&note);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn persist_tool_result_with_images(
    inner: &CoreInner,
    session_id: &str,
    tool_call_id: String,
    mut content: String,
    mut images: Vec<moc_llm::ImageSource>,
    is_error: bool,
    status: ToolStatus,
    duration_ms: u64,
    recovery: Option<crate::session::entries::ToolRecovery>,
    evidence: Option<Box<crate::session::entries::ToolEvidence>>,
) -> Result<crate::session::entries::Entry, CoreError> {
    sanitize_tool_images(&inner.client, &mut content, None, &mut images).await;
    inner
        .sessions
        .append_tool_result(
            session_id,
            Message {
                role: Role::Tool,
                content: vec![ContentPart::ToolResult(moc_llm::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    content,
                    is_error,
                    images,
                })]
                .into(),
            },
            ToolExecution {
                approval: None,
                tool_call_id,
                status,
                duration_ms: Some(duration_ms),
                diff: None,
                display: None,
            },
            None,
            recovery,
            evidence,
            None,
        )
        .await
}

pub(crate) fn unknown_outcome(call_id: &str) -> ToolOutcome {
    let mut outcome = ToolOutcome::failure(
        "E_OUTCOME_UNKNOWN",
        format!(
            "Tool call {call_id} may have run. Verify its external effects before retrying it."
        ),
    );
    outcome.status = Some(ToolStatus::Cancelled);
    outcome
}

pub(super) async fn repair_pending_calls(
    inner: &CoreInner,
    session_id: &str,
    record: &crate::session::SessionRecord,
) -> Result<(), CoreError> {
    let pending = {
        let state = record.state.lock().await;
        // 只有最后一个 assistant 的结果仍可能在途；不能把旧轮缺失的回执追加到同名新调用下。
        let mut results = std::collections::HashSet::new();
        let mut pending = Vec::new();
        for entry in state
            .entries
            .iter()
            .rev()
            .filter_map(crate::session::stored::StoredEntry::message_entry)
        {
            match entry.message.role {
                Role::Assistant => {
                    for call in entry
                        .message
                        .tool_calls()
                        .filter(|call| !results.contains(call.id.as_str()))
                    {
                        let wait = if call.name == "execute" {
                            crate::tools::ptc::review::interrupted(&state, &entry.id, &call.id)
                        } else {
                            None
                        };
                        pending.push((call.id.clone(), wait));
                    }
                    break;
                }
                Role::User if entry.agent.is_none() && entry.agent_result.is_none() => break,
                Role::Tool => results.extend(entry.message.content.tool_result_ids()),
                _ => {}
            }
        }
        pending
    };
    for (id, wait) in pending {
        use crate::session::entries::ToolRecovery;
        let (content, recovery) = if let Some(wait) = wait {
            (
                "[E_SUSPENDED] Interrupted revision. Retry will verify recorded calls.".to_owned(),
                ToolRecovery::Suspended { wait },
            )
        } else {
            let ToolOutput::Text(content) = unknown_outcome(&id).content else {
                unreachable!("未知结果必须是文本")
            };
            (content, ToolRecovery::OutcomeUnknown)
        };
        let repaired = persist_tool_result(
            inner,
            session_id,
            id,
            content,
            true,
            ToolStatus::Cancelled,
            0,
            Some(recovery),
        )
        .await?;
        if let crate::session::entries::Entry::Message { message, .. } = repaired {
            crate::tools::clm::append_message(&inner.sessions, &record.state, session_id, &message)
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
