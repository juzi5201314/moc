//! `moc-browser` 引擎类型到 `moc-protocol` DTO 的纯映射与宿主机浏览器探测。

use moc_browser::{
    ActionHint, BrowserCandidate, BrowserOrigin as EngineOrigin,
    BrowserStateSnapshot as EngineState, ControlMode, CursorState, LoadError, PageTheme,
    ScrollDirection, SecurityLevel, TabOwner, WslMode as EngineWslMode,
};
use moc_protocol::methods::{
    BrowserActionHint, BrowserCandidateInfo, BrowserControlMode, BrowserCursorState,
    BrowserLoadError, BrowserOrigin, BrowserPageTheme, BrowserProbeResult, BrowserScrollDirection,
    BrowserSecurityLevel, BrowserStateSnapshot, BrowserTabInfo, BrowserTabOwner, BrowserWslMode,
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

pub fn map_tab_owner(owner: TabOwner) -> BrowserTabOwner {
    match owner {
        TabOwner::Agent => BrowserTabOwner::Agent,
        TabOwner::Human => BrowserTabOwner::Human,
    }
}

pub fn map_security_level(level: SecurityLevel) -> BrowserSecurityLevel {
    match level {
        SecurityLevel::Secure => BrowserSecurityLevel::Secure,
        SecurityLevel::Local => BrowserSecurityLevel::Local,
        SecurityLevel::Insecure => BrowserSecurityLevel::Insecure,
        SecurityLevel::Error => BrowserSecurityLevel::Error,
    }
}

pub fn map_page_theme(theme: PageTheme) -> BrowserPageTheme {
    match theme {
        PageTheme::Light => BrowserPageTheme::Light,
        PageTheme::Dark => BrowserPageTheme::Dark,
    }
}

pub fn map_scroll_direction(dir: ScrollDirection) -> BrowserScrollDirection {
    match dir {
        ScrollDirection::Up => BrowserScrollDirection::Up,
        ScrollDirection::Down => BrowserScrollDirection::Down,
        ScrollDirection::Left => BrowserScrollDirection::Left,
        ScrollDirection::Right => BrowserScrollDirection::Right,
    }
}

pub fn map_load_error(err: LoadError) -> BrowserLoadError {
    BrowserLoadError {
        code: err.code,
        message: err.message,
        url: err.url,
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
    let cursor_state = if !state.active {
        BrowserCursorState::Idle
    } else {
        map_cursor_state(state.cursor_state)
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
        last_action_label: state.last_action_label,
        headless,
        tabs: state
            .tabs
            .into_iter()
            .map(|tab| BrowserTabInfo {
                id: tab.id,
                title: tab.title,
                url: tab.url,
                active: tab.active,
                is_loading: tab.is_loading,
                can_go_back: tab.can_go_back,
                can_go_forward: tab.can_go_forward,
                favicon: tab.favicon,
                owner: map_tab_owner(tab.owner),
                security: map_security_level(tab.security),
                load_error: tab.load_error.map(map_load_error),
            })
            .collect(),
        agent_busy: state.agent_busy,
        agent_waiting_control: state.agent_waiting_control,
        console_error_count: state.console_error_count,
        network_error_count: state.network_error_count,
        is_loading: state.is_loading,
        can_go_back: state.can_go_back,
        can_go_forward: state.can_go_forward,
        favicon: state.favicon,
        security: map_security_level(state.security),
        load_error: state.load_error.map(map_load_error),
        page_theme: map_page_theme(state.page_theme),
        click_seq: state.click_seq,
        scroll_direction: state.scroll_direction.map(map_scroll_direction),
        step_started_at_ms: state.step_started_at_ms,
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
        click_seq: hint.click_seq,
        scroll_direction: hint.scroll_direction.map(map_scroll_direction),
        page_theme: map_page_theme(hint.page_theme),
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
