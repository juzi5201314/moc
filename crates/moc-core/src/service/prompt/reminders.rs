//! 每轮提示的动态提醒候选与持久化；保留一次性通知的消费顺序。

use super::flush_reminders;
use crate::service::CoreInner;
use crate::service::operation::OperationContext;
use crate::service::to_rpc;
use crate::session::entries::EntryPayload;
use crate::system_prompt::engine_reminder;
use crate::system_prompt::mode_reminder;
use crate::system_prompt::reminder;
use crate::system_prompt::reminder::Reminder;
use crate::system_prompt::sandbox_contract;
use moc_protocol::RpcError;
use moc_protocol::methods::SessionUpdate;
use std::sync::Arc;

/// 停滞提醒中最多直接列出的未完成项数量；既覆盖绝大多数清单，也避免超大清单膨胀上下文。
const MAX_TODO_REMINDER_ITEMS: usize = 12;

fn format_todo_stall(phases: &[moc_protocol::TodoPhase], open_items: usize) -> String {
    debug_assert!(open_items > 0);
    let mut open: Vec<(moc_protocol::TodoStatus, &str)> = Vec::with_capacity(open_items);
    for item in phases.iter().flat_map(|phase| &phase.items) {
        if matches!(
            item.status,
            moc_protocol::TodoStatus::Pending | moc_protocol::TodoStatus::InProgress
        ) {
            open.push((item.status, item.task.as_str()));
        }
    }
    debug_assert_eq!(open.len(), open_items);
    let mut text = if open_items == 1 {
        "1 todo open:".to_owned()
    } else {
        format!("{open_items} todos open:")
    };
    let shown = open.len().min(MAX_TODO_REMINDER_ITEMS);
    let active_after_cutoff = if open.len() > shown {
        open[shown..]
            .iter()
            .position(|(status, _)| *status == moc_protocol::TodoStatus::InProgress)
            .map(|offset| shown + offset)
    } else {
        None
    };
    let head_count = if active_after_cutoff.is_some() {
        shown.saturating_sub(1)
    } else {
        shown
    };
    let append_item = |out: &mut String, status: moc_protocol::TodoStatus, task: &str| {
        let marker = match status {
            moc_protocol::TodoStatus::InProgress => "[/]",
            _ => "[ ]",
        };
        out.push_str("\n- ");
        out.push_str(marker);
        out.push(' ');
        out.push_str(task);
    };
    for &(status, task) in &open[..head_count] {
        append_item(&mut text, status, task);
    }
    if let Some(index) = active_after_cutoff {
        let (status, task) = open[index];
        append_item(&mut text, status, task);
    }
    if open.len() > shown {
        let omitted = open.len() - shown;
        text.push_str(&format!("\n- ... (+{omitted} more)"));
    }
    text.push_str("\nMark any finished tasks done now.");
    text
}

/// 纠偏只补这一条，不重新消费本轮的一次性通知。
pub(super) fn thinking_redirect(detail: &str) -> Reminder {
    Reminder::once(
        reminder::key::THINKING,
        format!(
            "<system-interrupt reason=\"thinking_loop\">{detail}. Stop repeating the same reasoning; act on what you know or state the blocker and finish.</system-interrupt>"
        ),
    )
}

pub(super) struct Scope<'a> {
    pub(super) inner: &'a Arc<CoreInner>,
    pub(super) record: &'a Arc<crate::session::SessionRecord>,
    pub(super) runtime: &'a Arc<crate::service::SessionRuntime>,
    pub(super) op: &'a OperationContext,
    pub(super) session_id: &'a str,
    pub(super) prompt_id: &'a String,
    pub(super) project_config: &'a crate::ResolvedConfig,
    pub(super) surface: &'a crate::tools::catalog::Surface,
    pub(super) engine: moc_protocol::SessionEngine,
    pub(super) mode: crate::service::mode::Mode,
    pub(super) permission: moc_protocol::SessionPermission,
    pub(super) roster: &'a Option<String>,
    pub(super) mcp_index: &'a Option<String>,
    pub(super) mcp_state: &'a Option<crate::tools::declarations::McpStateReminder>,
    pub(super) cycle_redirect: Option<String>,
    pub(super) codex: Option<super::persistent::CodexTurn>,
    pub(super) first_turn: bool,
}

pub(super) async fn prepare(scope: Scope<'_>) -> Result<Vec<Reminder>, RpcError> {
    let Scope {
        inner,
        record,
        runtime,
        op,
        session_id,
        prompt_id,
        project_config,
        surface,
        engine,
        mode,
        permission,
        roster,
        mcp_index,
        mcp_state,
        mut cycle_redirect,
        codex,
        first_turn,
    } = scope;
    let mut candidates = Vec::new();
    {
        let s = record.state.lock().await;
        if s.plan_active
            && !s.session.is_subagent()
            && s.planning_strategy != moc_protocol::PlanStrategy::Normal
            && s.review_turn.is_none()
        {
            let strategy = s.planning_strategy;
            let research = if strategy == moc_protocol::PlanStrategy::Normal
                || s.review_turn.is_some()
            {
                ""
            } else {
                "Call plan with only research=scope and directions. Compare both reports before drafting; repeat if decisions change."
            };
            candidates.push(Reminder::durable("plan-contract",format!("Planning strategy: {strategy:?}. {research} End each new or revised plan with ## Acceptance or ## 验收 and one '- [ ] step ⇒ expected' per line. Use recommended_execution_strategy in exit_plan only, never in prose.")));
        } else if let Some(run) = s.active_plan_run() {
            candidates.push(Reminder::durable(
                "plan-contract",
                format!(
                    "Approved {:?} task. Follow the approved plan and verify its acceptance criteria. Summarize results in the final answer, noting any failed or unverified checks. Decisions: {:?}",
                    run.strategy, run.approval.contract.decisions
                ),
            ));
        } else {
            candidates.push(Reminder::retract(
                "plan-contract",
                "The previous plan contract is no longer active.",
            ));
        }
    }
    let boost = record.state.lock().await.boost.clone();
    if let Some(cp) = boost {
        let text = super::boost::reminder(inner, record, &cp).await?;
        candidates.push(Reminder::durable(reminder::key::BOOST, text));
    } else {
        candidates.push(Reminder::retract(
            reminder::key::BOOST,
            "Boost is over. Its role and handoffs no longer apply.",
        ));
    }
    if let Some(mut text) = crate::turbo::reminder(record).await? {
        if engine == moc_protocol::SessionEngine::Ptc {
            text.push_str("\nUse await tools.turbo({...}) alone in execute. Except for inspect, the action runs after successful script exit and execute returns its result.");
        }
        candidates.push(Reminder::durable(reminder::key::TURBO, text));
    } else {
        candidates.push(Reminder::retract(
            reminder::key::TURBO,
            "Turbo is over. Its instructions no longer apply.",
        ));
    }
    let todo = &project_config.tools.todo;
    if todo.enabled
        && todo.reminders
        && mode != crate::service::mode::Mode::Plan
        && surface.allows_in("todo", mode)
    {
        let mut state = record.state.lock().await;
        if let Some(open_items) = state.take_todo_reminder(todo) {
            let text = format_todo_stall(&state.todos, open_items);
            drop(state);
            candidates.push(Reminder::once(reminder::key::TODO_STALL, text));
            op.emit(SessionUpdate::TodoReminder {
                prompt_id: prompt_id.clone(),
                open_items,
            });
        }
    }
    let can_write = surface.has("write") || surface.has("edit");
    let engine_text = match engine {
        moc_protocol::SessionEngine::Standard if !can_write =>
            "Standard engine is active: call only this role's native tools directly. Workspace edits are unavailable.".into(),
        moc_protocol::SessionEngine::Ptc if !surface.has("execute") =>
            "PTC engine is active. This role has no callable tools.".into(),
        _ => engine_reminder(engine),
    };
    candidates.push(Reminder::durable(reminder::key::ENGINE, engine_text));
    // 模式提醒独立成条目：plan 进出与 ask 到期都会改写或撤掉它。
    let (revision, read_only_agent) = {
        let state = record.state.lock().await;
        (
            state.review_revision(),
            state.session.is_subagent() && (state.read_only_agent() || mode.read_only()),
        )
    };
    let mode_text = match mode {
        crate::service::mode::Mode::Plan if revision => Some("Automated plan revision. Do not ask or interview the user. Investigate, revise or rebut each ID; report external blockers for independent arbitration via exit_plan. Keep prior user decisions.".into()),
        crate::service::mode::Mode::Ask if !can_write => {
            Some("Ask mode applies to this prompt only: the workspace is read-only.".into())
        }
        crate::service::mode::Mode::Plan if !surface.has("plan") => {
            Some("Plan mode is active: the workspace is read-only.".into())
        }
        _ => mode_reminder(mode),
    };
    match mode_text {
        Some(mut text) => {
            if mode == crate::service::mode::Mode::Plan && surface.has("spawn_agent") {
                text.push_str(" Delegate only research to listed explorer or browser roles. Collect evidence with wait_agent before exit_plan. Do not change remote data.");
            }
            candidates.push(Reminder::durable(reminder::key::MODE, text));
        }
        None => candidates.push(Reminder::retract(
            reminder::key::MODE,
            if can_write { "The earlier execution mode no longer applies: the workspace is writable under the current engine." }
            else { "The earlier execution mode no longer applies. Role restrictions still apply." },
        )),
    }
    // Grill 强度每轮从最新会话状态实时读取，支持用户在待答或推理期间热切换并在下一轮即时生效。
    let live_grill = {
        let state = record.state.lock().await;
        if state.plan_active && !revision {
            state.grill
        } else {
            moc_protocol::GrillIntensity::Off
        }
    };
    match crate::grill::reminder_text(live_grill) {
        Some(text) => {
            candidates.push(Reminder::durable(reminder::key::GRILL, text));
        }
        None => candidates.push(Reminder::retract(
            reminder::key::GRILL,
            if revision {
                "Interviews are suspended during automatic revision. Do not ask the user."
            } else {
                crate::grill::RETRACT_REMINDER
            },
        )),
    }
    candidates.push(Reminder::durable(
        reminder::key::SANDBOX,
        if let Some(boundary) = runtime.turbo_boundary.read().as_ref() {
            let access = if boundary.readonly { "read-only" } else { "writable" };
            format!("Isolated sandbox: the assigned workspace at {} is {access}. Temporary files are private. Use foreground commands only; no additional directories or permission escalation.", boundary.cwd.display())
        } else if surface.has("bash") {
            sandbox_contract(
                permission,
                &project_config.sandbox,
                read_only_agent,
                session_id.starts_with(crate::ids::REVIEW_PREFIX),
            )
        } else {
            format!(
                "Sandbox mode: {}. Respect file access restrictions; never bypass denials.",
                permission.as_str()
            )
        },
    ));
    match &roster {
        Some(roster) => {
            candidates.push(Reminder::durable(reminder::key::ROSTER, roster.clone()));
        }
        // 清单消失时撤回旧条目：否则会话里会一直留着一份失效的可通信代理清单。
        None => candidates.push(Reminder::retract(
            reminder::key::ROSTER,
            "The earlier agent roster no longer applies: this session currently has no parent agent or siblings to coordinate with.",
        )),
    }
    // goal 上下文：受统一控制面门控——无目标、或处于活跃蜂群时撤回旧条目，
    // 防止向被禁用 `*_goal` 工具的蜂群协调者注入历史暂停目标的矛盾指引。
    let goal_view = {
        let state = record.state.lock().await;
        let snapshot = crate::service::control::SessionControlSnapshot::from_state(&state);
        snapshot
            .should_inject_goal_reminder()
            .then(|| {
                crate::goal::view(
                    state.goal.as_ref(),
                    state.goal_rounds_started,
                    runtime.goal_armed.is_armed(),
                )
            })
            .flatten()
    };
    match &goal_view {
        Some(goal) => candidates.push(Reminder::durable(
            reminder::key::GOAL,
            crate::goal::goal_context(goal),
        )),
        None => candidates.push(Reminder::retract(
            reminder::key::GOAL,
            "The earlier goal context no longer applies: this session has no active goal context.",
        )),
    }
    // 动态目录不进入系统前缀，正文不变时由提醒摘要去重。
    if let Some(index) = &mcp_index {
        candidates.push(Reminder::durable(reminder::key::MCP_INDEX, index.clone()));
    } else {
        candidates.push(Reminder::retract(
            reminder::key::MCP_INDEX,
            "The earlier MCP index no longer applies. Discover currently available tools through catalog.search().",
        ));
    }
    // MCP server 状态与工具集合快照：全员正常时静默记基线，仅异常或相对上次快照变更时注入一次。
    if let Some(state) = mcp_state {
        let item = if state.has_issue {
            Reminder::durable_with_fingerprint(
                reminder::key::MCP_STATE,
                state.text.clone(),
                state.fingerprint.clone(),
            )
        } else {
            Reminder::baseline_with_fingerprint(
                reminder::key::MCP_STATE,
                state.text.clone(),
                state.fingerprint.clone(),
            )
        };
        candidates.push(item);
    }
    if let Some(detail) = cycle_redirect.take() {
        candidates.push(Reminder::once(
            reminder::key::CYCLE,
            format!("<system-interrupt reason=\"tool_loop\">{detail}. Stop repeating: gather new evidence or summarize and finish. Another no-progress loop ends this prompt.</system-interrupt>"),
        ));
    }
    // notice 是一次性事实，drain 之后就不可重复获取。
    let notices = {
        let mut state = record.state.lock().await;
        runtime.jobs.mark_all_reported(&state.notices);
        std::mem::take(&mut state.notices)
    };
    if notices.iter().any(crate::goal::progress::is_delivery)
        && let Some(guard) = runtime.guard.lock().as_ref()
    {
        guard.goal_evidence.lock().interrupt();
    }
    for notice in notices {
        let Some(job) = notice.job else {
            if engine == moc_protocol::SessionEngine::ClmExperimental {
                crate::tools::clm::append_message(
                    &inner.sessions,
                    &record.state,
                    session_id,
                    &moc_llm::Message::custom(reminder::wrap(&notice.text)),
                )
                .await
                .map_err(to_rpc)?;
            }
            candidates.push(Reminder::once(reminder::key::NOTICE, notice.text));
            continue;
        };
        // 任务通知单独成条：它带实质交付内容，前端靠 job_notice 元数据渲染卡片，
        // 混进提醒大杂烩就没有可识别的结构了。
        let body = reminder::wrap(&notice.text);
        // CLM 请求只读取实时上下文，一次性通知还需同步进去，不能只留在 transcript。
        if engine == moc_protocol::SessionEngine::ClmExperimental {
            crate::tools::clm::append_message(
                &inner.sessions,
                &record.state,
                session_id,
                &moc_llm::Message::custom(body.clone()),
            )
            .await
            .map_err(to_rpc)?;
        }
        let entry = inner
            .sessions
            .append(
                session_id,
                EntryPayload::JobNotice {
                    job: job.clone(),
                    body: body.clone(),
                },
            )
            .await
            .map_err(to_rpc)?;
        op.emit(SessionUpdate::JobNotified {
            entry_id: entry.id().to_owned(),
            at_ms: entry.at_ms(),
            job,
            body,
        });
    }
    let now_local = first_turn.then(crate::system_prompt::reminder::local_time);
    {
        let mut reminder_state = runtime.reminders.lock().await;
        if let Some(now_local) = now_local.as_deref() {
            reminder_state.render(now_local);
        }
        // 已注入过的本地时间每轮都作为候选：压缩清空去重表后要补回历史。
        if let Some(text) = reminder_state.last_text() {
            candidates.push(Reminder::durable(
                reminder::key::LOCAL_TIME,
                text.to_owned(),
            ));
        }
    }
    // 报时随历史追加，后续请求保持原尾部不变；压缩后两项均可重新注入。
    if let Some(turn) = codex {
        candidates.push(Reminder::durable(
            reminder::key::PERSISTENT,
            turn.instructions(),
        ));
        candidates.push(Reminder::durable(
            reminder::key::PERSISTENT_TIME,
            turn.time(),
        ));
    } else {
        candidates.push(Reminder::retract(
            reminder::key::PERSISTENT,
            "The previous persistent mode deadline no longer applies.",
        ));
    }
    flush_reminders(inner, session_id, record, engine, &candidates, true).await?;
    // 已收到的子报告不能在取出候选时消耗；只确认本次实际写入提醒的键。
    if record
        .delivery_pending
        .load(std::sync::atomic::Ordering::Acquire)
    {
        crate::agents::delivery::recover(inner, session_id)
            .await
            .map_err(to_rpc)?;
    }
    let notices = record.state.lock().await.delivery.notices.clone();
    if !notices.is_empty() {
        let (keys, texts): (Vec<_>, Vec<_>) = notices.into_iter().unzip();
        let notice = [Reminder::once(reminder::key::NOTICE, texts.join("\n"))];
        let (message, items) = reminder::render(&reminder::select(&notice, &Default::default()));
        inner
            .sessions
            .append_turn(
                session_id,
                EntryPayload::Reminder { message, items },
                crate::session::entries::TurnCommit::Notifications { keys },
            )
            .await
            .map_err(to_rpc)?;
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ToolPolicy;
    use crate::service::mode::Mode;
    use crate::tools::catalog::ToolCatalog;
    use crate::tools::{ToolRegistry, ToolScope};
    use moc_mcp::{McpManager, McpSnapshot};
    use moc_protocol::{SessionEngine, TodoItem, TodoPhase, TodoStatus};

    fn item(status: TodoStatus, task: &str) -> TodoItem {
        TodoItem {
            status,
            task: task.into(),
            reason: None,
        }
    }

    fn catalog_with(scope: ToolScope) -> ToolCatalog {
        ToolCatalog::new(
            &ToolRegistry::new(),
            &McpSnapshot::default(),
            McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new()),
            Vec::new(),
            scope,
        )
        .expect("工具目录")
    }

    #[test]
    fn format_todo_stall_lists_open_items_and_preserves_active_when_truncated() {
        let single = vec![TodoPhase {
            phase: "p1".into(),
            items: vec![
                item(TodoStatus::Completed, "done task"),
                item(TodoStatus::Blocked, "blocked task"),
                item(TodoStatus::InProgress, "current task"),
            ],
        }];
        assert_eq!(
            format_todo_stall(&single, 1),
            "1 todo open:\n- [/] current task\nMark any finished tasks done now."
        );

        let mut many_items: Vec<TodoItem> = (1..=14)
            .map(|i| item(TodoStatus::Pending, &format!("task {i}")))
            .collect();
        many_items.push(item(TodoStatus::InProgress, "late active task"));
        let many = vec![TodoPhase {
            phase: "p1".into(),
            items: many_items,
        }];
        let rendered = format_todo_stall(&many, 15);
        assert!(rendered.starts_with("15 todos open:\n- [ ] task 1\n"));
        assert!(rendered.contains("\n- [ ] task 11\n- [/] late active task\n- ... (+3 more)\n"));
        assert!(!rendered.contains("task 12"));
        assert!(rendered.ends_with("Mark any finished tasks done now."));
    }

    #[test]
    fn todo_reachable_supports_ptc_and_respects_scope_policy() {
        let root = tempfile::tempdir().unwrap();
        let config = crate::ResolvedConfig::load(&crate::CoreConfig {
            cwd: root.path().to_owned(),
            home: root.path().join("home"),
            ..Default::default()
        })
        .unwrap();
        let top = catalog_with(ToolScope::top()).surface(SessionEngine::Ptc, true, &config);
        assert!(top.allows_in("todo", Mode::Default));
        assert!(top.allows_in("todo", Mode::Ask));
        for denied in ["execute", "todo"] {
            let mut scope = ToolScope::top();
            scope.policy = Some(ToolPolicy::Deny([denied.to_owned()].into()));
            let surface = catalog_with(scope).surface(SessionEngine::Ptc, true, &config);
            assert!(!surface.allows_in("todo", Mode::Default));
        }
    }
}
