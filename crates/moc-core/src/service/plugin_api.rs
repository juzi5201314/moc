//! 插件管理协议操作。

use super::Core;
use super::control::{self, SessionAction};
use super::operation::{OperationContext, OperationGuard};
use super::plugin_support::plugin_infos;
use super::plugin_support::plugin_notice_prefix;
use crate::service::flush_plugin_notices;
use crate::service::plugin_context;
use crate::service::to_rpc;
use crate::session::store::now_ms;
use moc_protocol::RequestContext;
use moc_protocol::RpcError;
use moc_protocol::RpcErrorCode;
use moc_protocol::methods::{
    OperationKind, OperationOutcomeSummary, OperationPhase, PluginListParams, PluginListResult,
    PluginReloadParams, PluginReloadResult, PluginRunCommandParams, PluginRunCommandResult,
    SessionUpdate,
};
use std::path::PathBuf;
use std::sync::Arc;

pub(super) async fn plugin_list(
    core: &Core,
    _ctx: RequestContext,
    params: PluginListParams,
) -> Result<PluginListResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let cwd = PathBuf::from(&record.state.lock().await.session.cwd);
    let host = core.inner.project_plugins(&cwd).await.map_err(to_rpc)?;
    Ok(PluginListResult {
        plugins: plugin_infos(&host),
    })
}

pub(super) async fn plugin_reload(
    core: &Core,
    _ctx: RequestContext,
    params: PluginReloadParams,
) -> Result<PluginReloadResult, RpcError> {
    let record = core
        .inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let cwd = PathBuf::from(&record.state.lock().await.session.cwd);
    let host = core.inner.reload_plugins(&cwd).await.map_err(to_rpc)?;
    // 重载是用户主动发起的：新宿主若仍有加载失败，返回清单的 error 已经写明，
    // 这里丢掉通知，免得下一轮把刚展示过的失败再报一次。
    host.drain_notices();
    let plugins = plugin_infos(&host);
    // 重载的目的就是把插件修好：撤掉本次会话里对已恢复插件的「已停用」提醒，
    // 否则下一轮模型还会被告知一个其实已经可用的插件坏了。仍失败的保留原因。
    {
        let mut state = record.state.lock().await;
        for plugin in plugins.iter().filter(|plugin| plugin.error.is_none()) {
            let prefix = plugin_notice_prefix(&plugin.name);
            state
                .notices
                .retain(|notice| !notice.text.starts_with(&prefix));
        }
    }
    Ok(PluginReloadResult { plugins })
}

pub(super) async fn plugin_run_command(
    core: &Core,
    ctx: RequestContext,
    params: PluginRunCommandParams,
) -> Result<PluginRunCommandResult, RpcError> {
    core.inner
        .ensure_control_allowed(ctx.connection_id(), &params.session_id)?;
    control::check_session_action(
        &core.inner,
        &params.session_id,
        SessionAction::PluginCommand,
    )
    .await?;
    let guard = match ctx.take_admitted() {
        Some(admitted) => OperationGuard::from_admitted(admitted),
        None => core.inner.operations.try_admit_main_internal(
            params.session_id.clone(),
            OperationKind::PluginCommand,
            &core.inner.shutdown,
        )?,
    };
    let caps = core
        .inner
        .capability_snapshot_for_connection(ctx.connection_id(), &ctx.client().frontend);
    core.inner
        .remember_control_capabilities(&params.session_id, caps.clone())
        .await;
    let hub = core.inner.session_hub(&params.session_id);
    let op = OperationContext::new(
        guard.operation_id.clone(),
        params.session_id.clone(),
        guard.cancel.clone(),
        caps,
        hub,
    );
    let cancel = guard.cancel.clone();
    let inner = Arc::clone(&core.inner);
    core.run_operation(cancel, async move {
        let session_id = params.session_id;
        let (result, should_continue) = {
            let _guard = guard;
            let record = inner.sessions.get(&session_id).await.map_err(to_rpc)?;
            let _epoch = inner.config_epoch.read().await;
            let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
            inner
                .sessions
                .ensure_write_lease(&session_id, &record, "moc-plugin")
                .await
                .map_err(to_rpc)?;
            op.emit(SessionUpdate::OperationStarted {
                operation_id: op.operation_id.clone(),
                kind: OperationKind::PluginCommand,
                prompt_id: None,
                started_at_ms: now_ms(),
            });
            let (cwd, context) = {
                let state = record.state.lock().await;
                (
                    PathBuf::from(&state.session.cwd),
                    plugin_context(&state, &state.model),
                )
            };
            // JS 可同步访问持久化 state；等待插件返回时不能占用会话状态锁。
            let run_result = match inner.project_plugins(&cwd).await.map_err(to_rpc) {
                Ok(host) => match host.run_command(&params.name, &params.args, &context).await {
                    Ok(text) => Ok(PluginRunCommandResult { text }),
                    Err(error) => {
                        // 命令失败通常意味着插件刚被停用：先把失败通知送到前端与下一轮提醒再报错。
                        flush_plugin_notices(&host, &record.state, &inner, &session_id).await;
                        Err(RpcError::new(
                            RpcErrorCode::InvalidParams.code(),
                            error.to_string(),
                        ))
                    }
                },
                Err(error) => Err(error),
            };
            let (phase, error) = match &run_result {
                Ok(_) => (OperationPhase::Completed, None),
                Err(err) if op.cancel.is_cancelled() => {
                    (OperationPhase::Cancelled, Some(err.message.clone()))
                }
                Err(err) => (OperationPhase::Failed, Some(err.message.clone())),
            };
            op.emit(SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: op.operation_id.clone(),
                    kind: OperationKind::PluginCommand,
                    phase,
                    prompt_id: None,
                    finish_reason: None,
                    error,
                    finished_at_ms: now_ms(),
                },
            });
            let should_continue = run_result.is_ok() && !op.cancel.is_cancelled();
            (run_result, should_continue)
        };
        if should_continue {
            let effective_caps = inner
                .effective_session_capabilities(&session_id, &op.capabilities)
                .await;
            control::after_non_prompt_op(&inner, &effective_caps, &session_id).await;
        }
        result
    })
    .await
}
