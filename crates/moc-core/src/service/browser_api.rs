//! 浏览器探测、连接校验、Profile 重置、控制权 RPC 实现与实时事件扇出。

use std::sync::Arc;

use moc_browser::ManagerEvent;
use moc_protocol::methods::{
    BrowserControlAction, BrowserControlParams, BrowserControlResult, BrowserProbeParams,
    BrowserProbeResult, BrowserResetProfileParams, BrowserResetProfileResult, BrowserTestParams,
    BrowserTestResult, SessionUpdate,
};
use moc_protocol::{RpcError, RpcErrorCode};

use super::CoreInner;

pub use moc_web_host::browser_dto::{map_action_hint, map_state_snapshot, probe_report};

pub(super) async fn probe(params: BrowserProbeParams) -> Result<BrowserProbeResult, RpcError> {
    super::executables::browsers(params.refresh)
        .await
        .map_err(|err| RpcError::new(RpcErrorCode::InternalError.code(), err))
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
        BrowserControlAction::StopAgent => {
            let _ = stop_browser_agent(inner, &root_id).await;
            match inner.browser.get_session(&root_id).await {
                Some(session) => session.state_snapshot(),
                None => {
                    inner
                        .browser
                        .session_state_with_defaults(&root_id, &project_cfg)
                        .await
                }
            }
        }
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

/// 停止指定根会话下所有活跃中的 `browser` 子代理，将浏览器移交人工控制并标记 `user_took_over`。
pub(crate) async fn stop_browser_agent(
    inner: &Arc<CoreInner>,
    session_id: &str,
) -> Result<usize, crate::CoreError> {
    let root_id = inner.root_session_id(session_id).await;
    let candidate_ids: Vec<String> = {
        let registry = inner.agents.lock().await;
        registry
            .items
            .iter()
            .filter(|(_, rt)| {
                rt.info.preset.as_deref() == Some(crate::agents::preset::BROWSER_ROLE)
                    && matches!(
                        rt.info.status,
                        moc_protocol::methods::AgentStatus::Queued
                            | moc_protocol::methods::AgentStatus::Running
                    )
            })
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut stopped = 0usize;
    for agent_id in candidate_ids {
        if inner.root_session_id(&agent_id).await != root_id {
            continue;
        }
        inner.supervisor.remove(&agent_id);
        let mut registry = inner.agents.lock().await;
        if let Some(rt) = registry.items.get_mut(&agent_id)
            && matches!(
                rt.info.status,
                moc_protocol::methods::AgentStatus::Queued
                    | moc_protocol::methods::AgentStatus::Running
            )
        {
            rt.user_cancelled = true;
            rt.cancel.cancel();
            stopped += 1;
        }
    }
    if let Some(session) = inner.browser.get_session(&root_id).await {
        session.mark_user_takeover();
        let _ = session.takeover().await;
    }
    Ok(stopped)
}

/// 后台将 `BrowserManager` 事件扇出为 `SessionUpdate` 通知给所有已连接前端。
pub(super) fn spawn_fanout(inner: &Arc<CoreInner>) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut rx = inner.browser.subscribe_events();
    let weak = Arc::downgrade(inner);
    let cancel = inner.shutdown.child_token();
    moc_shared::task::spawn_on(&handle, async move {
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
