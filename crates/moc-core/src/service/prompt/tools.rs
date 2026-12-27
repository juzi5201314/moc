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

/// 一个已经持久化的工具步骤。
///
/// 完整结果在提交时已经写入 transcript，这里只在批次收尾前短暂保留发送通知所需的副本；
/// 批次里先完成的工具不再等待后一个工具结束。
struct CommittedTool {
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
}

fn note_protocol_fault(stop_reason: &mut Option<RpcError>, committed: &CommittedTool) {
    if committed.protocol_fault.is_some() && stop_reason.is_none() {
        *stop_reason = Some(RpcError::of(RpcErrorCode::InternalError));
    }
}

/// 执行一次工具并把完成的结果立即提交，只有持久化失败才返回错误。
async fn run_step(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    resume_sidekick: Option<&str>,
    start: Instant,
) -> Result<CommittedTool, CoreError> {
    let anchor_scope = if resume_sidekick.is_none() && call.name == "execute" {
        ctx.anchors
            .restore(&ctx.paths.sidecar)
            .await
            .map_err(|error| {
                CoreError::Tool(format!("Could not restore editable snapshots: {error}"))
            })?;
        Some(ctx.anchors.begin_rollback_scope())
    } else {
        None
    };
    let (outcome, protocol_fault) = if let Some(agent_id) = resume_sidekick {
        (
            resume_suspended_sidekick(ctx, &call.id, agent_id).await,
            None,
        )
    } else {
        match execute_tool(inner, ctx, call, true).await {
            Ok(outcome) => (outcome, None),
            Err(CoreError::Protocol(message)) => (
                ToolOutcome::failure("E_PROTOCOL", message.clone()),
                Some(message),
            ),
            Err(error) => (ToolOutcome::failure("E_TOOL", error.to_string()), None),
        }
    };
    let duration_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let mut committed =
        commit_outcome_with_scope(inner, ctx, call, outcome, duration_ms, anchor_scope).await?;
    committed.protocol_fault = protocol_fault;
    Ok(committed)
}

/// 重放此前因 sidekick 上游挂起而暂停的阻塞调用：直接接续等待该 sidekick，不重复投递消息。
pub(crate) async fn resume_suspended_sidekick(
    ctx: &ToolCtx,
    call_id: &str,
    agent_id: &str,
) -> ToolOutcome {
    let legacy = {
        let state = ctx.state.lock().await;
        if ctx.mode.read_only()
            || ctx.subagent
            || state.swarm_role().is_some()
            || !crate::config::model::is_fusion_selector(&state.model)
            || state
                .pending_sidekick
                .as_deref()
                .is_some_and(|id| id != agent_id)
        {
            return ToolOutcome::failure(
                "E_AGENT",
                "This handoff is unavailable in the current mode.",
            );
        }
        state.pending_sidekick.is_none()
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
                return ToolOutcome::suspend_sidekick(
                    agent_id.to_owned(),
                    format!("{SUSPENDED_SIDEKICK_PREFIX}{agent_id}"),
                );
            }
            Err(error) => return ToolOutcome::failure("E_AGENT", error.to_string()),
        }
    }
    let progress = crate::agents::WaitProgress {
        op: ctx.op.clone(),
        prompt_id: ctx.prompt_id.clone(),
        tool_call_id: call_id.to_owned(),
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
        Ok(crate::agents::sidekick::Handoff::Suspended { agent_id }) => {
            ToolOutcome::suspend_sidekick(
                agent_id.clone(),
                format!("{SUSPENDED_SIDEKICK_PREFIX}{agent_id}"),
            )
        }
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
) -> Result<CommittedTool, CoreError> {
    commit_outcome_with_scope(inner, ctx, call, outcome, duration_ms, None).await
}

async fn commit_outcome_with_scope(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    outcome: ToolOutcome,
    duration_ms: u64,
    anchor_scope: Option<crate::hashline::store::AnchorRollbackGuard<'_>>,
) -> Result<CommittedTool, CoreError> {
    let observation = if ctx.config.limits.loop_detection {
        Some(super::guard::observe_tool(ctx, call, &outcome).await?)
    } else {
        None
    };
    commit_prepared(
        inner,
        ctx,
        call,
        outcome,
        duration_ms,
        observation,
        anchor_scope,
    )
    .await
}

async fn commit_prepared(
    inner: &CoreInner,
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    mut outcome: ToolOutcome,
    duration_ms: u64,
    observation: Option<(u128, bool, bool)>,
    anchor_scope: Option<crate::hashline::store::AnchorRollbackGuard<'_>>,
) -> Result<CommittedTool, CoreError> {
    let mut revoked = crate::hashline::store::Revoked::default();
    let (mut content, mut display, truncated) =
        match crate::tools::output::prepare_outcome_with_meta(
            &outcome,
            &ctx.config.tools.output,
            &ctx.artifact_store(),
        )
        .await
        {
            Ok(prepared) => {
                if let Some(scope) = anchor_scope {
                    revoked = if !prepared.truncated {
                        scope.retain_visible(&[&prepared.content])
                    } else if let ToolOutput::Text(text) = &outcome.content
                        && outcome.structured_content.is_none()
                    {
                        let (head, tail) =
                            crate::tools::output::preview_parts(text, &ctx.config.tools.output);
                        scope.retain_visible(&[head, tail])
                    } else {
                        scope.retain_visible(&[])
                    };
                }
                (prepared.content, prepared.display, prepared.truncated)
            }
            Err(error) => {
                if let Some(scope) = anchor_scope {
                    revoked = scope.retain_visible(&[]);
                }
                outcome.is_error = true;
                outcome.error_code = Some("E_ARTIFACT".into());
                (
                    format!(
                        "[E_ARTIFACT] Tool ran, but its output could not be delivered: {error}"
                    ),
                    None,
                    false,
                )
            }
        };
    if revoked.files > 0 {
        ctx.anchors.flush().await.map_err(|error| {
            CoreError::Tool(format!("Could not save revoked edit anchors: {error}"))
        })?;
        // 脚本可以只返回计算结果；未截断时不能把 JSON 等结果改成带提示的文本。
        if truncated {
            let note =
                "\n[Output truncated; edit anchors for omitted or partial results were revoked.]";
            content.push_str(note);
            content.push_str(&revoked.missing);
            if let Some(display) = &mut display {
                display.push_str(note);
                display.push_str(&revoked.missing);
            }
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
    // EndTurn 工具（yield/exit_plan）的结果带上「正常结束」标记，供历史回放和重试判断。
    let finish_reason = (outcome.control == ToolControl::EndTurn).then_some(FinishReason::Stop);
    inner
        .sessions
        .append_message(
            &ctx.session_id,
            Message {
                role: Role::Tool,
                content: vec![ContentPart::ToolResult(result.clone())].into(),
            },
            Some(ToolExecution {
                tool_call_id: call.id.clone(),
                status,
                duration_ms: Some(duration_ms),
                diff: outcome.diff.clone(),
                display: display.clone(),
            }),
            finish_reason,
        )
        .await?;
    let suspend_turn = matches!(outcome.control, ToolControl::SuspendTurn { .. });
    Ok(CommittedTool {
        status,
        duration_ms,
        diff: outcome.diff,
        display,
        end_turn: outcome.control == ToolControl::EndTurn,
        suspend_turn,
        observation,
        protocol_fault: None,
        result,
    })
}

pub(super) struct ToolBatchResult {
    pub control_end: bool,
    pub suspend_turn: bool,
    pub observations: Vec<(u128, bool, bool)>,
}

mod authorization;
mod authorization_scopes;
use authorization::authorize;
use authorization::check_bash_guard;
use authorization::denied_outcome;
mod batch;
pub(super) use batch::execute_tool_batch;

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
    if hooks
        && !ctx.plugins.is_empty()
        && let Some(denied) = plugin_before_tool_call(ctx, name, &mut sub_args).await
    {
        return Ok(ToolOutcome {
            content: format!("[E_PLUGIN_DENIED] {denied}").into(),
            is_error: true,
            structured_content: None,
            error_code: Some("E_PLUGIN_DENIED".into()),
            images: Vec::new(),
            control: ToolControl::Continue,
            status: Some(ToolStatus::Denied),
            diff: None,
        });
    }
    let execution = match authorize(ctx, call_id, name, &sub_args).await? {
        Authorization::Allowed(execution) => execution,
        denied => return Ok(denied_outcome(denied)),
    };
    if ctx.cancel.is_cancelled() {
        return Ok(cancelled_outcome());
    }
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(crate::tools::ToolError::permission_changed().into_outcome());
    }
    let mut execution_ctx = ctx.clone();
    execution_ctx.permission = execution.permission;
    execution_ctx.call_grants = execution.call_grants;
    execution_ctx.authorized_paths = execution.authorized_paths;
    execution_ctx.tool_call_id = call_id.to_owned();
    let execution = AssertUnwindSafe(tool.run(&execution_ctx, sub_args.clone())).catch_unwind();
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
        outcome.content = ToolOutput::Verbatim(content);
        return Ok(outcome);
    }

    let anchor_scope = ctx.anchors.begin_forwarded_reads();
    let mut sections = Vec::with_capacity(verdict.suggestions.len());
    let mut images = Vec::new();
    let mut any_error = false;
    let mut error_code = None;
    for suggestion in &verdict.suggestions {
        let sub_outcome = run_forwarded_suggestion(ctx, call_id, suggestion, hooks).await?;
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
        Ok(prepared) => {
            let revoked = if prepared.truncated {
                anchor_scope.rollback()
            } else {
                0
            };
            (prepared.content, revoked)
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
        content.push_str("\n[Output truncated; edit anchors from reads/greps in this call were revoked. Re-read files directly before editing.]");
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(&notice);
    Ok(ToolOutcome {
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

/// 只读模式（Ask / Plan）下仅放行针对 `artifact://artifacts/...`、`artifact://sketches/...` 与
/// `artifact://widgets/...` 的 `write` / `edit` 调用；`edit` 禁止附带 `move`（防止经 `target_path` 旁路改写工作区）。
fn is_user_artifact_mutation(name: &str, raw_arguments: &str) -> bool {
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
        "edit" => crate::tools::edit::parse_requests(args)
            .is_ok_and(|request| request.move_lines.is_none() && allowed(&request.path)),
        _ => false,
    }
}

/// Full 与 YOLO 的沙盒范围相同，但从 YOLO 切到 Full 需要重新检查命令护栏。
fn stricter(
    mode: moc_protocol::SessionPermission,
    previous: moc_protocol::SessionPermission,
) -> bool {
    mode.width() < previous.width()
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
    Ok(())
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
    let name = call.name.as_str();
    let arguments = call.arguments.as_str();
    let config = &ctx.config;
    if !ctx.nested && name.starts_with("mcp__") {
        return Ok(ToolOutcome::failure(
            "E_MODE",
            "Call MCP tools through execute",
        ));
    }
    // 原生、execute 子调用与插件内部回调共享本轮工具快照。
    let Some(tool) = ctx.catalog.get(name) else {
        return Ok(ToolOutcome::failure(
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
        return Ok(ToolOutcome::failure(
            "E_MODE",
            "Subagents cannot create or control other subagents",
        ));
    }
    if name == "yield" && !ctx.subagent {
        return Ok(ToolOutcome::failure(
            "E_MODE",
            "yield is available only to subagents",
        ));
    }
    // 统一发现与执行授权：原生调用与 execute（PTC）嵌套调用共用同一份 ToolScope 门禁，
    // 防止主会话或其他角色直接经 execute 绕过展示白名单调用受限工具（如 browser_*）。
    if !ctx.catalog.scope_permits(name) {
        if crate::tools::browser::BROWSER_TOOLS.contains(&name) {
            return Ok(ToolOutcome::failure(
                "E_TOOL_DISABLED",
                "Browser tools are only available to the browser subagent",
            ));
        }
        if ctx.subagent {
            return Ok(ToolOutcome::failure(
                "E_TOOL_DISABLED",
                "This tool is not available under the active agent preset",
            ));
        }
        return Ok(ToolOutcome::failure(
            "E_MODE",
            format!("Tool `{name}` is not available in the current session scope"),
        ));
    }
    if ctx.session_id.starts_with(crate::ids::REVIEW_PREFIX)
        && !crate::agents::plan_review::permitted_path(ctx, name, arguments).await
    {
        return Ok(ToolOutcome::failure(
            "E_ACCESS",
            "Only workspace files and the supplied review resources are available.",
        ));
    }
    if !tool.permitted_in(ctx.execution_engine(), ctx.mode) {
        let allow_user_artifact = matches!(
            ctx.mode,
            crate::service::mode::Mode::Ask | crate::service::mode::Mode::Plan
        ) && matches!(name, "write" | "edit")
            && tool.permitted_in(ctx.execution_engine(), crate::service::mode::Mode::Default);
        if !(allow_user_artifact && is_user_artifact_mutation(name, arguments)) {
            let message = if allow_user_artifact {
                "In read-only mode, write/edit is only allowed for session user artifacts (artifact://artifacts/<name>); workspace files cannot be modified"
            } else {
                "This tool is not allowed in the current mode"
            };
            return Ok(ToolOutcome::failure("E_MODE", message));
        }
    }
    if ctx.mode.read_only()
        && name == "image_gen"
        && !crate::tools::image_gen::is_session_artifact_only(arguments)
    {
        return Ok(ToolOutcome::failure(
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
        return Ok(ToolOutcome::failure(
            "E_TOOL_DISABLED",
            "This tool is disabled",
        ));
    }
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
        // 已排队的原生命令只收紧，不因放宽权限或开启 YOLO 自动升级。
        if !ctx.nested && name == "bash" && stricter(ctx.permission, active.permission) {
            active.to_mut().permission = ctx.permission;
        }
    }
    let ctx = active.as_ref();
    // 模型发起的原生和 execute 子调用都应用目标工具钩子；插件内部回调不重入。
    // 改写后的参数才是沙盒、规则和工具真正看到的那份。
    if hooks
        && !ctx.plugins.is_empty()
        && let Some(denied) = plugin_before_tool_call(ctx, name, &mut args).await
    {
        return Ok(ToolOutcome {
            content: format!("[E_PLUGIN_DENIED] {denied}").into(),
            is_error: true,
            structured_content: None,
            error_code: Some("E_PLUGIN_DENIED".into()),
            images: Vec::new(),
            control: ToolControl::Continue,
            status: Some(ToolStatus::Denied),
            diff: None,
        });
    }
    loop {
        if let Some(outcome) = run_authorized(&active, call, &args, tool.as_ref(), hooks).await? {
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
async fn run_authorized(
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
    args: &Value,
    tool: &dyn crate::tools::Tool,
    hooks: bool,
) -> Result<Option<ToolOutcome>, CoreError> {
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(None);
    }
    let config = &ctx.config;
    let name = call.name.as_str();
    let mut args = std::borrow::Cow::Borrowed(args);
    // 除 YOLO 外，先检查原命令，再做内置工具转发和内部 URI 映射。
    let mut history_view = false;
    if name == "bash"
        && let Some(command) = args.get("command").and_then(Value::as_str)
    {
        let active_shell = crate::shell::resolve_configured(&config.tools.bash.shell).ok();
        let resolved_cwd =
            crate::tools::bash::resolve_cwd(&ctx.cwd, args.get("cwd").and_then(Value::as_str));
        let requests_full_escalation =
            args.get("sandbox_permissions").and_then(Value::as_str) == Some("full");
        let os_sandboxed = !ctx.permission.is_unsandboxed() && !requests_full_escalation;
        let extra_env = args
            .get("env")
            .filter(|_| !os_sandboxed)
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect::<std::collections::BTreeMap<String, String>>()
            });
        if ctx.permission != moc_protocol::SessionPermission::Yolo
            && let Some(outcome) = check_bash_guard(
                ctx,
                &call.id,
                command,
                active_shell.as_ref().map(|choice| choice.kind),
                resolved_cwd.as_deref().unwrap_or(&ctx.cwd),
                extra_env.as_ref(),
                os_sandboxed,
            )
            .await?
        {
            return Ok((!ctx.permission_epoch.changed.is_cancelled()).then_some(outcome));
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
                }
                Ok(None) => {}
                Err(error) => return Ok(Some(error.into_outcome())),
            }
        }
    }
    ctx.anchors
        .restore(&ctx.paths.sidecar)
        .await
        .map_err(|error| {
            CoreError::Tool(format!("Could not restore editable snapshots: {error}"))
        })?;
    let authorization = authorize(ctx, &call.id, name, &args).await?;
    if ctx.permission_epoch.changed.is_cancelled() {
        return Ok(None);
    }
    let execution = match authorization {
        Authorization::Allowed(execution) => execution,
        denied => return Ok(Some(denied_outcome(denied))),
    };
    if ctx.cancel.is_cancelled() {
        return Ok(Some(cancelled_outcome()));
    }
    let mut execution_ctx = ctx.clone();
    execution_ctx.permission = execution.permission;
    execution_ctx.call_grants = execution.call_grants;
    execution_ctx.authorized_paths = execution.authorized_paths;
    execution_ctx.tool_call_id = call.id.clone();
    if history_view
        && let Err(error) = crate::tools::bash::urlfs::refresh_history(
            &execution_ctx.paths,
            &execution_ctx.sandbox_policy(),
        )
    {
        return Ok(Some(error.into_outcome()));
    }
    let execution =
        AssertUnwindSafe(tool.run(&execution_ctx, args.as_ref().clone())).catch_unwind();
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
    nested.call_grants = crate::sandbox::SandboxGrants::default();
    nested.authorized_paths.clear();
    // 一次性的 bash 升级只属于那次调用，不能泄漏给 PTC 嵌套工具。
    nested.permission = ctx.permission_epoch.mode;
    execute_tool(inner, &nested, call, from_model).await
}

/// 调用全部插件的 `beforeToolCall`；拒绝时返回原因，允许时就地改写参数。
async fn plugin_before_tool_call(ctx: &ToolCtx, name: &str, args: &mut Value) -> Option<String> {
    match ctx
        .plugins
        .before_tool_call(name, args, &ctx.plugin_call_context())
        .await
    {
        moc_plugin::BeforeToolCall::Allow(rewritten) => {
            *args = rewritten;
            None
        }
        moc_plugin::BeforeToolCall::Deny(reason) => Some(reason),
    }
}

enum Authorization {
    Allowed(AllowedExecution),
    /// 用户拒绝了本次操作。
    Denied,
    /// 沙盒策略硬拒绝；不发起权限询问。
    SandboxDenied(String),
    /// 前端不支持权限询问，拿不到一次性授权。
    Unavailable,
}

struct AllowedExecution {
    permission: moc_protocol::SessionPermission,
    call_grants: crate::sandbox::SandboxGrants,
    authorized_paths: Vec<crate::sandbox::AuthorizedPath>,
}

impl AllowedExecution {
    fn current(ctx: &ToolCtx) -> Self {
        Self {
            permission: ctx.permission,
            call_grants: crate::sandbox::SandboxGrants::default(),
            authorized_paths: Vec::new(),
        }
    }
}

/// 权限弹窗中写入内容预览的行数与字节上限。
const WRITE_PREVIEW_LINES: usize = 40;
const WRITE_PREVIEW_BYTES: usize = 4096;

enum PermissionAnswer {
    Unavailable,
    Selected(String),
    Dismissed,
}

/// 提示被取消时，为「模型请求过、但这批工具还没开始跑」的调用补的结果正文。
///
/// `/retry` 靠这句原文区分「确实没执行」（可以安全重放）与「执行到一半被打断」
/// （结果未知，只能让模型重新决定），所以改文案会改变重试行为。
pub(super) const NOT_EXECUTED: &str = "Prompt cancelled; this call was not executed.";

/// `wait_agent`（及同批未开始调用）因等待的子代理全部上游挂起而暂停时的占位正文；
/// `/retry` 识别后将其剪掉并原地重放。
pub(crate) const SUSPENDED_WAIT: &str =
    "Suspended while waiting for subagents; retry will resume subagents and replay this wait.";

/// 阻塞 `sidekick` 已投递任务后因上游挂起暂停时的占位前缀（后接 agent_id）；
/// `/retry` 识别后接续等待该 sidekick 而不重复投递消息。
pub(crate) const SUSPENDED_SIDEKICK_PREFIX: &str =
    "Suspended while waiting for sidekick; retry will resume and continue waiting. sidekick_id=";

pub(crate) fn suspended_sidekick_id(content: &str) -> Option<&str> {
    content
        .strip_prefix(SUSPENDED_SIDEKICK_PREFIX)
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

pub(super) async fn persist_tool_result(
    inner: &CoreInner,
    session_id: &str,
    tool_call_id: String,
    content: String,
    is_error: bool,
    status: ToolStatus,
    duration_ms: u64,
) -> Result<(), CoreError> {
    persist_tool_result_with_images(
        inner,
        session_id,
        tool_call_id,
        content,
        Vec::new(),
        is_error,
        status,
        duration_ms,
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
) -> Result<(), CoreError> {
    sanitize_tool_images(&inner.client, &mut content, None, &mut images).await;
    inner
        .sessions
        .append_message(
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
            Some(ToolExecution {
                tool_call_id,
                status,
                duration_ms: Some(duration_ms),
                diff: None,
                display: None,
            }),
            None,
        )
        .await?;
    Ok(())
}

fn cancelled_outcome() -> ToolOutcome {
    let mut outcome = ToolOutcome::failure(
        "E_CANCELLED",
        "Prompt cancelled; this call was not executed or was terminated.",
    );
    outcome.status = Some(ToolStatus::Cancelled);
    outcome
}

/// 恢复时给没有记录的调用补结果。
///
/// 进程可能在工具已经产生副作用、但结果还没提交时退出，所以这里不能声称“未执行”：
/// 模型必须先去核实外部状态，而不是把非幂等操作直接重跑一遍。
fn unknown_outcome() -> ToolOutcome {
    let mut outcome = ToolOutcome::failure(
        "E_OUTCOME_UNKNOWN",
        "Crash recovery: this call has no recorded result. Its side effects are unknown; \
         verify external state before retrying non-idempotent operations.",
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
        let mut pending = Vec::new();
        for entry in state.transcript.iter() {
            pending.extend(entry.message.content.tool_call_ids().map(str::to_owned));
            for result_id in entry.message.content.tool_result_ids() {
                pending.retain(|id| id != result_id);
            }
        }
        pending
    };
    for id in pending {
        let ToolOutput::Text(content) = unknown_outcome().content else {
            unreachable!("未知结果必须是文本");
        };
        persist_tool_result(
            inner,
            session_id,
            id,
            content,
            true,
            ToolStatus::Cancelled,
            0,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
