use super::*;
use crate::app::CtrlCPending;
use crate::event::agents::focus_agent;
use crate::event::clipboard::selection_text;
use crate::event::commands::execute_command;
use crate::event::completion::handle_completion_key;
use crate::event::context::handle_context_content_mouse;
use crate::event::keyboard::commit_prompt;
use crate::event::keyboard::handle_key;
use crate::event::modal_key::handle_modal_key;
use crate::event::mouse::handle_mouse_with_connection;
use crate::event::mouse::handle_todo_hud_mouse;
use crate::event::plugins::plugin_notice_note;
use crate::event::scrollback::handle_mouse;
use crate::event::updates::apply_update;
use crate::event::updates::apply_update_and_refresh;
use crate::history_page::HistoryClient;
use crate::modal::ContextContentState;
use crate::render::wrap::str_width;
use crate::transcript::ToolCallStart;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use moc_protocol::ConfigGet;
use moc_protocol::ConfigGetParams;
use moc_protocol::SessionLoadPageParams;
use moc_protocol::SessionNew;
use moc_protocol::SessionNewParams;
use moc_protocol::SessionUpdate;
use moc_protocol::UpstreamField;
use moc_protocol::methods::UpstreamFieldMismatch;
use moc_protocol::methods::{AskOption, AskParams, AskQuestion, AskResult};
use tokio::sync::mpsc::unbounded_channel;

fn app() -> App {
    let (events, _receiver) = unbounded_channel::<AppEvent>();
    App::new(Theme::global(), events)
}

mod agents;
mod ask_keyboard;
mod ask_mouse;
mod behavior;
mod commands;
mod context;
mod input;
mod modal_queue;
mod model;
mod queue;
mod scrolling;
mod updates;

fn app_with_completion() -> App {
    let mut app = app();
    // /r 的候选里 /retry 需要会话；补一个会话保留双候选的回绕语义。
    app.session = Some(moc_protocol::SessionInfo {
        id: "ses_completion".into(),
        title: "补全".into(),
        model: "test/model".into(),
        permission: moc_protocol::SessionPermission::Full,
        engine: SessionEngine::Standard,
        autonomy: moc_protocol::SessionAutonomy::Default,
        plan_active: false,
        grill: Default::default(),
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
    app.prompt.insert_str_raw("/r");
    app.completion = crate::widgets::completion::CompletionState::derive(&app);
    app
}

async fn setup_test_app() -> (
    std::sync::Arc<crate::mock_host::MockTuiHost>,
    EmbeddedConnection,
    App,
) {
    let (core, connection, app, _root) = setup_test_app_keeping_root().await;
    (core, connection, app)
}

/// 同 [`setup_test_app`]，但把临时目录一并交出，供需要目录生命周期的用例使用。
async fn setup_test_app_keeping_root() -> (
    std::sync::Arc<crate::mock_host::MockTuiHost>,
    EmbeddedConnection,
    App,
    tempfile::TempDir,
) {
    moc_i18n::set_locale("zh");
    let root = tempfile::tempdir().unwrap();
    let core = crate::mock_host::MockTuiHost::new(root.path().to_owned());
    let (events, _receiver) = unbounded_channel();
    let connection = crate::protocol::connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    app.session = Some(session);
    (core, connection, app, root)
}

/// 画一帧整屏 UI，让鼠标命中几何与真实绘制同源。
fn draw_frame(
    app: &mut App,
    width: u16,
    height: u16,
) -> ratatui::Terminal<ratatui::backend::TestBackend> {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    let mut view = crate::render::ScrollbackView::new();
    terminal
        .draw(|frame| crate::render::draw(frame, app, &mut view))
        .unwrap();
    terminal
}

include!("../event_model_picker_tests.rs");

/// 左键单击事件。
fn left_click(column: u16, row: u16) -> crossterm::event::MouseEvent {
    mouse_event(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column,
        row,
    )
}

/// 指定类型与坐标的鼠标事件。
fn mouse_event(
    kind: crossterm::event::MouseEventKind,
    column: u16,
    row: u16,
) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// 单问 ask 模态：选项一个 + 自定义行（`z` 进入编辑态）。
fn ask_modal() -> Modal {
    ask_modal_with(vec![ask_question("q1")], None)
}

fn ask_question(id: &str) -> AskQuestion {
    AskQuestion {
        id: id.into(),
        question: "选哪个？".into(),
        header: None,
        multi: false,
        recommended: Vec::new(),
        options: vec![AskOption {
            label: "选项一".into(),
            tag: None,
            description: None,
            preview: None,
        }],
    }
}

fn multi_ask_question() -> AskQuestion {
    AskQuestion {
        id: "features".into(),
        question: "开启哪些特性？".into(),
        header: None,
        multi: true,
        recommended: vec![0, 2],
        options: vec![
            AskOption {
                label: "缓存".into(),
                tag: None,
                description: None,
                preview: None,
            },
            AskOption {
                label: "日志".into(),
                tag: None,
                description: None,
                preview: None,
            },
            AskOption {
                label: "监控".into(),
                tag: None,
                description: None,
                preview: None,
            },
        ],
    }
}

fn ask_modal_with(
    questions: Vec<AskQuestion>,
    reply: Option<tokio::sync::oneshot::Sender<Result<AskResult, moc_protocol::RpcError>>>,
) -> Modal {
    let count = questions.len();
    Modal::Ask {
        params: AskParams {
            session_id: "ses_test".into(),
            prompt_id: "prompt_test".into(),
            request_id: "ask_test".into(),
            questions,
        },
        question: 0,
        highlight: vec![0; count],
        selected: vec![Vec::new(); count],
        custom: vec![crate::modal::CustomAnswer::default(); count],
        preview_scroll: 0,
        question_scroll: 0,
        parked: false,
        reply,
    }
}

/// 当前问自定义输入的文本与光标。
fn ask_custom(app: &App) -> (String, usize) {
    match app.modal.as_ref() {
        Some(Modal::Ask {
            custom, question, ..
        }) => custom
            .get(*question)
            .map(|answer| (answer.text.clone(), answer.cursor))
            .unwrap_or_default(),
        _ => unreachable!("测试期间应保持 ask 模态"),
    }
}

/// 走一遍模态渲染路径（越界切分会在这里 panic）。
fn draw_ask(app: &mut App) {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("构造测试终端");
    terminal
        .draw(|frame| crate::render::modal::draw_modal(frame, app))
        .expect("绘制提问模态");
}

/// 造一个子代理视图：`session/new` 出来的会话 ID 就是代理 ID。
fn agent_view(session: &moc_protocol::methods::SessionInfo) -> crate::subagent::SubagentView {
    crate::subagent::SubagentView::new(moc_protocol::methods::AgentInfo {
        id: session.id.clone(),
        parent_id: session.parent_session_id.clone().unwrap_or_default(),
        title: session.title.clone(),
        model: session.model.clone(),
        cwd: session.cwd.clone(),
        preset: None,
        status: moc_protocol::methods::AgentStatus::Running,
        created_at_ms: session.created_at_ms,
        updated_at_ms: session.updated_at_ms,
        last_message: None,
        suspend_reason: None,
        auto_recovering: false,
        retry_at_ms: None,
    })
}

async fn load_page(
    connection: &EmbeddedConnection,
    session_id: &str,
) -> anyhow::Result<moc_protocol::methods::SessionLoadPageResult> {
    connection
        .client
        .history_page(SessionLoadPageParams {
            full_messages: true,
            chat_preview: false,
            plan_page: Some(Default::default()),
            session_id: session_id.to_owned(),
            before_entry_id: None,
            max_entries: 128,
            max_message_bytes: Some(64 * 1024),
            redo_page: Some(Default::default()),
        })
        .await
        .map_err(anyhow::Error::from)
}

/// 子代理会话在测试里的替身：`session/new` 起的空会话即可承载聚焦语义。
async fn new_child(
    connection: &EmbeddedConnection,
    title: &str,
) -> moc_protocol::methods::SessionInfo {
    connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: Some(title.to_owned()),
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .expect("创建子会话")
}
