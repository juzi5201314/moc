//! 会话配置变更。

use super::Core;
use super::errors::write_lease_error;
use super::mode;
use super::model;
use crate::service::emit_session_config_changed;
use crate::service::invalid_params;
use crate::service::to_rpc;
use moc_i18n::t;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::features::flag_for_engine;
use moc_protocol::methods::SessionDismissDegradationParams;
use moc_protocol::methods::SessionDismissDegradationResult;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionModelOverflowAction;
use moc_protocol::methods::SessionSetAutonomyParams;
use moc_protocol::methods::SessionSetEngineParams;
use moc_protocol::methods::SessionSetFastModeParams;
use moc_protocol::methods::SessionSetGrillParams;
use moc_protocol::methods::SessionSetModelParams;
use moc_protocol::methods::SessionSetModelResult;
use moc_protocol::methods::SessionSetPermissionParams;
use moc_protocol::methods::SessionUpdate;

pub(super) async fn session_set_permission(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetPermissionParams,
) -> Result<SessionInfo, RpcError> {
    if ctx.client().frontend == "webui" && params.policy_version.is_none() {
        return Err(invalid_params(
            t!("core.err.sandbox_refresh_web").into_owned(),
        ));
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    if record.state.lock().await.session.is_subagent() {
        return Err(invalid_params(
            t!("core.err.permission_inherited").into_owned(),
        ));
    }
    let change = record.permission_change.lock().await;
    if !core
        .inner
        .sessions
        .get_loaded(&params.session_id)
        .is_some_and(|current| std::sync::Arc::ptr_eq(&current, &record))
    {
        return Err(to_rpc(crate::CoreError::Session(
            t!("core.err.session_unloaded").into_owned(),
        )));
    }
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let cwd = record.state.lock().await.session.cwd.clone();
    core.inner.select_permission(
        std::path::Path::new(&cwd),
        Some(params.permission),
        params.policy_version.as_deref(),
    )?;
    let old_permission = record.state.lock().await.permission;
    if !params.clear_grants && old_permission == params.permission {
        return Ok(record.state.lock().await.session_info());
    }
    let mut info = core
        .inner
        .sessions
        .set_permission(&params.session_id, params.permission)
        .await
        .map_err(to_rpc)?;
    info.lock = None;
    let state = record.state.lock().await.metadata();
    drop(change);
    emit_session_config_changed(
        &core.inner,
        &state,
        "permission",
        old_permission.as_str(),
        info.permission.as_str(),
    )
    .await;
    Ok(info)
}

pub(super) async fn session_set_engine(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetEngineParams,
) -> Result<SessionInfo, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    // 特性门控按会话所属项目判定；锁定状态下也要先挡住禁用引擎。
    if let Some(flag) = flag_for_engine(params.engine) {
        let cwd = record.state.lock().await.session.cwd.clone();
        let config = core
            .inner
            .project_config(std::path::Path::new(&cwd))
            .map_err(to_rpc)?;
        if !config.feature_enabled(flag) {
            return Err(invalid_params(
                t!(
                    "core.err.engine_feature_disabled",
                    engine = serde_json::to_value(params.engine)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    flag = flag.spec().key
                )
                .into_owned(),
            ));
        }
    }
    let from = record.state.lock().await.engine;
    // 引擎锁在 `Sessions::set_engine` 里判定：有提示历史即拒绝。
    let mut info = core
        .inner
        .sessions
        .set_engine(&params.session_id, params.engine)
        .await
        .map_err(to_rpc)?;
    info.lock = None;
    core.inner
        .sessions
        .project_permission(&mut info)
        .await
        .map_err(to_rpc)?;
    mode::emit_engine_change(&core.inner, &params.session_id, info.engine);
    let state = record.state.lock().await.metadata();
    emit_session_config_changed(
        &core.inner,
        &state,
        "engine",
        &serde_json::to_value(from)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default(),
        &serde_json::to_value(info.engine)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default(),
    )
    .await;
    Ok(info)
}

pub(super) async fn session_set_autonomy(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetAutonomyParams,
) -> Result<SessionInfo, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let from = record.state.lock().await.session.autonomy;
    let mut info = core
        .inner
        .sessions
        .set_autonomy(&params.session_id, params.autonomy)
        .await
        .map_err(to_rpc)?;
    if from != params.autonomy {
        core.inner
            .runtime(&params.session_id)
            .await
            .approval
            .lock()
            .invalidate();
    }
    info.lock = None;
    core.inner
        .sessions
        .project_permission(&mut info)
        .await
        .map_err(to_rpc)?;
    mode::emit_autonomy_change(&core.inner, &params.session_id, info.autonomy);
    let state = record.state.lock().await.metadata();
    emit_session_config_changed(
        &core.inner,
        &state,
        "autonomy",
        &serde_json::to_value(from)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default(),
        &serde_json::to_value(info.autonomy)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default(),
    )
    .await;
    Ok(info)
}

pub(super) async fn session_set_fast_mode(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetFastModeParams,
) -> Result<SessionInfo, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let mut info = core
        .inner
        .sessions
        .set_fast_mode(&params.session_id, params.enabled)
        .await
        .map_err(to_rpc)?;
    info.lock = None;
    core.inner
        .sessions
        .project_permission(&mut info)
        .await
        .map_err(to_rpc)?;
    core.inner.publish_session_update(
        &params.session_id,
        None,
        SessionUpdate::FastModeChanged {
            enabled: info.fast_mode,
        },
    );
    Ok(info)
}

pub(super) async fn session_dismiss_degradation(
    core: &Core,
    ctx: RequestContext,
    params: SessionDismissDegradationParams,
) -> Result<SessionDismissDegradationResult, RpcError> {
    let wave_id = params.wave_id.trim();
    if wave_id.is_empty() {
        return Err(invalid_params("wave_id must not be empty"));
    }
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let dismissed = core
        .inner
        .sessions
        .dismiss_degradation(&params.session_id, wave_id)
        .await
        .map_err(to_rpc)?;
    if dismissed {
        core.inner.publish_session_update(
            &params.session_id,
            None,
            SessionUpdate::DegradationDismissed {
                wave_id: wave_id.to_owned(),
            },
        );
    }
    Ok(SessionDismissDegradationResult { dismissed })
}

pub(super) async fn session_set_grill(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetGrillParams,
) -> Result<SessionInfo, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;

    let initial_plan_active = {
        let state = record.state.lock().await;
        state.plan_active
    };
    let need_prompt_lock =
        params.enter_plan && params.intensity.is_active() && !initial_plan_active;
    let _prompt_guard = if need_prompt_lock {
        Some(record.try_prompt_lock().map_err(to_rpc)?)
    } else {
        None
    };

    let (plan_active, from) = {
        let state = record.state.lock().await;
        let snapshot = super::control::SessionControlSnapshot::from_state(&state);
        if params.enter_plan && params.intensity.is_active() && !state.plan_active {
            super::control::check_action(
                &snapshot,
                super::control::SessionAction::PlanMode { active: true },
            )
            .map_err(super::control::ControlConflict::into_rpc)?;
        }
        super::control::check_action(
            &snapshot,
            super::control::SessionAction::Grill {
                intensity: params.intensity,
            },
        )
        .map_err(super::control::ControlConflict::into_rpc)?;
        (state.plan_active, state.grill)
    };

    let enter_plan = params.enter_plan && params.intensity.is_active() && !plan_active;
    if params.intensity.is_active() {
        if !plan_active && !enter_plan {
            return Err(invalid_params(
                t!("core.mode.grill_requires_plan").into_owned(),
            ));
        }
        let conn_caps = core
            .inner
            .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
        let effective_caps = core
            .inner
            .effective_session_capabilities(&params.session_id, &conn_caps)
            .await;
        if !effective_caps.ask_requests {
            return Err(invalid_params(
                t!("core.mode.grill_ask_unavailable").into_owned(),
            ));
        }
    }

    if enter_plan {
        core.inner
            .sessions
            .set_plan_active(&params.session_id, true)
            .await
            .map_err(to_rpc)?;
        mode::emit_plan_change(&core.inner, &params.session_id, true);
        let plan_state = record.state.lock().await.metadata();
        emit_session_config_changed(&core.inner, &plan_state, "plan_mode", "off", "on").await;
    }

    let mut info = core
        .inner
        .sessions
        .set_grill(&params.session_id, params.intensity)
        .await
        .map_err(to_rpc)?;
    info.lock = None;
    core.inner
        .sessions
        .project_permission(&mut info)
        .await
        .map_err(to_rpc)?;
    mode::emit_grill_change(&core.inner, &params.session_id, info.grill);
    let state = record.state.lock().await.metadata();
    emit_session_config_changed(
        &core.inner,
        &state,
        "grill",
        from.as_str(),
        info.grill.as_str(),
    )
    .await;
    Ok(info)
}

pub(super) async fn session_set_model(
    core: &Core,
    ctx: RequestContext,
    params: SessionSetModelParams,
) -> Result<SessionSetModelResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let prompt_lock = record.try_prompt_lock().map_err(to_rpc)?;
    let (cwd, model_before, is_subagent) = {
        let state = record.state.lock().await;
        (
            state.session.cwd.clone(),
            state.model.clone(),
            state.session.is_subagent(),
        )
    };
    let config = core
        .inner
        .project_config(std::path::Path::new(&cwd))
        .map_err(to_rpc)?;
    let model = config.resolve_model(&params.selector).map_err(to_rpc)?;
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let remember =
        !is_subagent && matches!(ctx.client().frontend.as_str(), "tui" | "webui" | "acp");
    let caps = core
        .inner
        .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
    let cancel = ctx.cancel();
    // 主会话先完成切换；确有容量缺口时用真实主操作压缩，供各端定向入队。
    let compact_after_switch =
        !is_subagent && params.overflow == SessionModelOverflowAction::Compact;
    let mut outcome = model::switch(
        &core.inner,
        &caps,
        &cancel,
        &params.session_id,
        &model,
        if compact_after_switch {
            SessionModelOverflowAction::Switch
        } else {
            params.overflow
        },
        remember,
    )
    .await
    .map_err(to_rpc)?;
    let mut session = outcome.session;
    session.lock = None;
    core.inner
        .sessions
        .project_permission(&mut session)
        .await
        .map_err(to_rpc)?;
    let state = record.state.lock().await.metadata();
    emit_session_config_changed(&core.inner, &state, "model", &model_before, &session.model).await;
    if compact_after_switch && outcome.overflow.is_some() {
        let inner = core.inner.clone();
        outcome.compaction_error = core
            .run_admitted_operation(
                &ctx,
                &params.session_id,
                super::operation::OperationAdmission::Main,
                |op, guard| async move {
                    model::run_compact(
                        &inner,
                        &record,
                        &op,
                        guard,
                        prompt_lock,
                        crate::compact::CompactReason::Switch,
                        None,
                    )
                    .await
                },
            )
            .await
            .err()
            .map(|error| error.message);
    } else {
        drop(prompt_lock);
    }
    core.inner
        .flush_session_updates_for_connection(&params.session_id, ctx.connection_id())
        .await;
    Ok(SessionSetModelResult {
        session,
        overflow: outcome.overflow,
        compaction_error: outcome.compaction_error,
    })
}
