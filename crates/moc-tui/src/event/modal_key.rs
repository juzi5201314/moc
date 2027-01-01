//! 模态键盘分派。

use super::model::request_session_model;
use super::model::set_fast_mode;
use super::plan::plan_modal_key;
use crate::app::App;
use crate::modal::Modal;
use crate::protocol::EmbeddedConnection;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
mod ask;
mod browse;
mod model;
mod permission;
mod rewind;
mod sessions;
mod worktrees;

#[derive(Default)]
struct Actions {
    close: bool,
    config_pick: Option<(Vec<String>, String, String)>,
    swarm_pick: Option<String>,
    model_uri_pick: Option<(std::ops::Range<usize>, String)>,
    compact_model_pick: Option<(std::ops::Range<usize>, String)>,
    session_apply: Option<(Option<String>, String)>,
    /// 计划审阅「新会话模型」芯片的选中结果：写回停放的审阅状态，不走会话通道。
    plan_model_pick: Option<String>,
    review_model_pick: Option<String>,
    fast_mode_apply: Option<bool>,
    subagent_focus: Option<String>,
    subagent_stop: Option<String>,
    cycle_grill: bool,
}

pub(super) fn handle_modal_key(
    app: &mut App,
    connection: &EmbeddedConnection,
    modifiers: KeyModifiers,
    code: KeyCode,
) {
    if matches!(app.modal, Some(Modal::Personal)) {
        crate::personal::key(app, code);
        return;
    }
    if let Some(Modal::Plan { state }) = app.modal.as_ref() {
        if state.submitting {
            return;
        }
        // 计划审阅有自己的编辑/选区语义，整体交给 `plan_modal_key`。
        plan_modal_key(app, connection, modifiers, code);
        return;
    }
    let mut actions = Actions::default();
    // 键盘接管：丢掉悬停坐标，不与选中高亮抢视觉（模型选择器在其分支内自处理）。
    match app.modal.as_mut() {
        Some(Modal::Sessions { picker, .. } | Modal::Subagents { picker, .. }) => {
            picker.pointer = None
        }
        Some(Modal::Jobs { pointer, .. }) => *pointer = None,
        Some(Modal::Worktrees { state }) => state.pointer = None,
        Some(Modal::Rewind { state }) => state.pointer = None,
        _ => {}
    }
    if app.modal.is_none() {
        return;
    }

    app.ctrl_c_pending = None;
    let proceed = match app.modal.as_ref() {
        Some(Modal::ShellWarning) => {
            match code {
                KeyCode::Esc => app.set_modal(None),
                KeyCode::Char('s') => {
                    app.set_modal(None);
                    crate::settings::open(app, connection);
                    if let Some(panel) = app.settings.as_mut() {
                        panel.tab = crate::settings::TABS
                            .iter()
                            .position(|tab| *tab == "tools")
                            .unwrap();
                    }
                }
                KeyCode::Char('v')
                    if app.shell_report.as_ref().is_some_and(|r| {
                        r.status == moc_protocol::ShellCheckStatus::IncompatibleMsys
                    }) =>
                {
                    app.set_modal(None);
                    app.push_note(
                        crate::doctor::shell_download(),
                        crate::transcript::NoteTone::Info,
                    );
                }
                _ => {}
            }
            return;
        }
        Some(Modal::Permission { .. }) => permission::handle(app, modifiers, code, &mut actions),
        Some(Modal::Swarm) => return super::swarm::key(app, connection, modifiers, code),
        Some(Modal::Ask { .. }) => ask::handle(app, modifiers, code, &mut actions),
        Some(Modal::Rewind { .. }) => {
            rewind::handle(app, connection, modifiers, code, &mut actions)
        }
        Some(Modal::Model { .. }) => model::handle(app, modifiers, code, &mut actions),
        Some(Modal::Sessions { .. }) | Some(Modal::SwitchModel { .. }) => {
            sessions::handle(app, connection, modifiers, code, &mut actions)
        }
        Some(Modal::Worktrees { .. }) => {
            worktrees::handle(app, connection, modifiers, code, &mut actions)
        }
        Some(Modal::Help { .. })
        | Some(Modal::Tools { .. })
        | Some(Modal::Monitor)
        | Some(Modal::Personal)
        | Some(Modal::ContextContent { .. })
        | Some(Modal::Jobs { .. })
        | Some(Modal::Subagents { .. }) => {
            browse::handle(app, connection, modifiers, code, &mut actions)
        }
        Some(Modal::Plan { .. }) | None => unreachable!("计划和空模态已提前处理"),
    };
    if !proceed {
        return;
    }
    let Actions {
        close,
        config_pick,
        swarm_pick,
        model_uri_pick,
        compact_model_pick,
        session_apply,
        plan_model_pick,
        review_model_pick,
        fast_mode_apply,
        subagent_focus,
        subagent_stop,
        cycle_grill,
    } = actions;
    if cycle_grill {
        super::commands::cycle_grill_live(app, connection);
    }
    if close
        && matches!(
            app.modal,
            Some(Modal::Model {
                target: crate::modal::ModelTarget::Swarm,
                ..
            })
        )
    {
        app.set_modal(Some(Modal::Swarm));
        super::swarm::picked(app, connection, swarm_pick);
        return;
    }
    if let Some((range, selector)) = model_uri_pick {
        let inserted = format!("model://{selector}");
        app.prompt.replace_range(range, &inserted, true);
        app.completion = None;
        app.prompt_changed();
    }
    if let Some((range, selector)) = compact_model_pick {
        app.prompt.replace_range(range, &selector, false);
        app.completion = None;
        app.prompt_changed();
    }
    if let Some((id, selector)) = session_apply {
        request_session_model(app, connection, id, selector);
    }
    // 新会话模型：写回停放的审阅状态，模态关闭后由 restore_parked_plan 还原。
    if let Some(selector) = plan_model_pick
        && let Some(state) = app.parked_plan.as_mut()
    {
        state.execution_model = Some(selector);
    }
    if let Some(selector) = review_model_pick
        && let Some(state) = app.parked_plan.as_mut()
    {
        state.review_model = (!selector.is_empty()).then_some(selector);
    }
    if let Some(enabled) = fast_mode_apply {
        set_fast_mode(app, connection, enabled);
    }

    if let Some((path, label, value)) = config_pick {
        app.set_modal(None);
        crate::settings::apply_model_role(app, connection, path, &label, value);
    }

    if let Some(agent_id) = subagent_stop {
        super::agents::stop_agent_operation(app, connection, agent_id);
    }
    if let Some(agent_id) = subagent_focus {
        super::agents::focus_agent(app, connection, agent_id);
        return;
    }

    if close {
        app.set_modal(None);
        app.show_next_pending_modal();
    }
}
