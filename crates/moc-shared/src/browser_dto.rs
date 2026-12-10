//! `moc-browser` 引擎类型到 `moc-protocol` DTO 的纯映射与宿主机浏览器探测。

use moc_browser::{
    ActionHint, BrowserCandidate, BrowserOrigin as EngineOrigin,
    BrowserStateSnapshot as EngineState, ControlMode, CursorState, WslMode as EngineWslMode,
};
use moc_protocol::methods::{
    BrowserActionHint, BrowserCandidateInfo, BrowserControlMode, BrowserCursorState, BrowserOrigin,
    BrowserProbeResult, BrowserStateSnapshot, BrowserTabInfo, BrowserWslMode,
};

pub fn map_wsl_mode(mode: EngineWslMode) -> BrowserWslMode {
    match mode {
        EngineWslMode::NotWsl => BrowserWslMode::NotWsl,
        EngineWslMode::Mirrored => BrowserWslMode::Mirrored,
        EngineWslMode::Nat => BrowserWslMode::Nat,
    }
}

pub fn map_origin(origin: EngineOrigin) -> BrowserOrigin {
    match origin {
        EngineOrigin::Local => BrowserOrigin::Local,
        EngineOrigin::WindowsHost => BrowserOrigin::WindowsHost,
    }
}

pub fn map_candidate(cand: BrowserCandidate) -> BrowserCandidateInfo {
    BrowserCandidateInfo {
        name: cand.name,
        path: cand.path,
        version: cand.version,
        origin: map_origin(cand.origin),
        usable: cand.usable,
        note: cand.unavailable_reason,
    }
}

pub fn map_control_mode(mode: ControlMode) -> BrowserControlMode {
    match mode {
        ControlMode::Agent => BrowserControlMode::Agent,
        ControlMode::Human => BrowserControlMode::Human,
        ControlMode::WaitingForUser => BrowserControlMode::WaitingForUser,
    }
}

pub fn map_cursor_state(state: CursorState) -> BrowserCursorState {
    match state {
        CursorState::Idle => BrowserCursorState::Idle,
        CursorState::Browsing => BrowserCursorState::Browsing,
        CursorState::Clicking => BrowserCursorState::Clicking,
        CursorState::Typing => BrowserCursorState::Typing,
        CursorState::Scrolling => BrowserCursorState::Scrolling,
        CursorState::Thinking => BrowserCursorState::Thinking,
        CursorState::Done => BrowserCursorState::Done,
    }
}

pub fn cursor_action_name(state: CursorState) -> &'static str {
    match state {
        CursorState::Idle => "idle",
        CursorState::Browsing => "browsing",
        CursorState::Clicking => "click",
        CursorState::Typing => "type",
        CursorState::Scrolling => "scroll",
        CursorState::Thinking => "think",
        CursorState::Done => "done",
    }
}

pub fn map_state_snapshot(
    session_id: String,
    state: EngineState,
    headless: bool,
) -> BrowserStateSnapshot {
    let cursor_state = if state.active {
        BrowserCursorState::Browsing
    } else {
        BrowserCursorState::Idle
    };
    BrowserStateSnapshot {
        session_id,
        active: state.active,
        url: state.url,
        title: state.title,
        viewport_width: state.viewport_width,
        viewport_height: state.viewport_height,
        tab_count: state.tab_count,
        control_mode: map_control_mode(state.control_mode),
        pause_reason: state.pause_reason,
        cursor_state,
        last_action_label: None,
        headless,
        tabs: state
            .tabs
            .into_iter()
            .map(|tab| BrowserTabInfo {
                id: tab.id,
                title: tab.title,
                url: tab.url,
                active: tab.active,
            })
            .collect(),
        agent_busy: state.agent_busy,
        agent_waiting_control: state.agent_waiting_control,
        console_error_count: state.console_error_count,
        network_error_count: state.network_error_count,
    }
}

pub fn map_action_hint(session_id: String, hint: ActionHint) -> BrowserActionHint {
    BrowserActionHint {
        session_id,
        action: cursor_action_name(hint.state).to_owned(),
        label: hint.intent,
        x: hint.x,
        y: hint.y,
        width: hint.width,
        height: hint.height,
        cursor_state: map_cursor_state(hint.state),
        timestamp_ms: hint.at_ms,
    }
}

/// 探测宿主机可用浏览器（不依赖 Core 实例，供 `/doctor` 与 `browser/probe` 复用）。
pub fn probe_report() -> BrowserProbeResult {
    let report = moc_browser::discovery::probe();
    let guidance = if report.guidance.is_empty() {
        None
    } else {
        Some(report.guidance.join("\n"))
    };
    BrowserProbeResult {
        platform: format!("{}/{}", report.os, report.arch),
        wsl_mode: map_wsl_mode(report.wsl_mode),
        candidates: report.candidates.into_iter().map(map_candidate).collect(),
        resolved: report.recommended.map(map_candidate),
        guidance,
    }
}
