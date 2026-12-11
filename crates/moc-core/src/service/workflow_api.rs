//! 工作流协议操作。

use std::sync::Arc;

use super::Core;
use super::errors::write_lease_error;
use super::workflow_manager;
use crate::error::CoreError;
use crate::service::to_rpc;
use moc_i18n::t;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::methods::SessionInfo;

pub(super) async fn session_workflow_activate(
    core: &Core,
    ctx: RequestContext,
    params: moc_protocol::SessionWorkflowActivateParams,
) -> Result<SessionInfo, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    if params.active == Some(false) {
        return session_workflow_deactivate(core, &ctx, &params.session_id, &record).await;
    }
    {
        let state = record.state.lock().await;
        let config = core
            .inner
            .project_config(std::path::Path::new(&state.session.cwd))
            .map_err(to_rpc)?;
        if !config.workflow.enabled {
            return Err(to_rpc(CoreError::Config(
                t!("core.err.workflow_disabled").into_owned(),
            )));
        }
    }
    // 审批流依赖 ask 反向请求能力；无审批能力的连接（--print 等）不给激活。
    if !core.inner.client_supports_ask(ctx.connection_id()) {
        return Err(to_rpc(CoreError::Session(
            t!("core.err.workflow_no_approval_cap").into_owned(),
        )));
    }
    core.inner
        .sessions
        .ensure_write_lease(&params.session_id, &record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, &params.session_id, &record, error))?;
    let already = record.state.lock().await.workflow_activated;
    if !already {
        core.inner
            .sessions
            .append(
                &params.session_id,
                crate::session::entries::EntryPayload::WorkflowActivated { active: true },
            )
            .await
            .map_err(to_rpc)?;
        emit_workflow_mode_change(&core.inner, &params.session_id, true);
    }
    // 激活位只控制可见性，模型看不到；`/workflow <任务>` 只发任务原文时，工具描述
    // “仅当用户要求 workflow 时调用”会让模型直接自己做。每次激活都把用户意图写进通知；
    // 同时撤掉尚未送达的退出通知，避免模型看到互相矛盾的两条。
    {
        let mut state = record.state.lock().await;
        state.notices.retain(|notice| {
            notice.text != WORKFLOW_INTENT_NOTICE && notice.text != WORKFLOW_EXIT_NOTICE
        });
        state
            .notices
            .push(crate::session::state::SessionNotice::new(WORKFLOW_INTENT_NOTICE.into()));
    }
    // 预热 run 目录的 interrupted 标记（首次激活即建管理器）。
    let _ = workflow_manager(&core.inner, &record).await;
    Ok(record.state.lock().await.session.clone())
}

/// 退出 workflow 模式：工具与 skill 随即从模型视野消失。有 run 在运行（含等待 hole）或
/// 有待结算的 workflow 审批时拒绝：hole 无工具可填，批准后的 run 也无人接手。
async fn session_workflow_deactivate(
    core: &Core,
    ctx: &RequestContext,
    session_id: &str,
    record: &Arc<crate::session::SessionRecord>,
) -> Result<SessionInfo, RpcError> {
    core.inner
        .sessions
        .ensure_write_lease(session_id, record, &ctx.client().frontend)
        .await
        .map_err(|error| write_lease_error(core, session_id, record, error))?;
    if !record.state.lock().await.workflow_activated {
        return Ok(record.state.lock().await.session.clone());
    }
    let manager = workflow_manager(&core.inner, record).await;
    let mut busy = manager.running_ids();
    if core.inner.interactions.has_pending_workflow_approval(session_id) {
        busy.push("approval".into());
    }
    if !busy.is_empty() {
        return Err(RpcError::new(
            moc_protocol::RpcErrorCode::SessionBusy.code(),
            t!("core.err.workflow_exit_busy", runs = busy.join(", ")),
        ));
    }
    core.inner
        .sessions
        .append(
            session_id,
            crate::session::entries::EntryPayload::WorkflowActivated { active: false },
        )
        .await
        .map_err(to_rpc)?;
    {
        let mut state = record.state.lock().await;
        // 未送达的进入意图作废；若进入后模型已经看到过工具，告诉它工具已不可用。
        let had_intent = state
            .notices
            .iter()
            .any(|notice| notice.text == WORKFLOW_INTENT_NOTICE);
        state
            .notices
            .retain(|notice| notice.text != WORKFLOW_INTENT_NOTICE);
        if !had_intent {
            state
                .notices
                .push(crate::session::state::SessionNotice::new(WORKFLOW_EXIT_NOTICE.into()));
        }
    }
    emit_workflow_mode_change(&core.inner, session_id, false);
    Ok(record.state.lock().await.session.clone())
}

/// 推送 workflow 模式变化。
fn emit_workflow_mode_change(inner: &super::CoreInner, session_id: &str, active: bool) {
    inner.publish_session_update(
        session_id,
        None,
        moc_protocol::SessionUpdate::WorkflowModeChanged { active },
    );
}

/// 用户执行 `/workflow` 后送达模型的意图说明。
pub(crate) const WORKFLOW_INTENT_NOTICE: &str = "The user ran /workflow: workflows are now active in this session and the user wants their next request carried out as a workflow. Load the `workflow-authoring` skill, then author the script and submit it with `create_workflow` (it asks the user for approval and runs in the background).";

/// 用户退出 workflow 模式后送达模型的说明。
pub(crate) const WORKFLOW_EXIT_NOTICE: &str = "The user left workflow mode: workflow tools are no longer available. Continue working directly or with ordinary subagents.";

pub(super) async fn session_workflow_approve(
    core: &Core,
    ctx: RequestContext,
    params: moc_protocol::SessionWorkflowApproveParams,
) -> Result<moc_protocol::WorkflowAck, RpcError> {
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
    let manager = workflow_manager(&core.inner, &record).await;
    manager
        .resolve_approval(&params.request_id, params.decision)
        .map_err(to_rpc)?;
    Ok(moc_protocol::WorkflowAck {
        session_id: params.session_id,
    })
}

pub(super) async fn session_workflow_runs(
    core: &Core,
    _ctx: RequestContext,
    params: moc_protocol::SessionWorkflowRunsParams,
) -> Result<moc_protocol::SessionWorkflowRunsResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let manager = workflow_manager(&core.inner, &record).await;
    Ok(moc_protocol::SessionWorkflowRunsResult {
        runs: manager.list(),
    })
}

pub(super) async fn session_workflow_run(
    core: &Core,
    _ctx: RequestContext,
    params: moc_protocol::SessionWorkflowRunParams,
) -> Result<moc_protocol::WorkflowRunSnapshot, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let manager = workflow_manager(&core.inner, &record).await;
    let meta = manager.meta(&params.run_id).map_err(to_rpc)?;
    let running = manager.running(&params.run_id);
    let view = running.as_ref().map(|handle| handle.view.lock());
    Ok(crate::workflow::runtime::snapshot_of(
        &meta,
        view.as_deref(),
        &manager.run_dir(&params.run_id).map_err(to_rpc)?,
    ))
}

pub(super) async fn session_workflow_stop(
    core: &Core,
    ctx: RequestContext,
    params: moc_protocol::SessionWorkflowRunParams,
) -> Result<moc_protocol::WorkflowRunSummary, RpcError> {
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
    let manager = workflow_manager(&core.inner, &record).await;
    manager.stop(&params.run_id).await.map_err(to_rpc)
}

pub(super) async fn session_workflow_resume(
    core: &Core,
    ctx: RequestContext,
    params: moc_protocol::SessionWorkflowRunParams,
) -> Result<moc_protocol::WorkflowRunSummary, RpcError> {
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
    let manager = workflow_manager(&core.inner, &record).await;
    // resume 与 activate 同一 enabled 门禁；已退出 workflow 模式时不续跑（hole 无工具可填）。
    let (cwd, mode_active) = {
        let state = record.state.lock().await;
        (state.session.cwd.clone(), state.workflow_activated)
    };
    if !mode_active {
        return Err(to_rpc(CoreError::Session(
            t!("core.err.workflow_inactive").into_owned(),
        )));
    }
    let config = core
        .inner
        .project_config(std::path::Path::new(&cwd))
        .map_err(to_rpc)?;
    if !config.workflow.enabled {
        return Err(to_rpc(CoreError::Config(
            t!("core.err.workflow_disabled").into_owned(),
        )));
    }
    // resume 与工具走同一条 prepare_resume：stopped-only + 命令集一致性校验。
    let (meta, compiled) = manager.prepare_resume(&params.run_id).map_err(to_rpc)?;
    let cwd_path = std::path::PathBuf::from(&cwd);
    let policy = {
        let state = record.state.lock().await;
        let runtime = core.inner.runtime(&params.session_id).await;
        let grants = runtime.sandbox_grants.read().clone();
        let permission = core.inner.effective_permission(state.permission);
        crate::sandbox::SandboxPolicy::new(
            permission,
            cwd_path.clone(),
            &config.sandbox,
            &grants,
            &crate::sandbox::SandboxGrants::default(),
            runtime.sandbox_scratch.clone(),
        )
    };
    let capabilities = core
        .inner
        .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
    manager
        .launch(
            meta,
            compiled,
            capabilities,
            cwd_path,
            policy,
            core.inner.shutdown.child_token(),
        )
        .await
        .map_err(to_rpc)?;
    let summary = manager.meta(&params.run_id).map_err(to_rpc)?;
    Ok(crate::workflow::runtime::workflow_summary(&summary))
}

/// 恢复会话中所有因休眠/中断或上游故障暂停（`Stopped(Interrupted | Provider)`）的 workflow run；
/// 跳过用户手动停止（`Stopped(User)`）的 run，返回成功拉起的 run 数量。
pub(crate) async fn resume_recoverable_workflows(
    inner: &Arc<super::CoreInner>,
    session_id: &str,
    record: &crate::session::SessionRecord,
    capabilities: &super::operation::ClientCapabilitySnapshot,
) -> u32 {
    let (cwd, mode_active) = {
        let state = record.state.lock().await;
        (state.session.cwd.clone(), state.workflow_activated)
    };
    if !mode_active {
        return 0;
    }
    let Ok(config) = inner.project_config(std::path::Path::new(&cwd)) else {
        return 0;
    };
    if !config.workflow.enabled {
        return 0;
    }
    let manager = workflow_manager(inner, record).await;
    let recoverable: Vec<String> = manager
        .list()
        .into_iter()
        .filter(|run| {
            matches!(
                run.status,
                moc_protocol::WorkflowRunStatus::Stopped {
                    reason: moc_protocol::WorkflowStopReason::Interrupted
                        | moc_protocol::WorkflowStopReason::Provider,
                }
            )
        })
        .map(|run| run.run_id)
        .collect();
    if recoverable.is_empty() {
        return 0;
    }
    let cwd_path = std::path::PathBuf::from(&cwd);
    let policy = {
        let state = record.state.lock().await;
        let runtime = inner.runtime(session_id).await;
        let grants = runtime.sandbox_grants.read().clone();
        let permission = inner.effective_permission(state.permission);
        crate::sandbox::SandboxPolicy::new(
            permission,
            cwd_path.clone(),
            &config.sandbox,
            &grants,
            &crate::sandbox::SandboxGrants::default(),
            runtime.sandbox_scratch.clone(),
        )
    };
    let mut resumed = 0u32;
    for run_id in recoverable {
        let Ok((meta, compiled)) = manager.prepare_resume(&run_id) else {
            continue;
        };
        if let Err(error) = manager
            .launch(
                meta,
                compiled,
                capabilities.clone(),
                cwd_path.clone(),
                policy.clone(),
                inner.shutdown.child_token(),
            )
            .await
        {
            tracing::warn!(session_id = %session_id, run_id = %run_id, %error, "统一恢复 workflow 失败");
            continue;
        }
        resumed = resumed.saturating_add(1);
    }
    resumed
}

pub(super) async fn session_workflow_set_role_model(
    core: &Core,
    ctx: RequestContext,
    params: moc_protocol::SessionWorkflowSetRoleModelParams,
) -> Result<moc_protocol::WorkflowAck, RpcError> {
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
    let manager = workflow_manager(&core.inner, &record).await;
    manager
        .set_role_model(&params.run_id, &params.role_id, &params.model)
        .map_err(to_rpc)?;
    Ok(moc_protocol::WorkflowAck {
        session_id: params.session_id,
    })
}

pub(super) async fn session_workflow_artifact(
    core: &Core,
    _ctx: RequestContext,
    params: moc_protocol::SessionWorkflowArtifactParams,
) -> Result<moc_protocol::WorkflowArtifactResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let manager = workflow_manager(&core.inner, &record).await;
    // artifact_id 参与拼路径：与编译期同一字符集校验，run_id 走 run_dir 校验。
    if !crate::workflow::compile::valid_artifact_id(&params.artifact_id) {
        return Err(to_rpc(CoreError::Session(
            t!(
                "core.err.workflow_artifact_invalid_id",
                id = params.artifact_id
            )
            .into_owned(),
        )));
    }
    let dir = manager
        .run_dir(&params.run_id)
        .map_err(to_rpc)?
        .join("artifacts")
        .join(&params.artifact_id);
    let mut versions: Vec<(u32, std::path::PathBuf)> = std::fs::read_dir(&dir)
        .map_err(|e| {
            to_rpc(CoreError::Session(
                t!("core.err.workflow_artifact_dir_unreadable", error = e).into_owned(),
            ))
        })?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let version = name
                .strip_prefix('v')
                .and_then(|s| s.split('_').next())
                .and_then(|s| s.parse::<u32>().ok())?;
            Some((version, e.path()))
        })
        .collect();
    versions.sort_by_key(|(v, _)| *v);
    let (version, path) = match params.version {
        Some(v) => versions
            .into_iter()
            .find(|(found, _)| *found == v)
            .ok_or_else(|| {
                to_rpc(CoreError::Session(
                    t!(
                        "core.err.workflow_artifact_version_missing",
                        id = params.artifact_id,
                        version = v
                    )
                    .into_owned(),
                ))
            })?,
        None => versions.last().cloned().ok_or_else(|| {
            to_rpc(CoreError::Session(
                t!(
                    "core.err.workflow_artifact_no_versions",
                    id = params.artifact_id
                )
                .into_owned(),
            ))
        })?,
    };
    let data = std::fs::read(&path).map_err(|e| {
        to_rpc(CoreError::Session(
            t!("core.err.workflow_artifact_unreadable", error = e).into_owned(),
        ))
    })?;
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let content = if is_json {
        serde_json::from_slice::<serde_json::Value>(&data).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&data).into_owned())
        })
    } else {
        match std::str::from_utf8(&data) {
            Ok(text) => serde_json::Value::String(text.to_owned()),
            Err(_) => serde_json::json!({
                "binary": true,
                "bytes": data.len(),
                "file": path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            }),
        }
    };
    Ok(moc_protocol::WorkflowArtifactResult {
        artifact_id: params.artifact_id,
        version,
        content,
    })
}
