use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use moc_i18n::t;
use moc_protocol::methods::{AssistantDelta, SessionUpdate, SessionUpdateParams, UpstreamField};
use serde_json::Value;

#[derive(Clone)]
pub struct Renderer(Arc<Mutex<State>>);

struct State {
    print_mode: bool,
    hide_thinking: bool,
    /// `--print` 下接管全部输出：收集事件、写 stream-json 行、累计轮数与拒绝数。
    collector: crate::print::PrintCollector,
    calls: HashMap<String, ToolCallView>,
}

struct ToolCallView {
    name: String,
    arguments: String,
    announced: bool,
}

impl Renderer {
    pub fn new(
        print_mode: bool,
        hide_thinking: bool,
        output_format: crate::args::OutputFormat,
    ) -> Self {
        Self(Arc::new(Mutex::new(State {
            print_mode,
            hide_thinking,
            collector: crate::print::PrintCollector::new(output_format),
            calls: HashMap::new(),
        })))
    }

    /// 路径归一按会话目录，而非启动目录。
    pub fn bind_session(&self, cwd: std::path::PathBuf) {
        self.0.lock().collector.bind(cwd);
    }

    /// 提示结束后取 `--print` 的收集快照（非 print 模式内容为空）。
    pub fn report(&self) -> crate::print::PrintReport {
        self.0.lock().collector.report()
    }

    pub fn handle(&self, params: SessionUpdateParams) {
        let mut state = self.0.lock();
        if state.print_mode {
            state.collector.handle(&params);
            return;
        }
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        match params.update {
            SessionUpdate::AgentStarted { agent } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.agent_started",
                        title = agent.title,
                        id = agent.id
                    )
                );
            }
            SessionUpdate::AgentStatusChanged {
                agent_id, status, ..
            } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.agent_status",
                        id = agent_id,
                        status = format!("{status:?}")
                    )
                );
            }
            SessionUpdate::AgentMessage { meta, body } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.agent_message",
                        from = meta.from_title,
                        body = body
                    )
                );
            }
            SessionUpdate::FusionWait { .. } | SessionUpdate::FusionPendingChanged { .. } => {}
            SessionUpdate::ToolProgress { .. } => {}
            SessionUpdate::ToolBatchStarted { .. } => {}
            SessionUpdate::McpConnecting { servers, .. } if !servers.is_empty() => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.mcp_connecting", servers = servers.join(", "))
                );
            }
            SessionUpdate::McpConnecting { .. } => {}
            SessionUpdate::ProviderWaiting {
                wait: Some(wait), ..
            } => {
                let _ = writeln!(out, "{}", t!("cli.render.retry", message = wait.message));
            }
            SessionUpdate::ProviderWaiting { wait: None, .. } => {}
            SessionUpdate::PromptStarted { .. } => state.calls.clear(),
            SessionUpdate::GenerationStarted { .. } | SessionUpdate::GenerationDiscarded { .. } => {
            }
            SessionUpdate::GenerationRetry { message, .. } => {
                let _ = writeln!(out, "{}", t!("cli.render.retry", message = message));
            }
            SessionUpdate::GuardNotice {
                message, terminal, ..
            } => {
                if terminal {
                    state.calls.clear();
                }
                let _ = writeln!(out, "{}", t!("cli.render.guard", message = message));
            }
            SessionUpdate::PluginNotice {
                plugin,
                code,
                message,
            } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.plugin_disabled",
                        plugin = plugin,
                        code = code,
                        message = message
                    )
                );
            }
            SessionUpdate::AssistantDelta { delta, .. } => match delta {
                AssistantDelta::Text { delta } => {
                    let _ = write!(out, "{delta}");
                    let _ = out.flush();
                }
                AssistantDelta::Reasoning { delta } if !state.hide_thinking => {
                    let _ = write!(out, "\x1b[90m{delta}\x1b[0m");
                    let _ = out.flush();
                }
                AssistantDelta::Reasoning { .. } | AssistantDelta::Usage { .. } => {}
            },
            SessionUpdate::BashStarted {
                tool_call_id,
                command,
            } => {
                let marker = if command.exclude_from_context {
                    "!!bash"
                } else {
                    "!bash"
                };
                let _ = writeln!(out, "\n[{marker}] $ {}", command.command);
                state.calls.insert(
                    tool_call_id,
                    ToolCallView {
                        name: marker.into(),
                        arguments: String::new(),
                        announced: true,
                    },
                );
            }
            SessionUpdate::ToolStarted {
                tool_call_id,
                name,
                arguments,
                ..
            } => {
                let mut call = ToolCallView {
                    name,
                    arguments,
                    announced: false,
                };
                announce_call(&mut out, &mut call);
                state.calls.insert(tool_call_id, call);
            }
            SessionUpdate::ToolFinished {
                tool_call_id,
                name,
                arguments,
                status,
                result,
                duration_ms,
                ..
            } => {
                let mut call = state.calls.remove(&tool_call_id).unwrap_or(ToolCallView {
                    name,
                    arguments,
                    announced: false,
                });
                if !call.announced {
                    announce_call(&mut out, &mut call);
                }
                let summary = if call.name.starts_with('!') {
                    result.content
                } else {
                    result
                        .content
                        .lines()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let _ = writeln!(
                    out,
                    "  {}: {} ({status:?}, {} ms)",
                    call.name,
                    summary,
                    duration_ms.unwrap_or_default()
                );
            }
            SessionUpdate::PromptFinished { usage, .. } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.usage",
                        input = usage.input_tokens,
                        output = usage.output_tokens
                    )
                );
            }
            SessionUpdate::TodoChanged { phases } => {
                let total: usize = phases.iter().map(|phase| phase.items.len()).sum();
                let done: usize = phases
                    .iter()
                    .flat_map(|phase| &phase.items)
                    .filter(|item| item.status == moc_protocol::methods::TodoStatus::Completed)
                    .count();
                let _ = writeln!(out, "{}", t!("cli.render.todo", done = done, total = total));
            }
            SessionUpdate::TodoReminder { open_items, .. } => {
                let _ = writeln!(out, "{}", t!("cli.render.todo_reminder", open = open_items));
            }
            SessionUpdate::PlanSubmitted { plan } => {
                let _ = writeln!(
                    out,
                    "{}\n{}",
                    t!(
                        "cli.render.plan_submitted",
                        version = plan.version,
                        title = plan.title,
                        id = plan.plan_id,
                        path = plan.path
                    ),
                    plan.markdown
                );
            }
            SessionUpdate::PlanReviewUpdated { review } => {
                if !review.phase.running() && review.impossible.is_none() {
                    let _ = writeln!(out, "[Plan · {:?}] {}", review.phase, review.detail);
                    if review.phase == moc_protocol::PlanReviewPhase::NeedsInput {
                        let _ = writeln!(out, "{}", t!("core.err.review_risk"));
                    }
                }
            }
            SessionUpdate::PlanImpossible { conclusion } => {
                let _ = writeln!(
                    out,
                    "[Plan · Impossible] {}\n{}\n{}\n{}\n{}",
                    conclusion.planner.goal,
                    conclusion.planner.proof,
                    conclusion.reviewer.proof,
                    conclusion.planner.alternatives,
                    conclusion.reviewer.alternatives
                );
            }
            SessionUpdate::PlanUpdated { plan } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.plan_status",
                        title = plan.title,
                        id = plan.plan_id,
                        status = plan_status_label(plan.status).as_ref()
                    )
                );
            }
            SessionUpdate::ContextCompactionStarted => {
                let _ = writeln!(out, "{}", t!("cli.render.compacting"));
            }
            SessionUpdate::ContextCompacted {
                method,
                tokens_before,
                tokens_after,
                full,
                stages,
                ..
            } => {
                let chain = moc_protocol::CompactStage::trail(tokens_before, tokens_after, &stages)
                    .into_iter()
                    .map(|tokens| tokens.to_string())
                    .collect::<Vec<_>>()
                    .join(" → ");
                if full {
                    let _ = writeln!(
                        out,
                        "{}",
                        t!("cli.render.compacted", method = method, chain = chain)
                    );
                } else {
                    let _ = writeln!(out, "{}", t!("cli.render.trimmed", chain = chain));
                }
            }
            SessionUpdate::ContextCompactionFailed { message } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.compact_failed", message = message)
                );
            }
            SessionUpdate::JobFinished { job } => {
                let _ = writeln!(out, "{}", format_job_finished(&job));
            }
            SessionUpdate::PersistentDeadline {
                deadline, local, ..
            } => {
                let source = if local { " · Local" } else { "" };
                let _ = writeln!(out, "Persistent until {deadline}{source}");
            }
            SessionUpdate::UpstreamMismatch { fields, .. } => {
                let detail = fields
                    .iter()
                    .map(|mismatch| {
                        let label = match mismatch.field {
                            UpstreamField::Model => t!("cli.render.field_model"),
                            UpstreamField::Effort => t!("cli.render.field_effort"),
                        };
                        t!(
                            "cli.render.mismatch_field",
                            label = label.as_ref(),
                            requested = mismatch.requested,
                            reported = mismatch.reported
                        )
                        .into_owned()
                    })
                    .collect::<Vec<_>>()
                    .join(t!("cli.repl.arg_sep").as_ref());
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.upstream_mismatch", detail = detail)
                );
            }
            SessionUpdate::DegradationNotice { notice, .. } if !notice.dismissed => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.degradation_notice",
                        summary = notice.summary.as_str()
                    )
                );
            }
            SessionUpdate::DegradationNotice { .. }
            | SessionUpdate::DegradationDismissed { .. } => {}
            SessionUpdate::Error { message, .. } => {
                let _ = writeln!(out, "{}", t!("cli.render.error", message = message));
            }
            SessionUpdate::EngineChanged { engine } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.engine", engine = format!("{engine:?}"))
                );
            }
            SessionUpdate::AutonomyChanged { autonomy } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.autonomy", autonomy = format!("{autonomy:?}"))
                );
            }
            SessionUpdate::FastModeChanged { enabled } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.fast_mode", state = on_off(enabled).as_ref())
                );
            }
            SessionUpdate::PlanModeChanged { active } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.plan_mode", state = on_off(active).as_ref())
                );
            }
            SessionUpdate::GrillChanged { .. } | SessionUpdate::GrillDecisionsUpdated { .. } => {}
            SessionUpdate::ModelChanged { model } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.model",
                        model = moc_shared::model::conversation_label(&model)
                    )
                );
            }
            SessionUpdate::PermissionChanged { permission } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!("cli.render.permission", permission = permission.as_str())
                );
            }
            SessionUpdate::TitleChanged { title } => {
                let _ = writeln!(out, "{}", t!("cli.render.title", title = title));
            }
            SessionUpdate::PermissionRequested { tool_call_id, .. } => {
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.permission_wait",
                        id = state
                            .calls
                            .get(&tool_call_id)
                            .map_or(tool_call_id.as_str(), |call| call.name.as_str())
                    )
                );
            }
            SessionUpdate::GoalChanged { goal } => {
                let Some(goal) = goal else {
                    let _ = writeln!(out, "{}", t!("cli.render.goal_cleared"));
                    return;
                };
                let _ = writeln!(
                    out,
                    "{}",
                    t!(
                        "cli.render.goal",
                        objective = goal.objective,
                        rounds = goal.rounds_started
                    )
                );
            }
            SessionUpdate::GoalRoundMessage { meta, .. } => {
                let _ = writeln!(out, "{}", t!("cli.render.goal_round", round = meta.round));
            }
            SessionUpdate::SwarmWake { meta, .. } => {
                let line = match meta.kind {
                    moc_protocol::methods::SwarmWakeKind::Board => t!(
                        "cli.render.swarm_wake_board",
                        head = meta.head.unwrap_or_default()
                    ),
                    moc_protocol::methods::SwarmWakeKind::Brief => {
                        t!("cli.render.swarm_wake_brief")
                    }
                    moc_protocol::methods::SwarmWakeKind::Task => t!("cli.render.swarm_wake_task"),
                };
                let _ = writeln!(out, "{line}");
            }
            SessionUpdate::BrowserStateChanged { state } => {
                if state.control_mode == moc_protocol::BrowserControlMode::WaitingForUser {
                    let reason = state.pause_reason.as_deref().unwrap_or("");
                    let _ = writeln!(out, "[browser] waiting for user: {reason}");
                }
            }
            SessionUpdate::WorktreePrepareProgress {
                phase,
                detail,
                done: _,
                error,
            } => {
                let msg = error.or(detail).unwrap_or_default();
                let _ = writeln!(out, "[worktree:{phase}] {msg}");
            }
            SessionUpdate::WorktreeChanged { worktree, cwd: _ } => {
                if let Some(wt) = worktree {
                    let _ = writeln!(out, "[worktree] {} ({:?})", wt.branch, wt.status);
                }
            }
            SessionUpdate::PermissionResolved { .. }
            | SessionUpdate::SteeringApplied { .. }
            | SessionUpdate::PromptRewound { .. }
            | SessionUpdate::LockChanged { .. }
            | SessionUpdate::SwarmChanged { .. }
            | SessionUpdate::BoostChanged { .. }
            | SessionUpdate::TurboChanged { .. }
            | SessionUpdate::SwarmActivityChanged { .. }
            | SessionUpdate::AgentResult { .. }
            | SessionUpdate::JobNotified { .. }
            | SessionUpdate::JobStarted { .. }
            | SessionUpdate::JobUpdated { .. }
            | SessionUpdate::JobOutput { .. }
            | SessionUpdate::ToolPreview { .. }
            | SessionUpdate::ToolPreviewsResolved { .. }
            | SessionUpdate::BrowserActionHint { .. }
            | SessionUpdate::OperationStarted { .. }
            | SessionUpdate::OperationFinished { .. }
            | SessionUpdate::MainSlotChanged { .. }
            | SessionUpdate::QueueChanged { .. }
            | SessionUpdate::UserMessageCommitted { .. }
            | SessionUpdate::AssistantResponseCommitted { .. }
            | SessionUpdate::HistoryReset { .. }
            | SessionUpdate::InteractionRequested { .. }
            | SessionUpdate::InteractionResolved { .. }
            | SessionUpdate::BtwEvent { .. }
            | SessionUpdate::SessionUnloaded => {}
        }
    }
}

fn announce_call(out: &mut impl Write, call: &mut ToolCallView) {
    if call.announced {
        return;
    }
    let detail = serde_json::from_str::<Value>(&call.arguments)
        .ok()
        .and_then(|value| {
            value
                .get("command")
                .and_then(Value::as_str)
                .map(first_line)
                .or_else(|| {
                    (!call.arguments.is_empty()).then(|| call.arguments.chars().take(120).collect())
                })
        })
        .unwrap_or_default();
    if detail.is_empty() {
        let _ = writeln!(out, "\n→ {}", call.name);
    } else {
        let _ = writeln!(out, "\n→ {}: {detail}", call.name);
    }
    call.announced = true;
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

/// 行式 CLI 的后台任务结束行：优先展示退出码，无退出码时展示 `job.signal`；
/// `persistent` 未经主动停止退出明确标出意外退出状态。
fn format_job_finished(job: &moc_protocol::methods::JobInfo) -> String {
    let detail = job.exit_code.map_or_else(
        || {
            job.signal
                .as_deref()
                .map(str::trim)
                .filter(|signal| !signal.is_empty())
                .map_or_else(String::new, |signal| format!(" ({signal})"))
        },
        |code| format!(" ({code})"),
    );
    let status_str = if job.lifecycle == moc_protocol::methods::JobLifecycle::Persistent
        && job.status == moc_protocol::methods::JobStatus::Exited
    {
        t!("cli.render.job_unexpected_exit").into_owned()
    } else {
        serde_json::to_value(job.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{:?}", job.status))
    };
    t!(
        "cli.render.job_finished",
        id = job.job_id,
        command = first_line(&job.command),
        status = status_str,
        code = detail,
        log = job.log_uri
    )
    .into_owned()
}

/// 计划状态的本地化标签（非交互输出里用于标记状态迁移）。
fn plan_status_label(status: moc_protocol::methods::PlanStatus) -> std::borrow::Cow<'static, str> {
    match status {
        moc_protocol::methods::PlanStatus::Draft => t!("cli.render.plan.draft"),
        moc_protocol::methods::PlanStatus::Submitted => t!("cli.render.plan.submitted"),
        moc_protocol::methods::PlanStatus::Revised => t!("cli.render.plan.revised"),
        moc_protocol::methods::PlanStatus::Superseded => t!("cli.render.plan.superseded"),
        moc_protocol::methods::PlanStatus::Approved => t!("cli.render.plan.approved"),
        moc_protocol::methods::PlanStatus::Rejected => t!("cli.render.plan.rejected"),
    }
}

/// 开/关的本地化短词（Fast Mode、计划模式等开关行共用）。
fn on_off(enabled: bool) -> std::borrow::Cow<'static, str> {
    if enabled {
        t!("common.on")
    } else {
        t!("common.off")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_finished_renders_signal_and_unexpected_persistent_exit() {
        use moc_protocol::methods::{JobInfo, JobLifecycle, JobOrigin, JobStatus};

        moc_i18n::set_locale("zh");
        let make = |lifecycle, status, exit_code, signal: Option<&str>| JobInfo {
            job_id: "job_3".into(),
            command: "npm run dev\nsecond line".into(),
            description: None,
            tool_call_id: "call_3".into(),
            status,
            exit_code,
            signal: signal.map(str::to_owned),
            lifecycle,
            origin: JobOrigin::Explicit,
            stalled: false,
            output_elided: false,
            started_at_ms: 0,
            duration_ms: Some(500),
            log_uri: "artifact://jobs/job_3.log".into(),
        };

        let signaled = format_job_finished(&make(
            JobLifecycle::Monitored,
            JobStatus::Exited,
            None,
            Some("SIGTERM"),
        ));
        assert!(signaled.contains("exited (SIGTERM)"), "{signaled}");

        let persistent_zero = format_job_finished(&make(
            JobLifecycle::Persistent,
            JobStatus::Exited,
            Some(0),
            None,
        ));
        assert!(
            persistent_zero.contains("意外退出 (0)"),
            "{persistent_zero}"
        );

        let persistent_sig = format_job_finished(&make(
            JobLifecycle::Persistent,
            JobStatus::Exited,
            None,
            Some("SIGKILL"),
        ));
        assert!(
            persistent_sig.contains("意外退出 (SIGKILL)"),
            "{persistent_sig}"
        );

        let killed = format_job_finished(&make(
            JobLifecycle::Persistent,
            JobStatus::Killed,
            None,
            None,
        ));
        assert!(killed.contains("killed，日志"), "{killed}");
    }
}
