//! Enter 补充当前提示（待发送区，安全边界注入），Ctrl+Enter 排队；`queue_on_enter` 互换两者。
//!
//! 补充消息只有 core 发来 `SteeringApplied` 后才移入转写；队列消息在真正发出
//! `session/prompt` / `session/bash` 时才移出待发送区。`interrupt` 仍是用户
//! 显式选择的“立即停止再提问”例外。

use crate::{
    app::{App, Focus},
    config::ActiveSubmit,
    protocol::{AppEvent, EmbeddedConnection},
    widgets::prompt::PromptState,
};
use moc_i18n::t;
use moc_protocol::{
    BashCommand, BashParams, ClientHandle, InputPart, PromptParams, SessionBash, SessionPrompt,
    SessionRetry, SessionRetryParams, SessionSteer, SessionUnsteer, SteerParams, UnsteerParams,
    methods::PromptMode,
};
use tokio::sync::mpsc::UnboundedSender;

pub struct QueuedPrompt {
    pub id: u64,
    pub draft: PromptState,
    /// 仅对本条消息生效的执行模式（`/ask` 注入）；`None` 时使用会话模式。
    pub mode: Option<PromptMode>,
}

/// 待发送补充消息的撤回动作：恢复到输入框编辑，或直接丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithdrawAction {
    Edit,
    Discard,
}

/// 已提交给 core、但还没在安全边界写入会话的补充消息。
pub struct PendingSteer {
    pub id: u64,
    pub draft: PromptState,
    /// 待发送区与转写的展示文本（保留 `[image#N]` 占位供高亮）。
    pub display_text: String,
    /// core `message.text()` 的同口径文本：`SteeringApplied` 先于 RPC 回执
    /// 到达时按它认领先到的那条待发送项（图片不占文本）。
    pub echo_text: String,
    /// `session/steer` 接受后由 core 分配的 ID；发送途中撤回时仍为 `None`。
    pub core_id: Option<u64>,
    /// `Some` 表示用户已请求撤回，等待 core 回执；该项暂时不渲染。
    pub withdrawal: Option<WithdrawAction>,
}

/// `alternate` 表示经 queue 键位（默认 Ctrl+Enter）提交：默认排队，`queue_on_enter` 时改为按偏好补充或中断。
pub fn submit(app: &mut App, connection: &EmbeddedConnection, alternate: bool) {
    if app.skills_compacting {
        app.set_notice(t!("tui.queue.skills_busy"));
        return;
    }
    if crate::btw::submit(app, connection) {
        return;
    }
    if app.prompt.is_empty() {
        return;
    }
    if app.read_only {
        app.set_notice(t!("tui.queue.read_only"));
        return;
    }
    if let Some(wt) = app.session.as_ref().and_then(|s| s.worktree.as_ref()) {
        match wt.status {
            moc_protocol::methods::SessionWorktreeStatus::Preparing => {
                app.set_notice(t!("tui.worktree.blocked_preparing"));
                return;
            }
            moc_protocol::methods::SessionWorktreeStatus::PrepareFailed => {
                app.set_notice(t!("tui.worktree.blocked_prepare_failed"));
                return;
            }
            moc_protocol::methods::SessionWorktreeStatus::Cleaned => {
                app.set_notice(t!("tui.worktree.blocked_cleaned"));
                return;
            }
            moc_protocol::methods::SessionWorktreeStatus::Active
            | moc_protocol::methods::SessionWorktreeStatus::DetachedMain => {}
        }
    }
    if app.prompt.is_bash_command() && app.prompt.has_attached_images() {
        app.set_notice(t!("tui.queue.no_images"));
        return;
    }
    // 先确认会话存在，再动输入框：被拒绝的草稿要原样留在用户手里。
    let Some(session) = app.require_session() else {
        return;
    };
    let (draft, history) = app.prompt.take_submitted_draft();
    if let Some(text) = history {
        app.record_input_history(&text);
    }
    let queued = alternate != app.preferences.queue_on_enter;
    enqueue(app, connection, session, draft, queued, None);
    if let Some(stash) = app.prompt_stash.take() {
        app.prompt.restore_draft(stash);
        crate::refs::request_inspection(app, connection);
    }
}

/// 直接投递一条现成草稿并指定单次提示模式（`/ask <提示词>` 用），不经输入框。
///
/// 始终按「忙则排队」处理：临时模式无法通过 steering 注入进行中的提示，
/// 因此必须作为独立提示发送。
pub fn submit_with_mode(
    app: &mut App,
    connection: &EmbeddedConnection,
    draft: PromptState,
    mode: PromptMode,
) {
    let Some(session) = app.require_session() else {
        return;
    };
    enqueue(app, connection, session, draft, true, Some(mode));
}

/// 把草稿投递到 `session` 的待发送区（补充、排队或直接派发）。
fn enqueue(
    app: &mut App,
    connection: &EmbeddedConnection,
    session: String,
    draft: PromptState,
    queued: bool,
    mode: Option<PromptMode>,
) {
    app.next_queue_id += 1;
    let prompt = QueuedPrompt {
        id: app.next_queue_id,
        draft,
        mode,
    };
    // 手动命令始终独立执行，绝不经 steering 注入正在运行的 agent。
    let manual = mode.is_none() && prompt.draft.is_bash_command();
    let busy = app.prompt_running || app.inflight_prompts.contains(&session);
    if queued || !busy || manual {
        app.queues
            .entry(session.clone())
            .or_default()
            .push_back(prompt);
        dispatch(app, connection);
        sync_continuation_hold(app, connection, &session);
    } else if app.preferences.active_submit == ActiveSubmit::Interrupt {
        app.interrupt_pending.insert(session.clone());
        app.queues
            .entry(session.clone())
            .or_default()
            .push_front(prompt);
        sync_continuation_hold(app, connection, &session);
        app.cancel_requested = true;
        crate::event::cancel_prompt(&connection.client, app);
    } else {
        debug_assert!(prompt.mode.is_none(), "临时模式必须走独立队列");
        let parts = prompt.draft.preview_parts();
        let display_text = prompt.draft.expanded_text();
        let echo_text = parts_echo(&parts);
        let prompt_id = prompt.id;
        app.steers
            .entry(session.clone())
            .or_default()
            .push_back(PendingSteer {
                id: prompt_id,
                draft: prompt.draft,
                display_text,
                echo_text,
                core_id: None,
                withdrawal: None,
            });
        spawn_steer(
            &connection.client,
            session,
            prompt_id,
            parts,
            app.events.clone(),
        );
    }
}

/// 同步当前连接对该会话的 `session/continuation_hold` 让位状态：
/// 只要本地队列仍有未发项、或刚从队列发出的项仍在飞，就让 Goal 轮间让位，
/// 待该项返回且队列彻底清空后再释放，彻底消除 `session/prompt` 与释放 RPC 的乱序竞态。
pub fn sync_continuation_hold(app: &mut App, connection: &EmbeddedConnection, session_id: &str) {
    let should_hold = app
        .queues
        .get(session_id)
        .is_some_and(|queue| !queue.is_empty())
        || app.inflight_queued.contains(session_id);
    let currently_held = app.continuation_held.contains(session_id);
    if should_hold == currently_held {
        return;
    }
    if should_hold {
        app.continuation_held.insert(session_id.to_owned());
    } else {
        app.continuation_held.remove(session_id);
    }
    let client = connection.client.clone();
    let sid = session_id.to_owned();
    moc_shared::task::spawn(async move {
        let _ = client
            .call::<moc_protocol::SessionContinuationHold>(
                moc_protocol::SessionContinuationHoldParams {
                    session_id: sid,
                    held: should_hold,
                },
            )
            .await;
    });
}

fn spawn_steer(
    client: &ClientHandle,
    session: String,
    prompt_id: u64,
    input: Vec<InputPart>,
    events: UnboundedSender<AppEvent>,
) {
    let client = client.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<SessionSteer>(SteerParams {
                session_id: session.clone(),
                input,
            })
            .await
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::SteerReturned {
            session,
            prompt_id,
            result,
        });
    });
}

/// 请求 core 撤回一条尚未写入会话的补充消息。
pub fn request_unsteer(
    app: &App,
    connection: &EmbeddedConnection,
    session: String,
    prompt_id: u64,
    core_id: u64,
    action: WithdrawAction,
) {
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<SessionUnsteer>(UnsteerParams {
                session_id: session.clone(),
                id: core_id,
            })
            .await
            .map(|result| result.removed)
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::UnsteerReturned {
            session,
            prompt_id,
            action,
            result,
        });
    });
}

pub fn dispatch(app: &mut App, connection: &EmbeddedConnection) {
    let Some(session) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    let steers_pending = app
        .steers
        .get(&session)
        .is_some_and(|entries| !entries.is_empty());
    if app.prompt_running
        || app.inflight_prompts.contains(&session)
        || app.inflight_session_ops.contains(&session)
        || steers_pending
        || app.modal.is_some()
        || app.settings.is_some()
    {
        return;
    }
    let Some(mut prompt) = app
        .queues
        .get_mut(&session)
        .and_then(|queue| queue.pop_front())
    else {
        sync_continuation_hold(app, connection, &session);
        return;
    };
    // 展示文本要在拆块之前取：保留 `[image#N]` 占位供转写高亮。
    let display_text = prompt.draft.expanded_text();
    let parts = prompt.draft.build_input_parts();
    let command = if prompt.mode.is_none()
        && let [InputPart::Text { text }] = parts.as_slice()
    {
        BashCommand::parse(text)
    } else {
        None
    };
    if command.is_none() {
        app.push_user(display_text);
    }
    app.inflight_prompts.insert(session.clone());
    if app.continuation_held.contains(&session) {
        app.inflight_queued.insert(session.clone());
    }
    app.prompt_running = true;
    // 当前提示实际生效的模式：覆盖值仅在提示内展示，不改写会话状态。
    app.transient_mode = prompt.mode;
    if let Some(command) = command {
        send_bash(&connection.client, session, command, app.events.clone());
    } else {
        send_prompt(
            &connection.client,
            session,
            parts,
            prompt.mode,
            app.events.clone(),
        );
    }
}

pub fn send_prompt(
    client: &ClientHandle,
    session_id: String,
    parts: Vec<InputPart>,
    mode: Option<PromptMode>,
    events: UnboundedSender<AppEvent>,
) {
    send_prompt_with_plan(client, session_id, parts, mode, false, events);
}

pub fn send_prompt_with_plan(
    client: &ClientHandle,
    session_id: String,
    parts: Vec<InputPart>,
    mode: Option<PromptMode>,
    enter_plan: bool,
    events: UnboundedSender<AppEvent>,
) {
    send_prompt_with_plan_and_grill(client, session_id, parts, mode, enter_plan, None, events);
}

pub fn send_prompt_with_plan_and_grill(
    client: &ClientHandle,
    session_id: String,
    parts: Vec<InputPart>,
    mode: Option<PromptMode>,
    enter_plan: bool,
    grill: Option<moc_protocol::GrillIntensity>,
    events: UnboundedSender<AppEvent>,
) {
    send_prompt_with_options(
        client, session_id, parts, mode, enter_plan, false, grill, events,
    );
}

pub fn send_prompt_with_goal(
    client: &ClientHandle,
    session_id: String,
    parts: Vec<InputPart>,
    events: UnboundedSender<AppEvent>,
) {
    send_prompt_with_options(client, session_id, parts, None, false, true, None, events);
}

#[expect(
    clippy::too_many_arguments,
    reason = "集中构造 session/prompt 参数，避免为 enter_plan/enter_goal/grill 组合再造多层包装"
)]
fn send_prompt_with_options(
    client: &ClientHandle,
    session_id: String,
    parts: Vec<InputPart>,
    mode: Option<PromptMode>,
    enter_plan: bool,
    enter_goal: bool,
    grill: Option<moc_protocol::GrillIntensity>,
    events: UnboundedSender<AppEvent>,
) {
    let client = client.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<SessionPrompt>(PromptParams {
                session_id: session_id.clone(),
                input: parts,
                mode,
                enter_plan,
                enter_goal,
                grill,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::PromptReturned {
            session: session_id,
            result,
        });
    });
}

/// `/retry`：不追加用户消息，按现有上下文重新发起一次提示。
///
/// 结果复用 [`AppEvent::PromptReturned`]，收尾、错误提示与队列派发都和普通提示一致。
pub fn send_retry(client: &ClientHandle, session_id: String, events: UnboundedSender<AppEvent>) {
    let client = client.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<SessionRetry>(SessionRetryParams {
                session_id: session_id.clone(),
            })
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::PromptReturned {
            session: session_id,
            result,
        });
    });
}

fn send_bash(
    client: &ClientHandle,
    session_id: String,
    command: BashCommand,
    events: UnboundedSender<AppEvent>,
) {
    let client = client.clone();
    moc_shared::task::spawn(async move {
        let result = client
            .call::<SessionBash>(BashParams {
                session_id: session_id.clone(),
                command,
            })
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from);
        let _ = events.send(AppEvent::PromptReturned {
            session: session_id,
            result,
        });
    });
}

/// 按本地 ID 查找一条待发送补充消息。
pub fn steer_mut<'a>(app: &'a mut App, session: &str, id: u64) -> Option<&'a mut PendingSteer> {
    app.steers
        .get_mut(session)?
        .iter_mut()
        .find(|entry| entry.id == id)
}

/// 按本地 ID 取出一条待发送补充消息。
pub fn take_steer(app: &mut App, session: &str, id: u64) -> Option<PendingSteer> {
    let entries = app.steers.get_mut(session)?;
    let index = entries.iter().position(|entry| entry.id == id)?;
    entries.remove(index)
}

fn take_steer_by_core(app: &mut App, session: &str, core_id: u64) -> Option<PendingSteer> {
    let entries = app.steers.get_mut(session)?;
    let index = entries
        .iter()
        .position(|entry| entry.core_id == Some(core_id))?;
    entries.remove(index)
}

/// core 回执的 `text` 形态：与 `message.text()` 同口径——只拼接文本块，
/// 图片不参与（展示文本里的 `[image#N]` 占位在此被剔除）。
fn parts_echo(parts: &[InputPart]) -> String {
    let mut out = String::new();
    for part in parts {
        if let InputPart::Text { text } = part {
            out.push_str(text);
        }
    }
    out
}

/// 事件先于 RPC 响应时按正文认领最早的一条；只匹配还没挂 core ID 的项。
fn take_unresolved_steer_by_text(app: &mut App, session: &str, text: &str) -> Option<PendingSteer> {
    let entries = app.steers.get_mut(session)?;
    let index = entries
        .iter()
        .position(|entry| entry.core_id.is_none() && entry.echo_text == text)?;
    entries.remove(index)
}

/// core 已把补充消息写入会话：移出待发送区，并在当前会话补一条用户消息。
pub fn steering_applied(app: &mut App, session: &str, id: u64, text: &str, current: bool) {
    steering_applied_with_entry(app, session, id, text, None, current);
}

pub fn steering_applied_with_entry(
    app: &mut App,
    session: &str,
    id: u64,
    text: &str,
    entry_id: Option<&str>,
    current: bool,
) {
    if !app
        .resolved_steers
        .entry(session.to_owned())
        .or_default()
        .insert(id)
    {
        return;
    }
    let already_shown = current && entry_id.is_some_and(|eid| app.seen_user_entries.contains(eid));
    if current && let Some(eid) = entry_id {
        app.seen_user_entries.insert(eid.to_owned());
    }
    let mut pending = take_steer_by_core(app, session, id);
    if pending.is_none() {
        pending = take_unresolved_steer_by_text(app, session, text);
    }
    match pending {
        Some(entry) => {
            if entry.withdrawal.is_some() {
                app.set_notice(t!("tui.queue.too_late"));
            }
            if current && !already_shown {
                let body = if entry.display_text.is_empty() {
                    text.to_owned()
                } else {
                    entry.display_text
                };
                app.push_user(if body.is_empty() {
                    t!("tui.queue.image").into_owned()
                } else {
                    body
                });
            }
        }
        None if current && !already_shown => {
            let body = if text.is_empty() {
                t!("tui.queue.image").into_owned()
            } else {
                text.to_owned()
            };
            app.push_user(body);
        }
        None => {}
    }
}

/// 把撤回的草稿恢复到输入框；输入框已有待编辑草稿时排回队列，避免覆盖。
pub fn restore_or_requeue(
    app: &mut App,
    connection: &EmbeddedConnection,
    session: &str,
    prompt: QueuedPrompt,
) {
    if app.prompt_stash.is_some() {
        app.set_notice(t!("tui.queue.draft_queued"));
        app.queues
            .entry(session.to_owned())
            .or_default()
            .push_front(prompt);
        sync_continuation_hold(app, connection, session);
        return;
    }
    if !app.prompt.is_empty() {
        app.prompt_stash = Some(app.prompt.take_draft());
    }
    app.prompt.restore_draft(prompt.draft);
    app.focus = Focus::Prompt;
    crate::refs::request_inspection(app, connection);
}

pub fn edit(app: &mut App, connection: &EmbeddedConnection, id: u64) {
    let Some(session) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    if app.prompt_stash.is_some() {
        app.set_notice(t!("tui.queue.edit_first"));
        return;
    }
    if let Some(pending) = app.steers.get_mut(&session).and_then(|entries| {
        entries
            .iter_mut()
            .find(|entry| entry.id == id && entry.withdrawal.is_none())
    }) {
        pending.withdrawal = Some(WithdrawAction::Edit);
        let (prompt_id, core_id) = (pending.id, pending.core_id);
        if let Some(core_id) = core_id {
            request_unsteer(
                app,
                connection,
                session,
                prompt_id,
                core_id,
                WithdrawAction::Edit,
            );
        }
        return;
    }
    let Some(queue) = app.queues.get_mut(&session) else {
        return;
    };
    let Some(index) = queue.iter().position(|entry| entry.id == id) else {
        return;
    };
    let prompt = queue.remove(index).expect("已找到队列项");
    restore_or_requeue(app, connection, &session, prompt);
    sync_continuation_hold(app, connection, &session);
}

pub fn remove(app: &mut App, connection: &EmbeddedConnection, id: u64) {
    let Some(session) = app.session.as_ref().map(|session| session.id.clone()) else {
        return;
    };
    if let Some(pending) = app.steers.get_mut(&session).and_then(|entries| {
        entries
            .iter_mut()
            .find(|entry| entry.id == id && entry.withdrawal.is_none())
    }) {
        pending.withdrawal = Some(WithdrawAction::Discard);
        let (prompt_id, core_id) = (pending.id, pending.core_id);
        if let Some(core_id) = core_id {
            request_unsteer(
                app,
                connection,
                session,
                prompt_id,
                core_id,
                WithdrawAction::Discard,
            );
        }
        return;
    }
    if let Some(queue) = app.queues.get_mut(&session) {
        queue.retain(|entry| entry.id != id);
    }
    sync_continuation_hold(app, connection, &session);
}

pub fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    use crate::render::{overlay, wrap};
    use ratatui::{
        layout::Rect,
        style::Style,
        text::{Line, Span},
        widgets::Paragraph,
    };
    app.queue_hits.clear();
    app.queue_area = ratatui::layout::Rect::default();
    let Some(session) = &app.session else {
        return;
    };
    let steers: Vec<&PendingSteer> = app
        .steers
        .get(&session.id)
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| entry.withdrawal.is_none())
                .collect()
        })
        .unwrap_or_default();
    let queue_len = app.queues.get(&session.id).map_or(0, |queue| queue.len());
    let total = steers.len() + queue_len;
    if total == 0 {
        return;
    }
    let (bottom, right, max_width, available) = if app.btw.area.is_empty() {
        let completion_height = if let Some(completion) = &app.completion {
            crate::render::modal::completion_menu_height(
                completion.candidates.len(),
                app.prompt_area.y,
            )
        } else {
            0
        };
        let available = app.prompt_area.y.saturating_sub(completion_height);
        (
            app.prompt_area.y.saturating_sub(completion_height),
            app.prompt_area.right(),
            app.prompt_area.width,
            available.saturating_sub(2),
        )
    } else {
        let area = app.scrollback_area;
        (area.bottom(), area.right(), area.width, area.height)
    };
    if available < 3 || max_width < 4 {
        return;
    }
    let visible = total.min(usize::from(available.saturating_sub(2))).min(6);
    debug_assert!(visible <= 6, "队列预览上界为六行");
    let height = u16::try_from(visible).expect("队列视图最多六行") + 2;
    if bottom < height {
        return;
    }
    let width = max_width.min(66);
    let area = Rect::new(
        right.saturating_sub(width),
        bottom.saturating_sub(height),
        width,
        height,
    );
    app.queue_area = area;
    app.queue_offset = app.queue_offset.min(total.saturating_sub(visible));
    let theme = app.theme;
    overlay::paint_opaque(
        frame.buffer_mut(),
        area,
        Style::new().bg(theme.bg_base).fg(theme.text_primary),
    );
    // 插队和队列都非零时才分列计数，只有一种就只看总数。
    let breakdown = if !steers.is_empty() && queue_len > 0 {
        t!("tui.queue.breakdown_fmt", s = steers.len(), q = queue_len).into_owned()
    } else {
        String::new()
    };
    let title = t!("tui.queue.title_fmt", total = total, breakdown = breakdown).into_owned();
    let panel = overlay::panel(theme).title(overlay::title_span(
        &title,
        usize::from(area.width.saturating_sub(4)),
        theme,
    ));
    // 正文行：左右内边距之内，最右两列留给「×」。
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    let text_width = usize::from(inner.width.saturating_sub(2));

    let mut rows: Vec<(u64, bool, usize, String)> = Vec::with_capacity(total);
    for (index, pending) in steers.iter().enumerate() {
        let text = pending
            .display_text
            .lines()
            .next()
            .map_or_else(|| t!("tui.queue.image").into_owned(), str::to_owned);
        rows.push((pending.id, true, index + 1, text));
    }
    if let Some(queue) = app.queues.get(&session.id) {
        for (index, prompt) in queue.iter().enumerate() {
            let text = prompt
                .draft
                .text
                .lines()
                .next()
                .map_or_else(|| t!("tui.queue.image").into_owned(), str::to_owned);
            rows.push((prompt.id, false, index + 1, text));
        }
    }
    for (row_index, (id, is_steer, number, text)) in rows
        .into_iter()
        .skip(app.queue_offset)
        .take(visible)
        .enumerate()
    {
        let row = Rect::new(
            inner.x,
            inner.y + u16::try_from(row_index).expect("队列视图最多六行"),
            inner.width.saturating_sub(2),
            1,
        );
        let (kind, label) = if is_steer {
            (t!("tui.queue.steer"), Style::new().fg(theme.accent_running))
        } else {
            (t!("tui.queue.queued"), Style::new().fg(theme.text_primary))
        };
        let body = wrap::truncate(
            format!("{number}. {text}"),
            text_width.saturating_sub(wrap::str_width(&kind) + 1),
        )
        .into_owned();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{kind} "), label),
                Span::raw(body),
            ])),
            row,
        );
        let cancel = Rect::new(area.right().saturating_sub(3), row.y, 2, 1);
        frame.render_widget(
            Paragraph::new("×").style(Style::new().fg(theme.gray)),
            cancel,
        );
        app.queue_hits.push((id, row, cancel));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Block;
    use moc_protocol::{SessionAutonomy, SessionEngine, SessionInfo, SessionPermission};
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    fn app_with_session() -> App {
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(crate::theme::Theme::global(), events);
        app.session = Some(SessionInfo {
            id: "ses_test".into(),
            title: "测试".into(),
            model: "test/model".into(),
            permission: SessionPermission::Full,
            engine: SessionEngine::Standard,
            autonomy: SessionAutonomy::Default,
            plan_active: false,
            grill: moc_protocol::GrillIntensity::Off,
            pending_plans: 0,
            fast_mode: false,
            engine_locked: false,
            parent_session_id: None,
            forked_from: None,
            agent_preset: None,
            delegation_depth: 0,
            cwd: "/tmp".into(),
            created_at_ms: 0,
            updated_at_ms: 0,
            lock: None,
            worktree: None,
        });
        app
    }

    fn pending(id: u64, text: &str, core_id: Option<u64>) -> PendingSteer {
        PendingSteer {
            id,
            draft: PromptState::from_text(text.into()),
            display_text: text.into(),
            echo_text: text.into(),
            core_id,
            withdrawal: None,
        }
    }

    #[test]
    fn steering_applied_moves_pending_once() {
        let mut app = app_with_session();
        app.steers
            .entry("ses_test".into())
            .or_default()
            .push_back(pending(1, "先保留原文件", Some(7)));
        steering_applied(&mut app, "ses_test", 7, "先保留原文件", true);
        assert!(app.steers["ses_test"].is_empty());
        assert_eq!(app.blocks.len(), 1);
        assert!(matches!(
            &app.blocks[0].block,
            Block::User { text } if text == "先保留原文件"
        ));
        // 同一事件重复到达不得重复写转写。
        steering_applied(&mut app, "ses_test", 7, "先保留原文件", true);
        assert_eq!(app.blocks.len(), 1);
    }

    #[test]
    fn steering_event_before_response_claims_pending_by_text() {
        let mut app = app_with_session();
        app.steers
            .entry("ses_test".into())
            .or_default()
            .push_back(pending(3, "图片消息", None));
        steering_applied(&mut app, "ses_test", 9, "图片消息", true);
        assert!(app.resolved_steers["ses_test"].contains(&9));
        assert_eq!(app.blocks.len(), 1, "事件先到也要先写用户块");
        assert!(app.steers["ses_test"].is_empty(), "按正文认领后立即移除");
    }

    #[test]
    fn steering_event_without_matching_pending_still_records_resolution() {
        let mut app = app_with_session();
        steering_applied(&mut app, "ses_test", 10, "事件文本", true);
        assert!(app.resolved_steers["ses_test"].contains(&10));
        assert_eq!(app.blocks.len(), 1);
    }

    #[test]
    fn non_current_session_does_not_write_transcript() {
        let mut app = app_with_session();
        app.steers
            .entry("ses_other".into())
            .or_default()
            .push_back(pending(4, "别的会话", Some(12)));
        steering_applied(&mut app, "ses_other", 12, "别的会话", false);
        assert!(app.blocks.is_empty());
        assert!(app.steers["ses_other"].is_empty());
        assert!(app.resolved_steers["ses_other"].contains(&12));
    }

    #[test]
    fn pending_panel_shows_steering_and_queue_groups() {
        let mut app = app_with_session();
        app.prompt_area = Rect::new(0, 10, 80, 3);
        app.steers
            .entry("ses_test".into())
            .or_default()
            .push_back(pending(1, "插队内容", Some(7)));
        app.queues
            .entry("ses_test".into())
            .or_default()
            .push_back(QueuedPrompt {
                id: 2,
                draft: PromptState::from_text("排队内容".into()),
                mode: None,
            });
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let surface = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        let compact = surface.replace(' ', "");
        assert!(compact.contains("Pending2"), "surface:\n{surface}");
        assert!(compact.contains("插队内容"), "surface:\n{surface}");
        assert!(compact.contains("排队内容"), "surface:\n{surface}");
        assert!(compact.contains("Steer1."), "surface:\n{surface}");
        assert!(compact.contains("Queue1."), "surface:\n{surface}");
    }

    #[test]
    fn queue_popup_uses_rounded_borders() {
        let mut app = app_with_session();
        app.prompt_area = Rect::new(0, 10, 80, 3);
        app.queues
            .entry("ses_test".into())
            .or_default()
            .push_back(QueuedPrompt {
                id: 1,
                draft: PromptState::from_text("测试排队".into()),
                mode: None,
            });
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let area = app.queue_area;
        assert!(area.width >= 4 && area.height >= 3);
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer.cell((area.x, area.y)).unwrap().symbol(), "╭");
        assert_eq!(
            buffer.cell((area.right() - 1, area.y)).unwrap().symbol(),
            "╮"
        );
        assert_eq!(
            buffer.cell((area.x, area.bottom() - 1)).unwrap().symbol(),
            "╰"
        );
        assert_eq!(
            buffer
                .cell((area.right() - 1, area.bottom() - 1))
                .unwrap()
                .symbol(),
            "╯"
        );
    }
}
