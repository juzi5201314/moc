//! 用户手动执行的 Bash：会话加锁、结果持久化和前端事件；不触发模型请求。

use moc_i18n::t;
use std::{path::PathBuf, sync::Arc, time::Instant};

use moc_llm::ToolResult;
use moc_protocol::methods::{
    OperationKind, OperationOutcomeSummary, OperationPhase, SessionUpdate, ToolExecution,
    ToolStatus,
};
use moc_protocol::{BashParams, BashResult, RpcError};

use super::operation::{OperationContext, OperationGuard};
use super::{CoreInner, invalid_params, to_rpc};
use crate::session::entries::EntryPayload;
use crate::session::store::now_ms;

pub(super) async fn run(
    inner: Arc<CoreInner>,
    op: OperationContext,
    guard: OperationGuard,
    params: BashParams,
) -> Result<BashResult, RpcError> {
    if params.command.command.trim().is_empty() {
        return Err(invalid_params(t!("core.err.bash_empty").into_owned()));
    }
    let record = inner
        .sessions
        .get(&params.session_id)
        .await
        .map_err(to_rpc)?;
    let lock = record.try_prompt_lock().map_err(to_rpc)?;
    run_with_lock(inner, op, guard, params, record, lock).await
}

pub(super) async fn run_with_lock(
    inner: Arc<CoreInner>,
    op: OperationContext,
    mut guard: OperationGuard,
    params: BashParams,
    record: Arc<crate::session::SessionRecord>,
    lock: tokio::sync::OwnedMutexGuard<()>,
) -> Result<BashResult, RpcError> {
    let session_id = params.session_id.clone();
    let (result, status, duration_ms, effective_caps, handed_off) = {
        let _epoch = inner.config_epoch.read().await;
        op.emit(SessionUpdate::OperationStarted {
            operation_id: op.operation_id.clone(),
            kind: OperationKind::Bash,
            prompt_id: None,
            started_at_ms: now_ms(),
        });
        if let Err(error) = inner
            .sessions
            .ensure_write_lease(&session_id, &record, &op.capabilities.frontend)
            .await
            .map_err(to_rpc)
        {
            op.emit(SessionUpdate::OperationFinished {
                outcome: OperationOutcomeSummary {
                    operation_id: op.operation_id.clone(),
                    kind: OperationKind::Bash,
                    phase: OperationPhase::Failed,
                    prompt_id: None,
                    finish_reason: None,
                    error: Some(error.message.clone()),
                    finished_at_ms: now_ms(),
                },
            });
            return Err(error);
        }
        let (cwd, wt_status) = {
            let state = record.state.lock().await;
            (
                PathBuf::from(&state.session.cwd),
                state.session.worktree.as_ref().map(|w| w.status),
            )
        };
        if let Some(status) = wt_status {
            let blocked_msg = match status {
                moc_protocol::SessionWorktreeStatus::PrepareFailed => {
                    Some(t!("core.worktree.err_prepare_failed_block").into_owned())
                }
                moc_protocol::SessionWorktreeStatus::Cleaned => {
                    Some(t!("core.worktree.err_cleaned_block").into_owned())
                }
                _ => None,
            };
            if let Some(message) = blocked_msg {
                op.emit(SessionUpdate::OperationFinished {
                    outcome: OperationOutcomeSummary {
                        operation_id: op.operation_id.clone(),
                        kind: OperationKind::Bash,
                        phase: OperationPhase::Failed,
                        prompt_id: None,
                        finish_reason: None,
                        error: Some(message.clone()),
                        finished_at_ms: now_ms(),
                    },
                });
                return Err(RpcError::new(
                    moc_protocol::RpcErrorCode::InvalidRequest.code(),
                    message,
                ));
            }
        }
        let config = inner.project_config(&cwd).map_err(to_rpc)?;
        let call_id = format!("bash_{}", crate::ids::entry_id());
        {
            let mut gate = record.lease_gate.lock().await;
            // 只允许从空队列开始的新命令接收后继，不能接管已暂停的队列。
            if !gate.fault && gate.disk.items.is_empty() && gate.disk.claim.is_none() {
                gate.completed = None;
                gate.direct_shell = Some(op.operation_id.clone());
            }
        }
        op.emit(SessionUpdate::BashStarted {
            tool_call_id: call_id.clone(),
            command: params.command.clone(),
        });
        let started = Instant::now();
        let cancel = op.cancel.clone();
        let effective_caps = inner
            .effective_session_capabilities(&session_id, &op.capabilities)
            .await;
        let subagent = record.state.lock().await.session.is_subagent();
        let flags = inner.builtin_skill_flags_for_caps(&effective_caps, subagent);
        let skills = inner
            .session_skills_async(&cwd, flags)
            .await
            .map_err(to_rpc)?;
        let worktree_env = crate::worktree::hydrate::resolve_worktree_env(&cwd, &config);
        let outcome = crate::tools::bash::run_manual(
            params.command.command.clone(),
            cwd,
            &record.paths,
            &record.state,
            &skills,
            &config,
            worktree_env,
            &cancel,
        )
        .await
        .unwrap_or_else(|error| error.into_outcome());
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let artifacts = crate::resources::ArtifactStore::new(record.paths.clone());
        let mut is_error = outcome.is_error;
        let (content, display) = match crate::tools::output::prepare_with_meta(
            outcome.content,
            &config.tools.output,
            &artifacts,
        )
        .await
        {
            Ok(prepared) => (prepared.content, prepared.display),
            Err(error) => {
                is_error = true;
                (
                    t!("core.err.artifact_save_failed", error = error).into_owned(),
                    None,
                )
            }
        };
        let status = outcome.status.unwrap_or(if is_error {
            ToolStatus::Error
        } else {
            ToolStatus::Completed
        });
        let result = ToolResult {
            tool_call_id: call_id.clone(),
            content: content.clone(),
            is_error,
            images: Vec::new(),
        };
        let arguments = serde_json::to_string(&params.command).expect("Bash 命令参数可以序列化");
        let command_text = params.command.command.clone();
        inner
            .sessions
            .append(
                &session_id,
                EntryPayload::Bash {
                    command: params.command,
                    output: content.clone(),
                    tool: ToolExecution {
                        approval: None,
                        tool_call_id: call_id.clone(),
                        status,
                        duration_ms: Some(duration_ms),
                        diff: None,
                        display: display.clone(),
                    },
                },
            )
            .await
            .map_err(to_rpc)?;
        // 用户手动提交的命令是新输入，不把它当成目标发起的验证。
        if let Some(runtime) = inner.runtimes.lock().await.get(&session_id) {
            runtime.goal_progress.reset();
        }
        op.emit(SessionUpdate::ToolFinished {
            approval: None,
            prompt_id: call_id.clone(),
            tool_call_id: call_id,
            name: "bash".to_owned(),
            parent_tool_call_id: None,
            arguments,
            status,
            result: result.clone(),
            display,
            duration_ms: Some(duration_ms),
            diff: None,
        });
        let state = record.state.lock().await.metadata();
        if let Some(host) = crate::service::plugin_events::host_for(
            &inner,
            std::path::Path::new(&state.session.cwd),
        )
        .await
        {
            let context = crate::service::plugin_events::context(
                &session_id,
                &state.session.cwd,
                state.engine,
                crate::service::mode::Mode::effective(state.plan_active, None),
                state.permission,
                &state.model,
                state.session.is_subagent(),
            );
            let status_name = serde_json::to_value(status)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            crate::service::plugin_events::user_command(
                &host,
                &context,
                &command_text,
                duration_ms,
                is_error,
                &status_name,
                &content,
            )
            .await;
        }
        let phase = if status == ToolStatus::Cancelled {
            OperationPhase::Cancelled
        } else {
            OperationPhase::Completed
        };
        op.emit(SessionUpdate::OperationFinished {
            outcome: OperationOutcomeSummary {
                operation_id: op.operation_id.clone(),
                kind: OperationKind::Bash,
                phase,
                prompt_id: None,
                finish_reason: None,
                error: None,
                finished_at_ms: now_ms(),
            },
        });
        let handed_off = super::queue::finish_shell(
            &inner,
            &record,
            &op,
            &mut guard,
            lock,
            status == ToolStatus::Completed && !is_error,
            effective_caps.clone(),
        )
        .await?;
        (result, status, duration_ms, effective_caps, handed_off)
    };
    drop(guard);
    if !handed_off && status != ToolStatus::Cancelled {
        super::control::after_non_prompt_op(&inner, &effective_caps, &session_id).await;
        crate::worktree::gc::schedule(&inner, record.state.lock().await.session.cwd.clone());
    }
    Ok(BashResult {
        result,
        status,
        duration_ms,
    })
}
