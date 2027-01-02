//! 仅供工作区集成测试（`moc-cli/tests/integration/`）驱动 TUI 内部状态机的受控入口。
//!
//! 非公开稳定 API，仅暴露迁移后的真实 Core 端到端集成测试所需的最小驱动函数与重导出。

use crossterm::event::{KeyCode, KeyModifiers, MouseEvent};
use moc_protocol::{
    ClientHandle, SessionAttachResult, SessionLoadResult, SessionUpdate,
    methods::{ContextContentResult, PlanInfo, SessionPlanReviseResult},
};
use serde_json::Value;

use crate::app::App;
use crate::event::TuiOptions;
use crate::protocol::{EmbeddedConnection, UiUpdate};

pub use crossterm;
pub use ratatui;

pub use crate::settings::{
    Control, EVIDENCE_ROLE, EditTarget, History, Job, PROVIDERS_TAB, PickAction, ProviderAction,
    Providers, RowKind, SettingsPanel, Snapshot, View, finish_save as settings_finish_save,
    get as settings_get, handle_key as settings_handle_key, paste as settings_paste,
    response as settings_response,
};

pub async fn bootstrap(client: &ClientHandle, app: &mut App, opts: &TuiOptions) {
    crate::event::bootstrap(client, app, opts).await;
}

pub async fn attach_session(
    client: &ClientHandle,
    session_id: &str,
    read_only: bool,
) -> Result<SessionAttachResult, moc_protocol::RpcCallError> {
    crate::event::attach_session(client, session_id, read_only).await
}

pub async fn load_display_session(
    client: &ClientHandle,
    session_id: String,
    read_only: bool,
) -> Result<SessionLoadResult, moc_protocol::RpcCallError> {
    crate::event::load_display_session(client, session_id, read_only).await
}

pub fn execute_command(app: &mut App, connection: &EmbeddedConnection, line: String) {
    crate::event::execute_command(app, connection, line);
}

pub fn handle_key(
    app: &mut App,
    connection: &EmbeddedConnection,
    modifiers: KeyModifiers,
    code: KeyCode,
) {
    crate::event::handle_key(app, connection, modifiers, code);
}

pub fn commit_prompt(app: &mut App, connection: &EmbeddedConnection) {
    crate::event::commit_prompt(app, connection);
}

pub fn handle_modal_key(
    app: &mut App,
    connection: &EmbeddedConnection,
    modifiers: KeyModifiers,
    code: KeyCode,
) {
    crate::event::handle_modal_key(app, connection, modifiers, code);
}

pub fn handle_mouse_with_connection(
    app: &mut App,
    connection: &EmbeddedConnection,
    mouse: MouseEvent,
) {
    crate::event::handle_mouse_with_connection(app, connection, mouse);
}

pub fn apply_ui_update(app: &mut App, connection: &EmbeddedConnection, update: UiUpdate) {
    crate::event::apply_ui_update(app, connection, update);
}

pub fn apply_update(app: &mut App, update: SessionUpdate) {
    crate::event::apply_update(app, update);
}

pub fn apply_update_and_refresh(
    app: &mut App,
    connection: &EmbeddedConnection,
    session_id: String,
    update: SessionUpdate,
) {
    crate::event::apply_update_and_refresh(app, connection, session_id, update);
}

pub fn apply_forked(
    app: &mut App,
    connection: &EmbeddedConnection,
    from_rewind_modal: bool,
    result: anyhow::Result<(
        SessionLoadResult,
        Option<moc_protocol::methods::TranscriptEntry>,
    )>,
) {
    crate::event::apply_forked(app, connection, from_rewind_modal, result);
}

pub fn apply_plan_review(
    app: &mut App,
    connection: &EmbeddedConnection,
    result: anyhow::Result<PlanInfo>,
) {
    crate::event::apply_plan_review(app, connection, result);
}

pub fn apply_plan_revised(
    app: &mut App,
    connection: &EmbeddedConnection,
    result: anyhow::Result<SessionPlanReviseResult>,
) {
    crate::event::apply_plan_revised(app, connection, result);
}

pub fn restore_parked_plan(app: &mut App) {
    crate::event::restore_parked_plan(app);
}

pub fn apply_context_content(
    app: &mut App,
    request: u64,
    result: anyhow::Result<ContextContentResult>,
) {
    crate::event::apply_context_content(app, request, result);
}

pub fn refresh_usage(app: &mut App, connection: &EmbeddedConnection, show: bool) {
    crate::event::refresh_usage(app, connection, show);
}

pub fn settings_adopt(
    app: &mut App,
    connection: &EmbeddedConnection,
    document: moc_protocol::SettingsDocument,
    keep_local: bool,
) {
    crate::settings::adopt_for_test(app, connection, document, keep_local);
}

pub fn settings_panel_set_value(panel: &mut SettingsPanel, path: &[String], value: Value) {
    panel.set_value_for_test(path, value);
}

pub fn settings_panel_put(panel: &mut SettingsPanel, path: &[String], value: Option<Value>) {
    panel.put_for_test(path, value);
}

pub fn settings_panel_rename_provider(
    panel: &mut SettingsPanel,
    old: &str,
    new: &str,
) -> anyhow::Result<()> {
    panel.rename_provider_for_test(old, new)
}

pub fn settings_panel_select_path(panel: &mut SettingsPanel, path: &[String]) {
    panel.select_path_for_test(path);
}

pub fn settings_panel_snapshot(panel: &SettingsPanel, label: &str) -> Snapshot {
    panel.snapshot_for_test(label)
}

pub fn personal_open(app: &mut App, connection: &EmbeddedConnection) {
    crate::personal::open(app, connection);
}

pub fn personal_key(app: &mut App, key: KeyCode) {
    crate::personal::key(app, key);
}

pub fn personal_receive(
    app: &mut App,
    connection: &EmbeddedConnection,
    tx: tokio::sync::mpsc::Sender<Value>,
    value: Value,
) {
    crate::personal::receive(app, connection, tx, value);
}

pub fn emit_plan_recommendation(
    app: &App,
    buffer: &ratatui::buffer::Buffer,
    out: &mut impl std::io::Write,
) -> std::io::Result<()> {
    crate::render::modal::emit_plan_recommendation(app, buffer, out)
}
