use std::sync::Arc;

use anyhow::Context as _;
use moc_i18n::t;
use moc_protocol::SessionEngine;
use moc_shared::host::TuiHost;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::app::{App, Focus};
use crate::input::{InputEvent, InputThread};
use crate::modal::{Modal, SessionScope};
use crate::protocol::{AppEvent, ClipboardPayload, EmbeddedConnection, connect_embedded};
use crate::render;
use crate::terminal::TerminalGuard;
use crate::theme::Theme;
use crate::transcript::DetailLevel;
use crate::transcript::NoteTone;

/// TUI 启动参数（从 CLI 参数翻译而来）。
#[derive(Debug, Clone, Default)]
pub struct TuiOptions {
    /// 工作目录；`None` 用 core 当前目录。
    pub cwd: Option<String>,
    /// 模型 selector；`None` 用 core 默认。
    pub model: Option<String>,
    /// 新会话的引擎。
    pub engine: SessionEngine,
    /// 新会话直接进入 plan 叠加态。
    pub plan: bool,
    /// `None` = 新会话；`Some(None)` = 恢复当前目录最近会话；`Some(Some(id))` = 指定会话。
    pub resume: Option<Option<String>>,
    /// 启动即发送的提示词（`moc "提示词"`）。
    pub initial_prompt: Option<String>,
    /// 启动覆盖显示档位；工具的 Full 按简略处理，`None` 用偏好设置。
    pub detail: Option<DetailLevel>,
    /// 启动时在受管 Git Worktree 中创建新会话（`--worktree`）。
    pub worktree: Option<moc_protocol::methods::SessionNewWorktreeSpec>,
    /// 来自启动器的产品更新状态，非交互前端不订阅。
    pub updates: Option<tokio::sync::watch::Receiver<moc_shared::update::UpdateStatus>>,
}

/// 运行 TUI 直到退出。
pub async fn run(core: Arc<dyn TuiHost>, opts: TuiOptions) -> anyhow::Result<()> {
    init_logging();
    let theme = Theme::global();
    let (tui_store, preferences) = crate::config::TuiStore::load(&core.config_home())?;
    let mut guard = TerminalGuard::enter()?;

    let (events, mut event_rx) = unbounded_channel::<AppEvent>();
    let mut connection = connect_embedded(Arc::clone(&core), events.clone())
        .await
        .context(t!("tui.err.connect_backend"))?;

    let mut app = App::new(theme, events.clone());
    app.sandbox_modes = connection.sandbox.modes.clone();
    app.sandbox_diagnostics = connection.sandbox.diagnostics();
    // 终端能力（图形协议 + DEC 2026 同步输出）只探测一次：必须早于
    // 输入线程启动（探测要直接读 fd 0 的应答）
    let caps = crate::render::graphics::probe();
    app.graphics = caps.graphics;
    app.sync_output = caps.sync_output;
    app.keyboard_enhanced = guard.keyboard_enhanced();
    app.win32_input = guard.enable_win32_input();
    guard.set_sync_output(caps.sync_output);
    app.thinking_detail = preferences.thinking_detail;
    app.tool_detail = preferences.tool_detail;
    if let Some(level) = opts.detail {
        app.thinking_detail = level;
        app.tool_detail = level.tool_preset();
    }
    app.statusline_template = preferences.statusline.clone();
    app.keymap = crate::config::KeyMap::compile(&preferences)?;
    app.preferences = preferences;
    app.load_input_history(&core.config_home());
    app.tui_store = Some(tui_store);
    app.startup_engine = opts.engine;
    app.startup_plan = opts.plan;
    app.startup_pending = opts.initial_prompt.clone();
    app.startup_tip = connection.client.server().startup_tip.clone();
    bootstrap(&connection.client, &mut app, &opts).await;
    if app.session.is_some() {
        commands::refresh_permissions(&mut app, &connection, false);
    }
    // 启动时把会话累计用量与当前工作区 MCP 状态拉回来，用户发消息前就能看到慢/失败的 MCP。
    refresh_usage(&mut app, &connection, false);
    refresh_mcp(&app, &connection, false);
    // 启动目录在 bootstrap 才拿到；无会话时按它过滤「按项目」历史。
    app.refresh_input_history();
    if app.session.is_none() && app.models.is_empty() {
        crate::settings::open(&mut app, &connection);
    }

    if app.session.is_some()
        && let Some(text) = app.startup_pending.take()
    {
        app.prompt.insert_str_raw(&text);
        crate::queue::submit(&mut app, &connection, false);
    }

    if let Some(mut updates) = opts.updates {
        let events = events.clone();
        moc_shared::task::spawn(async move {
            let mut notified = None;
            loop {
                {
                    let status = updates.borrow_and_update();
                    if let Some(tag) = &status.target
                        && notified.as_ref() != Some(tag)
                    {
                        notified = Some(tag.clone());
                        let _ = events.send(AppEvent::Notice(
                            t!("tui.event.new_version", tag = tag.as_str()).into_owned(),
                        ));
                    }
                }
                if updates.changed().await.is_err() {
                    break;
                }
            }
        });
    }
    let mut input = InputThread::spawn(app.win32_input);
    let result = event_loop(
        &mut guard,
        &mut app,
        &mut input,
        &mut event_rx,
        &mut connection,
    )
    .await;

    connection.shutdown().await;
    guard.restore();
    result
}

pub(crate) mod boost;
mod bootstrap;
pub(crate) mod turbo;
pub(crate) use bootstrap::attach_and_notify;
pub(crate) use bootstrap::attach_session;
pub(crate) use bootstrap::bootstrap;
use bootstrap::init_logging;
use bootstrap::load_and_attach_session;
pub(crate) use bootstrap::load_display_session;
use bootstrap::load_mutation_page;
use bootstrap::refresh_git_branch;
mod context;
pub(crate) use context::apply_context_content;
use context::refresh_context;
mod plugins;
use plugins::refresh_plugins;
pub(crate) mod mcp;
use mcp::refresh_mcp;
mod agents;
use agents::apply_focus_loaded;
use agents::load_subagents_for_parent;
mod rewind;
pub(crate) use rewind::apply_forked;
use rewind::apply_reasked;
use rewind::apply_rewind_loaded;
use rewind::apply_rewound;
mod completion;
use completion::current_token_range;
mod mouse;
pub(crate) use mouse::handle_mouse_with_connection;
mod scrollback;
mod shell_check;
use scrollback::apply_history_page;
use scrollback::request_history_page;
use scrollback::scroll;
mod keyboard;
mod legend;
pub(crate) use keyboard::cancel_prompt;
pub(crate) use keyboard::commit_prompt;
pub(crate) use keyboard::handle_key;
use keyboard::handle_terminal_event;
mod ask;
use ask::advance_ask;
use ask::dismiss_ask;
use ask::pick_ask_option;
use ask::recommended_highlight;
use ask::submit_ask;
mod model;
use model::apply_fusion_pick;
mod plan;
pub(crate) use plan::apply_plan_approval;
pub(crate) use plan::apply_plan_diff;
pub(crate) use plan::apply_plan_execution_loaded;
pub(crate) use plan::apply_plan_review;
pub(crate) use plan::apply_plan_revised;
pub(crate) use plan::request_plan_diff;
pub(crate) use plan::restore_parked_plan;
mod updates;
pub(crate) use updates::apply_ui_update;
pub(crate) use updates::apply_update;
pub(crate) use updates::apply_update_and_refresh;
pub(crate) mod swarm;
mod usage;
#[cfg(test)]
use usage::format_usage;
pub(crate) use usage::refresh_usage;
mod clipboard;
mod commands;
pub(crate) use commands::execute_command;
pub(crate) use clipboard::write_osc52;
mod modal_key;
pub(crate) use modal_key::handle_modal_key;
mod worktrees;

/// 主循环。
///
/// 绘制节流：帧预算 16ms（~60fps）。事件到达时若已过预算立即绘制，否则
/// 等到预算点——同一预算窗口内的所有事件合并为一帧。
async fn event_loop(
    guard: &mut TerminalGuard,
    app: &mut App,
    input: &mut InputThread,
    event_rx: &mut UnboundedReceiver<AppEvent>,
    connection: &mut EmbeddedConnection,
) -> anyhow::Result<()> {
    const FRAME_BUDGET: std::time::Duration = std::time::Duration::from_millis(16);
    const ACTIVITY_TICK: std::time::Duration = std::time::Duration::from_millis(120);
    // 全量重绘逃生门：终端声称支持 2026 但实际撕裂时，用 `MOC_FULL_REPAINT=1`
    // 强制每帧清屏重画（代价是整屏写入与位图重传，仅作排障手段）。
    let full_repaint =
        std::env::var("MOC_FULL_REPAINT").is_ok_and(|value| !value.is_empty() && value != "0");
    let mut view = render::ScrollbackView::background();
    let mut next_frame = tokio::time::Instant::now();
    let mut next_activity_tick = tokio::time::Instant::now() + ACTIVITY_TICK;
    let mut next_marquee_tick = tokio::time::Instant::now() + render::todo_hud::MARQUEE_TICK;
    let mut dirty = true;
    let mut memory = moc_shared::memory::IdleReclaim::new(std::time::Instant::now());
    let mut worktree_check = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    let mut previous_session = None;
    let mut was_running = false;
    let mut shell_checks = shell_check::Checks::default();
    loop {
        crate::personal::sync(app);
        crate::btw::flush_cancel(app, connection);
        if app.should_quit {
            return Ok(());
        }
        // 覆盖异步结果关闭其他窗口的路径，下一次绘制和输入前接上待答请求。
        dirty |= app.show_next_pending_modal();
        dirty |= shell_checks.tick(app, connection);
        let now = tokio::time::Instant::now();
        let current = app.session.as_ref().map(|s| s.id.as_str());
        if previous_session.as_deref() != current || (was_running && !app.prompt_running) {
            previous_session = current.map(str::to_owned);
            worktree_check = now + std::time::Duration::from_millis(500);
        }
        was_running = app.prompt_running;
        if dirty && now >= next_frame {
            // sixel / iTerm2 的旧图只能靠覆盖像素擦除：先清屏并重置 back buffer，
            // 再让 ratatui 完整重画一帧；剩余图表由 emit 整批重放。
            if app.image_repaint || full_repaint {
                app.image_repaint = false;
                app.image_resume = true;
                guard.reset_screen()?;
                // 整屏清空把终端里的图像数据一并作废：下一次放置必须重新传输，
                // 否则贴上去的是一张终端已经没有的图。
                app.images.forget_all_transmissions();
            }
            let draw_result = guard.draw(|frame| render::draw(frame, app, &mut view));
            next_frame = tokio::time::Instant::now() + FRAME_BUDGET;
            dirty = view.has_deferred_render();
            let frame = draw_result?;
            render::modal::emit_plan_recommendation(app, frame.buffer, &mut std::io::stdout())?;
            // 位图只能画在帧之后：先让 ratatui 把文本与底色写完，再按格坐标贴图
            crate::render::graphics::emit(app, &mut std::io::stdout())?;
            guard.set_title(&render::terminal_title(app));
            memory.activity(std::time::Instant::now());
            // emit 在帧后才发现“上一张图消失了”：立刻再排一帧清屏。
            if app.image_repaint {
                dirty = true;
            }
            if app.history_load_requested {
                request_history_page(app, connection);
            }
        }
        // 空闲（无 dirty）时完全 park 在事件上；dirty 但未到预算点才等待
        let need_frame_wait = dirty && tokio::time::Instant::now() < next_frame;
        let activity_tick_enabled = app.prompt_running
            || (matches!(app.modal, Some(Modal::Swarm)) && (app.swarm.playing || app.swarm.live()))
            || app.compaction_progress.is_some()
            || app.retry_wait.is_some()
            || app.has_rendering_charts()
            || app.has_active_mcp_handshake()
            || matches!(app.modal, Some(Modal::Monitor));
        // 通知、告警与选区复制反馈到期时重绘；选区操作提示本身不计时。
        let notice_deadline = app.notice_deadline().map(tokio::time::Instant::from_std);
        let warning_deadline = app.warning_deadline().map(tokio::time::Instant::from_std);
        let selection_copy_deadline = app
            .selection_copy_deadline()
            .map(tokio::time::Instant::from_std);
        let marquee_tick_enabled = app.todo_hud.marquee_active;
        let memory_deadline = if !dirty && !activity_tick_enabled && !marquee_tick_enabled {
            memory.deadline().map(tokio::time::Instant::from_std)
        } else {
            None
        };
        tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(worktree_check) => {
                        worktree_check=tokio::time::Instant::now()+std::time::Duration::from_secs(300);
                        worktrees::check(app,connection);
                    }
                    _ = tokio::time::sleep_until(memory_deadline.unwrap_or_else(tokio::time::Instant::now)), if memory_deadline.is_some() => {
                        memory.reclaim(std::time::Instant::now());
                    }
                    _ = tokio::time::sleep_until(next_frame), if need_frame_wait => {}
                    _ = tokio::time::sleep_until(notice_deadline.unwrap_or_else(tokio::time::Instant::now)), if notice_deadline.is_some() => dirty = true,
                    _ = tokio::time::sleep_until(warning_deadline.unwrap_or_else(tokio::time::Instant::now)), if warning_deadline.is_some() => dirty = true,
                    _ = tokio::time::sleep_until(selection_copy_deadline.unwrap_or_else(tokio::time::Instant::now)), if selection_copy_deadline.is_some() => {
                        app.selection_copied_at = None;
                        dirty = true;
                    }
                    _ = tokio::time::sleep_until(next_marquee_tick), if marquee_tick_enabled => {
                        next_marquee_tick = tokio::time::Instant::now() + render::todo_hud::MARQUEE_TICK;
                        dirty = true;
                    }
                    _ = tokio::time::sleep_until(next_activity_tick), if activity_tick_enabled => {
                        next_activity_tick = tokio::time::Instant::now() + ACTIVITY_TICK;
                        if matches!(app.modal, Some(Modal::Swarm)) && app.swarm.tick() { dirty = true; }
                        if app.prompt_running
                            || app.has_rendering_charts()
                            || app.has_active_mcp_handshake()
                            || matches!(app.modal, Some(Modal::Monitor))
                        {
                            dirty = true;
                        }
                        if app.tick_compaction() {
                            dirty = true;
                        }
                        if app.tick_retry_wait() {
                            dirty = true;
                        }
                    }
                    input_event = input.recv() => {
                        dirty = true;
                        match input_event {
                            Some(InputEvent::Terminal(event)) => handle_terminal_event(app, connection, event),
                            None => return Ok(()),
                        }
                    }
                    update = connection.updates.recv() => {
                        dirty = true;
                        if let Some(params) = update {
                            apply_ui_update(app, connection, params);
                            for _ in 0..64 {
                                let Some(next) = connection.updates.try_recv().ok() else { break };
                                apply_ui_update(app, connection, next);
                            }
                        }
                    }
                    app_event = event_rx.recv() => {
                        dirty = true;
                        match app_event {
                            Some(AppEvent::BtwReturned { session_id, request_id, result }) => {
                                app.btw.finish(&session_id, request_id, result);
                            }
                            Some(AppEvent::SessionClosed { session_id }) => {
                                apply_session_closed(app, &session_id);
                            }
                            Some(AppEvent::ShellChecked { generation, report, refresh }) => {
                                if shell_checks.accept(app, generation, report) && refresh {
                                    app.push_note(crate::doctor::report(app, &connection.host.probe_browser()), crate::transcript::NoteTone::Info);
                                    commands::refresh_permissions(app, connection, false);
                                }
                            }
                            Some(event @ (AppEvent::SettingsResponse {..} | AppEvent::BrowserTested {..} | AppEvent::ConfigurationLoaded(_)
                                | AppEvent::PromptReturned {..} | AppEvent::SteerReturned {..}
                                | AppEvent::Queue(_)
                                | AppEvent::UnsteerReturned { .. }
                                | AppEvent::PlanApproval(_) | AppEvent::PlanExecutionLoaded { .. }
                                | AppEvent::PlanRevised(_) | AppEvent::PlanDiff(_) | AppEvent::PlanAudits(..)
        | AppEvent::PlanContract(..)
                                | AppEvent::ModelSwitchConfirm { .. }
                                | AppEvent::SessionControlSettled { .. })) => {
                                if matches!(&event, AppEvent::SettingsResponse { job: crate::settings::Job::Save, result: Ok(_), .. }) {
                                    shell_checks.invalidate();
                                }
                                if matches!(&event, AppEvent::ConfigurationLoaded(_) | AppEvent::SettingsResponse { .. })
                                    && let Some(Modal::ContextContent { state }) = app.modal.as_mut() {
                                    state.stale = true;
                                }
                                crate::interaction::handle_event(app, connection, event);
                                commands::refresh_permissions(app, connection, false);
                            }
                            Some(AppEvent::PlanReview(result)) => {
                                apply_plan_review(app, connection, result)
                            }
                            Some(AppEvent::RewindLoaded(result)) => apply_rewind_loaded(app, result),
                            Some(AppEvent::Rewound {
                                selected,
                                is_redo,
                                result,
                            }) => {
                                apply_rewound(app, connection, selected, is_redo, *result);
                            }
                            Some(AppEvent::Forked {
                                from_rewind_modal,
                                result,
                            }) => {
                                apply_forked(app, connection, from_rewind_modal, *result);
                            }
                            Some(AppEvent::Reasked { result }) => {
                                apply_reasked(app, connection, *result);
                            }
                            Some(AppEvent::HistoryPageLoaded { prepend, result }) => {
                                apply_history_page(app, prepend, result);
                            }
                            Some(AppEvent::ClipboardPaste(payload)) => match payload {
                                Some(ClipboardPayload::Image { media_type, data }) => {
                                    app.prompt.insert_image(media_type, data);
                                    app.set_notice(t!("tui.event.image_attached").into_owned());
                                }
                                Some(ClipboardPayload::Text(text)) => {
                                    crate::refs::sync_prompt_atomic(app);
                                    app.prompt.insert_text(&text);
                                    app.prompt_changed();
                                    crate::refs::request_inspection(app, connection);
                                }
                                None => {
                                    app.set_notice(t!("tui.event.clipboard_empty").into_owned());
                                }
                            },
                            Some(event @ (AppEvent::Permission { .. } | AppEvent::Ask { .. })) => {
                                apply_request_modal(app, event);
                            }
                            Some(AppEvent::Plugins(plugins)) => {
                                app.commands.set_plugins(&plugins);
                                app.plugins = plugins;
                            }
                            Some(AppEvent::McpStatus(snapshot)) => {
                                app.apply_mcp_status(snapshot);
                            }
                            Some(AppEvent::McpReport { text, error }) => {
                                app.push_note(text, NoteTone::from_error(error));
                            }
                            Some(AppEvent::PluginOutput { name, text, error }) => {
                                let text = if text.trim().is_empty() {
                                    t!("tui.event.plugin_no_output_fmt", name = name.as_str()).into_owned()
                                } else {
                                    text
                                };
                                app.push_note(text, NoteTone::from_error(error));
                            }
                            Some(AppEvent::Personal(tx,v)) => crate::personal::receive(app,connection,tx,v),
                            Some(AppEvent::CommandNote { session_id, result }) => {
                                if app.session.as_ref().is_some_and(|session| session.id == session_id) {
                                    match result {
                                        Ok(text) => app.push_note(text, NoteTone::Info),
                                        Err(error) => app.push_note(error.to_string(), NoteTone::Error),
                                    }
                                }
                            }
                            Some(AppEvent::Usage {
                                request,
                                result,
                                show,
                            }) => {
                                // 表格按当前转写区宽度排版，免得 80 列终端里被折行拆散。
                                let width = usize::from(app.scrollback_area.width);
                                let note = show.then(|| {
                                    let mut note = usage::format_usage_with_models(&result, &app.models, width);
                                    if let Some(swarm) = &result.swarm {
                                        note.push_str("\n\n");
                                        note.push_str(&usage::swarm_lines(swarm, &app.models, width.saturating_sub(3)).join("\n"));
                                    }
                                    note
                                });
                                app.apply_session_usage(request, result);
                                if let Some(note) = note {
                                    app.push_note(note, NoteTone::Info);
                                }
                            }
                            Some(AppEvent::PricingUpdated(_)) => {
                                crate::interaction::reload_configuration(app, connection);
                                usage::refresh_usage(app, connection, false);
                            }
                            Some(AppEvent::PricingReport { text, error }) => {
                                app.push_note(
                                    text,
                                    if error { NoteTone::Error } else { NoteTone::Info },
                                );
                            }
                            Some(AppEvent::Tools { request, result }) => {
                                if let Some(Modal::Tools { request: current, tools, error, .. }) = app.modal.as_mut()
                                    && *current == request
                                {
                                    match result {
                                        Ok(result) => *tools = Some(result),
                                        Err(failure) => *error = Some(failure.to_string()),
                                    }
                                }
                            }
                            Some(AppEvent::ContextUsage(usage)) => {
                                app.context_reading = false;
                                if usage.is_some() { app.context_usage = usage; }
                                if std::mem::take(&mut app.context_reread) { refresh_context(app, connection); }
                            }
                            Some(AppEvent::ContextContent { request, session_id, result }) => {
                                if !matches!(&app.modal, Some(Modal::ContextContent{state}) if state.request==request) {
                                    if let Ok(content)=result {
                                        let client=connection.client.clone();
                                        moc_shared::task::spawn(async move {let _=client.call::<moc_protocol::methods::SessionContextClose>(moc_protocol::methods::SessionContextCloseParams{session_id,view_id:content.view_id}).await;});
                                    }
                                } else {apply_context_content(app, request, result);}
                            }
                            Some(AppEvent::ContextCopied { request, result }) => {
                                if matches!(&app.modal, Some(Modal::ContextContent { state }) if state.request == request) {
                                    match result {
                                        Ok(text) => {
                                            write_osc52(&text);
                                            moc_shared::task::spawn(async move { let _ = crate::clipboard::copy_text_to_clipboard(&text).await; });
                                            app.set_notice(t!("tui.event.copied_full").into_owned());
                                        }
                                        Err(error) => app.set_notice(
                                            t!("tui.event.copy_failed_fmt", err = error.to_string())
                                                .into_owned(),
                                        ),
                                    }
                                }
                            }
                            Some(AppEvent::ContextRead { request, view_id, node_id, result }) => {
                                if let Some(Modal::ContextContent { state })=app.modal.as_mut()
                                    && state.request==request && state.content.as_ref().is_some_and(|c|c.view_id==view_id) {
                                    state.pending.remove(&node_id);
                                    match result { Ok(page)=>state.apply_page(page), Err(error)=>{state.node_errors.insert(node_id,error.to_string());state.layout=None;} }
                                }
                            }
                            Some(AppEvent::Sessions(sessions)) => {
                                app.set_modal(Some(Modal::Sessions {
                                    sessions,
                                    cwd: app.startup_cwd.clone(),
                                    scope: SessionScope::default(),
                                    picker: crate::modal::PickerState::default(),
                                }));
                            }
                            Some(AppEvent::WorktreeOverview(list)) => worktrees::overview(app,*list),
                            Some(AppEvent::SwarmCleanup { session_id, action, result }) => {
                                worktrees::sweep_result(app, connection, &session_id, action, result);
                            }
                            Some(AppEvent::WorktreesLoaded { all_repos, result }) => {
                                if let Some(Modal::Worktrees { state }) = app.modal.as_mut()
                                    && state.all_repos == all_repos
                                {
                                    state.loading = false;
                                    match result {
                                        Ok(list) => state.apply_list(list),
                                        Err(error) => {
                                            state.error = Some(error.to_string());
                                        }
                                    }
                                }
                            }
                            Some(AppEvent::WorktreeSessionUpdated { session, notice }) => {
                                worktrees::check(app,connection);
                                let cwd = session.cwd.clone();
                                if app.session.as_ref().is_some_and(|s| s.id == session.id) {
                                    app.session = Some(session);
                                    refresh_git_branch(app, &cwd);
                                }
                                app.set_notice(notice);
                                if let Some(Modal::Worktrees { state }) = app.modal.as_mut() {
                                    state.loading = true;
                                    let target_cwd = state.cwd.clone();
                                    let all_repos = state.all_repos;
                                    worktrees::refresh_modal(app, connection, target_cwd, all_repos);
                                }
                            }
                            Some(AppEvent::WorktreeRolledBack { deleted_session_id }) => {
                                app.attached_sessions.remove(&deleted_session_id);
                                app.set_notice(t!("tui.worktree.removed_notice"));
                                if app
                                    .session
                                    .as_ref()
                                    .is_some_and(|s| s.id == deleted_session_id)
                                {
                                    let base_cwd = worktrees::current_repo_cwd(app);
                                    let client = connection.client.clone();
                                    let events = app.events.clone();
                                    let yolo = app.preferences.yolo;
                                    let engine = app.startup_engine;
                                    moc_shared::task::spawn(async move {
                                        if let Ok(info) = crate::protocol::new_session(
                                            &client,
                                            yolo,
                                            moc_protocol::SessionNewParams {
                                                cwd: Some(base_cwd),
                                                model: None,
                                                title: None,
                                                engine,
                                                plan_active: false,
                                                grill: moc_protocol::GrillIntensity::Off,
                                                fast_mode: false,
                                                ..Default::default()
                                            },
                                        )
                                        .await
                                        {
                                            let _ =
                                                attach_and_notify(&client, &events, &info.id, false).await;
                                            let _ = events.send(AppEvent::Loaded(
                                                info,
                                                0,
                                                Vec::new(),
                                                false,
                                                None,
                                                Vec::new(),
                                                false,
                                                None,
                                            ));
                                        }
                                    });
                                }
                            }
                            Some(AppEvent::WorktreeGcCompleted(result)) => {
                                match result {
                                    Ok(gc) => {
                                        if gc.dry_run {
                                            app.set_notice(t!("tui.worktree.preview_fmt",cleaned=gc.removed_ids.len(),freed=crate::modal::format_worktree_bytes(gc.freed_bytes)).into_owned());
                                        } else if gc.removed_ids.is_empty() {
                                            app.set_notice(t!("tui.worktree.gc_none"));
                                        } else {
                                            let freed =
                                                crate::modal::format_worktree_bytes(gc.freed_bytes);
                                            app.set_notice(
                                                t!(
                                                    "tui.worktree.gc_done_fmt",
                                                    cleaned = gc.removed_ids.len(),
                                                    freed = freed
                                                )
                                                .into_owned(),
                                            );
                                        }
                                    }
                                    Err(error) => app.set_error_notice(
                                        t!("tui.worktree.action_failed_fmt", err = error.to_string())
                                            .into_owned(),
                                    ),
                                }
                                worktrees::check(app,connection);
                                if let Some(Modal::Worktrees { state }) = app.modal.as_mut() {
                                    state.loading = true;
                                    let target_cwd = state.cwd.clone();
                                    let all_repos = state.all_repos;
                                    worktrees::refresh_modal(app, connection, target_cwd, all_repos);
                                }
                            }
                            Some(AppEvent::WorktreeRemoved(result)) => {
                                match result {
                                    Ok(outcome) if !outcome.removed_dir => app.set_notice(t!("tui.worktree.policy_saved")),
                                    Ok(_) => app.set_notice(t!("tui.worktree.removed_notice")),
                                    Err(error) => app.set_error_notice(
                                        t!("tui.worktree.action_failed_fmt", err = error.to_string())
                                            .into_owned(),
                                    ),
                                }
                                worktrees::check(app,connection);
                                if let Some(Modal::Worktrees { state }) = app.modal.as_mut() {
                                    state.loading = true;
                                    let target_cwd = state.cwd.clone();
                                    let all_repos = state.all_repos;
                                    worktrees::refresh_modal(app, connection, target_cwd, all_repos);
                                }
                            }
                            Some(AppEvent::SubagentsLoaded(result)) => match result {
                                Ok(agents) => {
                                    let selected = app.subagent_selected.clone();
                                    app.subagents = agents
                                        .into_iter()
                                        .map(|info| {
                                            let id = info.id.clone();
                                            (id, crate::subagent::SubagentView::new(info))
                                        })
                                        .collect();
                                    if let Some(selected) = selected
                                        && !app.subagents.contains_key(&selected)
                                    {
                                        app.subagent_selected = None;
                                    }
                                    app.subagent_generation = app.subagent_generation.wrapping_add(1);
                                    app.sync_subagent_sidebar();
                                }
                                Err(error) => app.set_error_notice(
                                    t!("tui.event.subagent_list_failed_fmt", err = error.to_string())
                                        .into_owned(),
                                ),
                            },
                            Some(AppEvent::FocusLoaded { returning, result }) => {
                                apply_focus_loaded(app, connection, returning, result);
                            }
                            Some(AppEvent::SubagentOperation(result)) => match result {
                                Ok(notice) => app.set_notice(notice.message),
                                Err(error) => app.set_error_notice(
                                    t!("tui.event.subagent_op_failed_fmt", err = error.to_string())
                                        .into_owned(),
                                ),
                            },
                            Some(AppEvent::ImagePrepared { key, result }) => {
                                app.images.complete(key.clone(), result);
                                // 只让真正含这张图的块失效：全局 view_gen 会让最近 64 块
                                // 全部重新解析 markdown，一张图一张图地叠加就是明显卡顿。
                                if !app.touch_blocks_with_image(&key) {
                                    // markdown 图片的键在渲染期才算出来，无法反查，只能全局失效
                                    app.view_gen = app.view_gen.wrapping_add(1);
                                }
                            }
                            // 编码完成不改变布局（占位行已经按版式留好了），
                            // 下一次 emit 就能取到载荷；事件本身已经把 dirty 置上了。
                            Some(AppEvent::ImageEncoded { .. } | AppEvent::LayoutReady) => {}
                            Some(AppEvent::ChartEncoded {
                                table,
                                image_id,
                                px,
                                payload,
                            }) => {
                                app.complete_chart_encode(table, image_id, px, payload);
                            }
                            Some(AppEvent::PickerError(error)) => {
                                let shown = app
                                    .modal
                                    .as_mut()
                                    .is_some_and(|modal| modal.set_error(&error));
                                if !shown {
                                    app.set_error_notice(error);
                                }
                            }
                            Some(AppEvent::ResourceCompletion {
                                session_id,
                                revision,
                                prefix,
                                result,
                            }) => {
                                let current_session = app.session.as_ref().map(|session| session.id.as_str());
                                let current_prefix = app.completion_prefix.as_deref();
                                if current_session == Some(session_id.as_str())
                                    && app.prompt_revision == revision
                                    && current_prefix == Some(prefix.as_str())
                                {
                                    match result {
                                        Ok(candidates) => {
                                            app.completion = crate::widgets::completion::CompletionState::from_resources(
                                                candidates,
                                                current_token_range(&app.prompt),
                                            );
                                        }
                                        Err(_) => {
                                            app.completion =
                                crate::widgets::completion::CompletionState::derive(app);
                                        }
                                    }
                                }
                            }
                            Some(AppEvent::RefInspection {
                                session_id,
                                tokens,
                                infos,
                            }) => {
                                app.refs.store(&session_id, tokens, infos);
                                crate::refs::sync_prompt_atomic(app);
                            }
                            Some(AppEvent::Notice(message)) => app.set_notice(message),
                            Some(AppEvent::PlanModeFailed { session_id, message }) => {
                                if app.session.as_ref().is_some_and(|session| session.id == session_id) {
                                    app.entering_plan = None;
                                    app.set_notice(message);
                                }
                            }
                            Some(AppEvent::ChooseInitialPermission { generation, params, options }) => {
                                if app.session.is_none() && app.permission_generation == generation {
                                    app.choose_initial_permission(params, options);
                                }
                            }
                            Some(AppEvent::PermissionFailed { generation, session, error }) => {
                                if generation == app.permission_generation && session.as_ref() == app.session.as_ref().map(|s| &s.id) {
                                    app.permission_options = None;
                                    app.set_error_notice(error);
                                    commands::refresh_permissions(app, connection, true);
                                }
                            }
                            Some(AppEvent::PermissionOptions { generation, session, open, result }) => {
                                if app.permission_generation == generation && session.as_ref() == app.session.as_ref().map(|s| &s.id) {
                                    match result {
                                        Ok(options) => {
                                            let show_workspace = open && options.current.is_unsandboxed() && !options.available(moc_protocol::SessionPermission::Workspace) && !options.available(moc_protocol::SessionPermission::WorkspaceOnly);
                                            app.notice_unavailable_permission(&options, if show_workspace { moc_protocol::SessionPermission::Workspace } else { options.current });
                                            app.install_permission_options(options);
                                            if open { app.open_permission_menu(); }
                                        }
                                        Err(error) => {
                                            app.permission_options = None;
                                            app.permission_menu = None;
                                            app.set_error_notice(error);
                                        }
                                    }
                                }
                            }
                            Some(AppEvent::RememberYolo(enabled)) => {
                                if app.preferences.yolo != enabled {
                                    app.preferences.yolo = enabled;
                                    if let Some(store) = &mut app.tui_store
                                        && let Err(error) = store.save(&app.preferences)
                                    {
                                        app.set_notice(t!("tui.cmd.yolo_save_failed", err = error.to_string()));
                                    }
                                }
                            }
                            Some(AppEvent::Swarm(reply)) => swarm::apply(app, connection, *reply),
                            Some(AppEvent::Boost(reply)) => boost::apply(app, connection, *reply),
                            Some(AppEvent::Turbo(reply)) => turbo::apply(app, connection, *reply),
                            Some(AppEvent::SkillsProgress(update)) => app.update_skills_compaction(&update),
                            Some(AppEvent::SessionAttached {
                                session_id,
                                subscription_id,
                                main_operation_id, queue,
                                pending_interactions,
                                recoverable,
                                swarm,
                                boost,
                                turbo,
                                last_outcome,
                                grill_decisions,
                                last_review,
                                fusion_pending,
                            }) => {
                                crate::queue::attached(app, connection, &session_id, queue, main_operation_id);
                                boost::update(app, &session_id, boost);
                                turbo::update(app,&session_id,turbo);
                                if let Some(old_sub) = app
                                    .attached_sessions
                                    .insert(session_id.clone(), subscription_id.clone())
                                    && old_sub != subscription_id
                                {
                                    let client = connection.client.clone();
                                    let sid = session_id.clone();
                                    moc_shared::task::spawn(async move {
                                        let _ = client
                                            .call::<moc_protocol::SessionDetach>(
                                                moc_protocol::SessionDetachParams {
                                                    session_id: sid,
                                                    subscription_id: old_sub,
                                                },
                                            )
                                            .await;
                                    });
                                }
                                if let Some(review) = last_review {
                                    if app.session.as_ref().is_some_and(|s| s.id == session_id) {
                                        updates::restore_review(app, *review);
                                    } else {
                                        app.attached_reviews.insert(session_id.clone(), review);
                                    }
                                } else {
                                    app.attached_reviews.remove(&session_id);
                                }
                                if let Some(outcome) = last_outcome {
                                    app.attached_last_outcome
                                        .insert(session_id.clone(), outcome.clone());
                                    if app.session.as_ref().is_some_and(|s| s.id == session_id) {
                                        updates::apply_failed_outcome_note(app, &outcome);
                                    }
                                } else {
                                    app.attached_last_outcome.remove(&session_id);
                                }
                                if app.session.as_ref().is_some_and(|s| s.id == session_id) {
                                    app.grill_decisions = grill_decisions;
                                    app.fusion_pending = fusion_pending;
                                } else {
                                    if !grill_decisions.is_empty() {
                                        app.attached_grill_decisions
                                            .insert(session_id.clone(), grill_decisions);
                                    } else {
                                        app.attached_grill_decisions.remove(&session_id);
                                    }
                                    app.attached_fusion_pending
                                        .insert(session_id.clone(), fusion_pending);
                                }
                                swarm::attached(app, connection, &session_id, swarm);
                                for interaction in pending_interactions {
                                    updates::enqueue_interaction(app, connection, interaction);
                                }
                                if let Some(summary) = recoverable
                                    && !app.read_only
                                    && app.focused.is_none()
                                {
                                    let mut parts: Vec<String> = Vec::new();
                                    if summary.prompt_suspended {
                                        parts.push(t!("tui.event.recoverable_turn").into_owned());
                                    }
                                    if summary.suspended_agents > 0 {
                                        parts.push(
                                            t!(
                                                "tui.event.recoverable_agents_fmt",
                                                n = summary.suspended_agents
                                            )
                                            .into_owned(),
                                        );
                                    }
                                    if summary.active_goal {
                                        parts.push(t!("tui.event.recoverable_goal").into_owned());
                                    }
                                    if summary.swarm_paused {
                                        parts.push(t!("tui.event.recoverable_swarm").into_owned());
                                    }
                                    if !parts.is_empty() {
                                        app.set_notice(
                                            t!("tui.event.recoverable_hint_fmt", items = parts.join(" · "))
                                                .into_owned(),
                                        );
                                    }
                                }
                            }
                            Some(AppEvent::SkillsCompacted(result)) => {
                                let succeeded = result.is_ok();
                                app.finish_skills_compaction(result);
                                if succeeded { refresh_context(app, connection); }
                            }
                            Some(AppEvent::GoalResult { goal, text }) => {
                                app.goal = goal;
                                app.push_note(text, NoteTone::Info);
                            }
                            Some(AppEvent::OpenJobsModal(jobs)) => {
                                app.set_modal(Some(Modal::Jobs {
                                    jobs,
                                    selected: 0,
                                    pending_kill: None,
                                    offset: 0,
                                    scroll: crate::modal::ModelScroll::default(),
                                    pointer: None,
                                }));
                            }
                            Some(event @ AppEvent::Loaded(..)) => {
                                apply_loaded(app, connection, event);
                                commands::refresh_permissions(app, connection, false);
                            }
                            Some(AppEvent::GitBranch(branch)) => {
                                app.git_branch = Some(branch);
                            }
                            None => return Ok(()),
                        }
                    }
                }
    }
}

/// 应用会话加载回执；先关闭当前窗口，再清理离开会话的待答请求。
fn apply_loaded(app: &mut App, connection: &EmbeddedConnection, event: AppEvent) {
    let AppEvent::Loaded(
        info,
        user_image_count,
        blocks,
        has_more,
        before_entry_id,
        todos,
        read_only,
        goal,
    ) = event
    else {
        unreachable!("仅处理会话加载回执");
    };
    app.set_modal(None);
    let cwd = info.cwd.clone();
    let id = info.id.clone();
    let lock_holder = info.lock.clone();
    app.switch_session(info, blocks);
    app.prompt.image_base = user_image_count;
    if let Some(review) = app.attached_reviews.remove(&id) {
        updates::restore_review(app, *review);
    }
    if let Some(outcome) = app.attached_last_outcome.remove(&id) {
        updates::apply_failed_outcome_note(app, &outcome);
    }
    if let Some(decisions) = app.attached_grill_decisions.remove(&id) {
        app.grill_decisions = decisions;
    }
    if let Some(pending) = app.attached_fusion_pending.remove(&id) {
        app.fusion_pending = pending;
    }
    boost::hint(app);
    bootstrap::detach_unused_subscriptions(app, connection);
    app.goal = goal;
    app.read_only = read_only;
    swarm::loaded(app, connection, &id);
    if read_only {
        let holder = lock_holder
            .map(|lock| format!("{} (pid {})", lock.frontend, lock.pid))
            .unwrap_or_else(|| t!("tui.event.other_process").into_owned());
        app.set_notice(t!("tui.event.locked_readonly_fmt", holder = holder).into_owned());
    }
    // 恢复会话的 todo 快照：HUD 立刻可见，不必等下一次 TodoChanged。
    app.todos = todos;
    app.set_history_cursor(has_more, before_entry_id);
    refresh_git_branch(app, &cwd);
    refresh_context(app, connection);
    refresh_usage(app, connection, false);
    refresh_plugins(app, connection, false, false);
    refresh_mcp(app, connection, false);
    load_subagents_for_parent(app, &connection.client, Some(id));
    if let Some(text) = app.startup_pending.take() {
        app.prompt.insert_str_raw(&text);
        crate::queue::submit(app, connection, false);
    }
    // 切会话后清场旧缓存并补查草稿里的引用 token。
    crate::refs::request_inspection(app, connection);
}

/// 两类反向请求共用队列，按事件到达顺序保留答复权。
fn apply_request_modal(app: &mut App, event: AppEvent) {
    let modal = match event {
        AppEvent::Permission { params, reply } => {
            if !app.terminal_focused && app.preferences.notify_waiting {
                crate::config::notify(t!("tui.event.notify_permission").as_ref());
            }
            let scope_indices = vec![0; params.options.len()];
            Modal::Permission {
                params,
                selected: 0,
                scope_indices,
                scroll_offset: 0,
                reply: Some(reply),
            }
        }
        AppEvent::Ask { params, reply } => {
            if !app.terminal_focused && app.preferences.notify_waiting {
                crate::config::notify(t!("tui.event.notify_ask").as_ref());
            }
            let per_question = params.questions.len();
            // 高亮默认落在推荐项上；勾选集从空开始，答案由用户亲自选择。
            let highlight = params.questions.iter().map(recommended_highlight).collect();
            Modal::Ask {
                params,
                highlight,
                selected: vec![Vec::new(); per_question],
                custom: vec![crate::modal::CustomAnswer::default(); per_question],
                question: 0,
                preview_scroll: 0,
                question_scroll: 0,
                parked: false,
                reply: Some(reply),
            }
        }
        _ => unreachable!("只有授权与提问进入待答队列"),
    };
    app.enqueue_request_modal(modal);
}

fn apply_session_closed(app: &mut App, session_id: &str) {
    app.attached_sessions.remove(session_id);
    app.cancel_session_modals(session_id);
    app.btw.clear(session_id);
    if app
        .session
        .as_ref()
        .is_some_and(|session| session.id == session_id)
    {
        app.btw.expanded = false;
        if app.focus == Focus::Btw {
            app.focus = Focus::Prompt;
        }
        app.set_notice(t!("tui.event.session_unloaded").into_owned());
    }
}

/// 提问预览每次翻页滚动的行数；渲染层会夹到实际内容高度。
const ASK_PREVIEW_SCROLL_STEP: usize = 8;
/// 帮助页 PgUp/PgDn 每次滚动的行数；渲染层会夹到实际内容高度。
const HELP_PAGE: usize = 8;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod goal_command_tests;
