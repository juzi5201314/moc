//! 浏览器探测、连接校验、Profile 重置、控制权 RPC 实现与实时事件扇出。

use std::sync::Arc;

use moc_browser::{
    ActionHint, BrowserCandidate, BrowserOrigin as EngineOrigin,
    BrowserStateSnapshot as EngineState, ControlMode, CursorState, ManagerEvent,
    WslMode as EngineWslMode,
};
use moc_protocol::methods::{
    BrowserActionHint, BrowserCandidateInfo, BrowserControlAction, BrowserControlMode,
    BrowserControlParams, BrowserControlResult, BrowserCursorState, BrowserOrigin,
    BrowserProbeParams, BrowserProbeResult, BrowserResetProfileParams, BrowserResetProfileResult,
    BrowserStateSnapshot, BrowserTestParams, BrowserTestResult, BrowserWslMode, SessionUpdate,
};
use moc_protocol::{RpcError, RpcErrorCode};

use super::CoreInner;

pub(crate) fn map_wsl_mode(mode: EngineWslMode) -> BrowserWslMode {
    match mode {
        EngineWslMode::NotWsl => BrowserWslMode::NotWsl,
        EngineWslMode::Mirrored => BrowserWslMode::Mirrored,
        EngineWslMode::Nat => BrowserWslMode::Nat,
    }
}

pub(crate) fn map_origin(origin: EngineOrigin) -> BrowserOrigin {
    match origin {
        EngineOrigin::Local => BrowserOrigin::Local,
        EngineOrigin::WindowsHost => BrowserOrigin::WindowsHost,
    }
}

pub(crate) fn map_candidate(cand: BrowserCandidate) -> BrowserCandidateInfo {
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
            .map(|tab| moc_protocol::methods::BrowserTabInfo {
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

pub(super) async fn probe(_params: BrowserProbeParams) -> Result<BrowserProbeResult, RpcError> {
    tokio::task::spawn_blocking(probe_report)
        .await
        .map_err(|err| RpcError::new(RpcErrorCode::InternalError.code(), err.to_string()))
}

pub(super) async fn test(params: BrowserTestParams) -> Result<BrowserTestResult, RpcError> {
    let report = moc_browser::discovery::test_target(
        params.executable.as_deref(),
        params.cdp_url.as_deref(),
    )
    .await;
    Ok(BrowserTestResult {
        ok: report.ok,
        name: report.name,
        version: report.version,
        path: (!report.target.is_empty()).then_some(report.target),
        error: (!report.ok).then_some(report.message),
    })
}

pub(super) async fn reset_profile(
    inner: &CoreInner,
    params: BrowserResetProfileParams,
) -> Result<BrowserResetProfileResult, RpcError> {
    match inner.browser.reset_profile(params.force).await {
        Ok(path) => Ok(BrowserResetProfileResult {
            ok: true,
            removed_path: Some(path.to_string_lossy().into_owned()),
            warning: None,
        }),
        Err(moc_browser::BrowserError::Busy(msg)) => Ok(BrowserResetProfileResult {
            ok: false,
            removed_path: None,
            warning: Some(msg),
        }),
        Err(err) => Err(RpcError::new(
            RpcErrorCode::InternalError.code(),
            err.to_string(),
        )),
    }
}

pub(super) async fn control(
    inner: &Arc<CoreInner>,
    params: BrowserControlParams,
) -> Result<BrowserControlResult, RpcError> {
    inner.ensure_browser_fanout();
    let root_id = inner.root_session_id(&params.session_id).await;
    let project_cfg = inner.session_browser_config(&root_id).await;
    let state = match params.action {
        BrowserControlAction::Launch => {
            let session = inner
                .browser
                .ensure_session(&root_id, project_cfg.clone())
                .await
                .map_err(|err| {
                    RpcError::new(RpcErrorCode::InternalError.code(), err.to_string())
                })?;
            if let Some(url) = params.url.as_deref().filter(|url| !url.trim().is_empty()) {
                session.human_navigate_ws(url).await.map_err(|err| {
                    RpcError::new(RpcErrorCode::InternalError.code(), err.to_string())
                })?
            } else {
                session.state_snapshot()
            }
        }
        BrowserControlAction::GetState => {
            inner
                .browser
                .session_state_with_defaults(&root_id, &project_cfg)
                .await
        }
        BrowserControlAction::Close => {
            let _ = inner.browser.close_session(&root_id).await;
            inner
                .browser
                .session_state_with_defaults(&root_id, &project_cfg)
                .await
        }
        BrowserControlAction::Takeover => match inner.browser.get_session(&root_id).await {
            Some(session) => session.takeover().await,
            None => {
                inner
                    .browser
                    .session_state_with_defaults(&root_id, &project_cfg)
                    .await
            }
        },
        BrowserControlAction::Release | BrowserControlAction::ResumeUserPause => {
            match inner.browser.get_session(&root_id).await {
                Some(session) => session.release(),
                None => {
                    inner
                        .browser
                        .session_state_with_defaults(&root_id, &project_cfg)
                        .await
                }
            }
        }
    };
    let headless = inner
        .browser
        .session_headless(&root_id)
        .await
        .unwrap_or(project_cfg.headless);
    Ok(BrowserControlResult {
        state: map_state_snapshot(root_id, state, headless),
    })
}

/// 后台将 `BrowserManager` 事件扇出为 `SessionUpdate` 通知给所有已连接前端。
pub(super) fn spawn_fanout(inner: &Arc<CoreInner>) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut rx = inner.browser.subscribe_events();
    let weak = Arc::downgrade(inner);
    let cancel = inner.shutdown.child_token();
    handle.spawn(async move {
        loop {
            let ev = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                ev = rx.recv() => match ev {
                    Ok(ev) => ev,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            };
            let Some(inner) = weak.upgrade() else {
                break;
            };
            match ev {
                ManagerEvent::StateChanged { session_id, state } => {
                    let project_cfg = inner.session_browser_config(&session_id).await;
                    let headless = inner
                        .browser
                        .session_headless(&session_id)
                        .await
                        .unwrap_or(project_cfg.headless);
                    let dto = map_state_snapshot(session_id.clone(), state, headless);
                    inner.publish_session_update(
                        &session_id,
                        None,
                        SessionUpdate::BrowserStateChanged { state: dto },
                    );
                }
                ManagerEvent::ActionHint { session_id, hint } => {
                    let dto = map_action_hint(session_id.clone(), hint);
                    inner.publish_session_update(
                        &session_id,
                        None,
                        SessionUpdate::BrowserActionHint { hint: dto },
                    );
                }
            }
        }
    });
}
