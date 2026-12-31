//! 切换会话模型：切换前按目标模型的窗口检查上下文是否装得下。

use std::path::Path;

use moc_protocol::methods::{
    ModelSwitchOverflow, SessionEngine, SessionInfo, SessionModelOverflowAction, SessionUpdate,
};
use tokio_util::sync::CancellationToken;

use super::CoreInner;
use super::operation::{ClientCapabilitySnapshot, OperationContext};
use crate::ResolvedModel;
use crate::compact::{self, CompactReason};
use crate::error::CoreError;

/// 一次模型切换的结果。
pub(crate) struct SwitchOutcome {
    pub session: SessionInfo,
    pub overflow: Option<ModelSwitchOverflow>,
    pub compaction_error: Option<String>,
}

/// 切换会话模型；调用方必须已经持有该会话的提示锁和文件锁。
///
/// 目标模型装不下当前上下文时按 `action` 处理：`Ask` 不切换，只返回缺口；
/// `Switch` 直接切换；`Compact` 先切换，再用新模型压缩。
/// `remember` 为真时在广播 `ModelChanged` 之前写入 `model-selection.toml`，
/// 避免前端收到通知立即重读 `config/get` 时读到旧记忆。
pub(crate) async fn switch(
    inner: &CoreInner,
    caps: &ClientCapabilitySnapshot,
    cancel: &CancellationToken,
    session_id: &str,
    model: &ResolvedModel,
    action: SessionModelOverflowAction,
    remember: bool,
) -> Result<SwitchOutcome, CoreError> {
    let record = inner.sessions.get(session_id).await?;
    let mut state = record.state.lock().await.clone();
    let config = inner.project_config(Path::new(&state.session.cwd))?;
    if state.model == model.selector {
        if remember {
            config.remember_model(model)?;
        }
        return Ok(SwitchOutcome {
            session: record.state.lock().await.session_info(),
            overflow: None,
            compaction_error: None,
        });
    }
    let previous_model = state.model.clone();
    if model.fusion.is_none()
        && let Some(id) = state.pending_sidekick.clone()
    {
        let context = crate::agents::sidekick::collection::handoff_context(inner, &id).await?;
        if let Some(handoff) = state
            .fusion_handoff
            .as_mut()
            .filter(|handoff| handoff.agent_id == id)
        {
            handoff.context = Some(context);
        } else {
            state.fusion_handoff = Some(crate::session::entries::FusionHandoffRecord {
                handoff_id: format!("legacy_handoff_{id}"),
                agent_id: id,
                lead_entry_id: state.last_entry_id.clone(),
                state: crate::session::entries::FusionHandoffState::Running,
                context: Some(context),
            });
        }
        state.model.clone_from(&model.selector);
        state.anchor = None;
        state.synthetic_rev = state.synthetic_rev.wrapping_add(1);
    } else if model.fusion.is_some()
        && let Some(handoff) = state.fusion_handoff.as_mut()
        && handoff.context.is_some()
    {
        handoff.context = None;
        state.model.clone_from(&model.selector);
        state.anchor = None;
        state.synthetic_rev = state.synthetic_rev.wrapping_add(1);
    }
    let overflow = if config.compaction.enabled && state.engine != SessionEngine::ClmExperimental {
        let tokens = compact::model_context(inner, caps, &state, &config, model)
            .await?
            .tokens;
        let context_window = model.context_window;
        let threshold = compact::threshold(&config, context_window);
        (tokens > context_window || (config.compaction.auto && tokens > threshold)).then(|| {
            ModelSwitchOverflow {
                tokens,
                context_window,
                threshold,
                target_tokens: compact::recovery_band(&config, context_window),
            }
        })
    } else {
        None
    };
    if overflow.is_some() && action == SessionModelOverflowAction::Ask {
        return Ok(SwitchOutcome {
            session: record.state.lock().await.session_info(),
            overflow,
            compaction_error: None,
        });
    }
    // 切成单模型只生成一次可复核的交接投影，交接所有权仍保留给原 Sidekick。
    if model.fusion.is_none()
        && let Some(id) = &state.pending_sidekick
    {
        crate::agents::sidekick::collection::handover(inner, session_id, id).await?;
    } else if model.fusion.is_some() {
        crate::agents::sidekick::collection::clear_context(inner, session_id).await?;
    }
    let session = inner
        .sessions
        .set_model(session_id, model.selector.clone())
        .await?;
    if remember {
        config.remember_model(model)?;
    }
    inner.publish_session_update(
        session_id,
        None,
        SessionUpdate::ModelChanged {
            model: model.selector.clone(),
        },
    );
    // 模型变了，旧模型提前生成的摘要（含 NOTE₁）不能再用。
    inner.runtime(session_id).await.grok_prefire.clear();
    // 必须先切换再压缩：checkpoint 由新模型生成，避免复用旧模型的摘要基线。
    let compaction_error = match action {
        SessionModelOverflowAction::Compact if overflow.is_some() => {
            let op = OperationContext::new(
                format!("op_{}", crate::ids::entry_id()),
                session_id.to_owned(),
                cancel.clone(),
                caps.clone(),
                inner.session_hub(session_id),
            );
            let res = compact::compact(
                inner,
                &op,
                session_id,
                CompactReason::Switch,
                None,
                None,
                None,
            )
            .await
            .err()
            .map(|error| match error {
                crate::CoreError::Llm(_)
                    if crate::agents::roles::is_sidekick(state.session.agent_preset.as_deref()) =>
                {
                    Err(error)
                }
                _ => Ok(error.to_string()),
            })
            .transpose();
            match res {
                Ok(err) => err,
                Err(error) => {
                    // 压缩失败时回滚 sidekick 模型，避免下次 /retry 误判为已切换并跳过压缩。
                    let _ = inner
                        .sessions
                        .set_model(session_id, previous_model.clone())
                        .await;
                    inner.publish_session_update(
                        session_id,
                        None,
                        SessionUpdate::ModelChanged {
                            model: previous_model,
                        },
                    );
                    return Err(error);
                }
            }
        }
        _ => None,
    };
    Ok(SwitchOutcome {
        session,
        overflow,
        compaction_error,
    })
}

/// 手动压缩和切换模型后的压缩独占主槽；成功后先交接队列，再考虑目标续跑。
pub(super) async fn run_compact(
    inner: &std::sync::Arc<CoreInner>,
    record: &std::sync::Arc<crate::session::SessionRecord>,
    op: &OperationContext,
    mut guard: super::operation::OperationGuard,
    lock: tokio::sync::OwnedMutexGuard<()>,
    reason: CompactReason,
    selector: Option<&str>,
) -> Result<(moc_protocol::CompactResult, bool), moc_protocol::RpcError> {
    use crate::session::store::now_ms;
    use moc_protocol::{OperationKind, OperationOutcomeSummary, OperationPhase};

    super::queue::begin_compact(record, op).await;
    op.emit(SessionUpdate::OperationStarted {
        operation_id: op.operation_id.clone(),
        kind: OperationKind::Compact,
        prompt_id: None,
        started_at_ms: now_ms(),
    });
    let result = Box::pin(compact::compact(
        inner,
        op,
        &op.session_id,
        reason,
        None,
        selector,
        None,
    ))
    .await
    .map_err(super::to_rpc);
    let phase = match &result {
        Ok(_) => OperationPhase::Completed,
        Err(_) if op.cancel.is_cancelled() => OperationPhase::Cancelled,
        Err(_) => OperationPhase::Failed,
    };
    op.emit(SessionUpdate::OperationFinished {
        outcome: OperationOutcomeSummary {
            operation_id: op.operation_id.clone(),
            kind: OperationKind::Compact,
            phase,
            prompt_id: None,
            finish_reason: None,
            error: result.as_ref().err().map(|err| err.message.clone()),
            finished_at_ms: now_ms(),
        },
    });
    let handed_off =
        super::queue::finish_compact(inner, record, op, &mut guard, lock, result.is_ok()).await?;
    Ok((result?.result, !handed_off && !op.cancel.is_cancelled()))
}
