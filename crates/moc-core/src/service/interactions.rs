//! Core 统一用户交互协调器：托管 ask、权限确认、浏览器人工暂停、MCP 输入与 workflow 审批。
//!
//! 关键不变量：
//! - 所有交互通过 `InteractionRequested` 进入根会话事件流与 `PendingInteraction` 投影；
//!   子代理发起的交互自动上浮到其 `root_session_id`，确保只附着主会话的前端能看到并结算。
//! - 所有结算通过 `session/interaction_reply`（以及 `session/workflow_approve` 的统一委托）
//!   走原子 first-writer-wins，多窗口并发点击只结算一次。
//! - 等待 future 持有 `Drop` 守卫：在 `tokio::select!` 竞争胜出（如浏览器暂停由用户手动归还控制权）、
//!   超时或任务取消时自动清理待决槽并广播 `InteractionResolved(Cancelled)`，绝不残留僵尸卡片。
//! - 进入与离开交互等待时自动通知 PTC `ExecutionClock` 观察器，避免用户思考耗时触发脚本超时。

use std::collections::HashMap;
use std::sync::Arc;

use moc_protocol::methods::{
    InteractionAnswer, InteractionPayload, InteractionResolution, PendingInteraction,
    SessionInteractionReplyParams, SessionInteractionReplyResult, SessionUpdate, WorkflowDecision,
    WorkflowEvent,
};
use moc_protocol::{RpcError, RpcErrorCode};
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::events::SessionEventHub;
use crate::session::store::now_ms;

/// 交互等待端收到的最终结算结果。
#[derive(Debug, Clone)]
pub(crate) enum InteractionOutcome {
    Answered(InteractionAnswer),
    Dismissed,
    Cancelled,
    Unavailable(Option<String>),
}

struct PendingEntry {
    interaction: PendingInteraction,
    target_hub: Arc<SessionEventHub>,
    sender: Option<oneshot::Sender<InteractionOutcome>>,
    observer: Option<UnboundedSender<(bool, Instant)>>,
    workflow_request_id: Option<String>,
    workflow_run_id: Option<String>,
}

#[derive(Default)]
struct RegistryInner {
    pending: HashMap<String, PendingEntry>,
    /// `workflow approval.request_id -> interaction_id`，让 `session/workflow_approve` 共用同一原子结算。
    workflow_index: HashMap<String, String>,
}

/// Core 级统一交互协调表。
#[derive(Default)]
pub(crate) struct InteractionRegistry {
    inner: Mutex<RegistryInner>,
}

/// 等待端 `Drop` 守卫：确保 future 被取消、超时或 `select!` 另一分支胜出时立即撤销卡片并恢复时钟。
struct InteractionDropGuard {
    registry: Arc<InteractionRegistry>,
    interaction_id: String,
    armed: bool,
}

impl InteractionDropGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InteractionDropGuard {
    fn drop(&mut self) {
        if self.armed {
            self.registry
                .cancel_pending(&self.interaction_id, InteractionResolution::Cancelled);
        }
    }
}

impl InteractionRegistry {
    /// 登记一条待处理交互，向 `target_hub`（根会话）发布 `InteractionRequested`，
    /// 并阻塞等待结算或 `cancel` 取消。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request(
        self: &Arc<Self>,
        target_hub: Arc<SessionEventHub>,
        source_session_id: String,
        operation_id: String,
        payload: InteractionPayload,
        cancel: &CancellationToken,
        observer: Option<&UnboundedSender<(bool, Instant)>>,
    ) -> InteractionOutcome {
        let (interaction_id, mut rx, mut guard) = self.register(
            target_hub,
            source_session_id,
            operation_id,
            payload,
            observer.cloned(),
        );
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.cancel_pending(&interaction_id, InteractionResolution::Cancelled);
                InteractionOutcome::Cancelled
            }
            received = &mut rx => match received {
                Ok(outcome) => outcome,
                Err(_) => InteractionOutcome::Cancelled,
            }
        };
        guard.disarm();
        outcome
    }

    fn register(
        self: &Arc<Self>,
        target_hub: Arc<SessionEventHub>,
        source_session_id: String,
        operation_id: String,
        payload: InteractionPayload,
        observer: Option<UnboundedSender<(bool, Instant)>>,
    ) -> (
        String,
        oneshot::Receiver<InteractionOutcome>,
        InteractionDropGuard,
    ) {
        let interaction_id = format!("int_{}", crate::ids::entry_id());
        let (workflow_request_id, workflow_run_id) = match &payload {
            InteractionPayload::WorkflowApproval { approval } => (
                Some(approval.request_id.clone()),
                Some(approval.run_id.clone()),
            ),
            _ => (None, None),
        };
        let interaction = PendingInteraction {
            interaction_id: interaction_id.clone(),
            session_id: target_hub.session_id().to_owned(),
            source_session_id,
            operation_id: operation_id.clone(),
            created_at_ms: now_ms(),
            payload,
        };
        if let Some(obs) = &observer {
            let _ = obs.send((true, Instant::now()));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner.lock();
            if let Some(req_id) = &workflow_request_id {
                inner
                    .workflow_index
                    .insert(req_id.clone(), interaction_id.clone());
            }
            inner.pending.insert(
                interaction_id.clone(),
                PendingEntry {
                    interaction: interaction.clone(),
                    target_hub: Arc::clone(&target_hub),
                    sender: Some(tx),
                    observer,
                    workflow_request_id,
                    workflow_run_id,
                },
            );
        }
        target_hub.publish(
            Some(operation_id),
            SessionUpdate::InteractionRequested {
                interaction: Box::new(interaction),
            },
        );
        let guard = InteractionDropGuard {
            registry: Arc::clone(self),
            interaction_id: interaction_id.clone(),
            armed: true,
        };
        (interaction_id, rx, guard)
    }

    /// 该会话是否有待结算的 workflow 审批（启动、修订或 hole 增量审批）。
    pub(crate) fn has_pending_workflow_approval(&self, session_id: &str) -> bool {
        self.inner.lock().pending.values().any(|entry| {
            entry.workflow_request_id.is_some()
                && (entry.interaction.session_id == session_id
                    || entry.interaction.source_session_id == session_id)
        })
    }

    /// 原子结算 `session/interaction_reply`；多窗口并发回复时保证 first-writer-wins。
    pub(crate) fn reply(
        &self,
        params: SessionInteractionReplyParams,
    ) -> Result<SessionInteractionReplyResult, RpcError> {
        let settled = {
            let mut inner = self.inner.lock();
            let Some(entry) = inner.pending.get(&params.interaction_id) else {
                return Ok(SessionInteractionReplyResult {
                    settled: false,
                    already_settled: true,
                });
            };
            // 校验归属会话与操作 ID（主会话 ID 或发起子代理 ID 均视为归属匹配）。
            if entry.interaction.session_id != params.session_id
                && entry.interaction.source_session_id != params.session_id
            {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    "interaction does not belong to this session",
                ));
            }
            if let Some(op_id) = &params.operation_id
                && *op_id != entry.interaction.operation_id
            {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    "interaction does not belong to this operation",
                ));
            }
            validate_resolution(&entry.interaction.payload, &params.resolution)?;
            let entry = inner
                .pending
                .remove(&params.interaction_id)
                .expect("已确认待决项存在");
            if let Some(req_id) = &entry.workflow_request_id {
                inner.workflow_index.remove(req_id);
            }
            entry
        };

        finish_entry(settled, params.resolution);
        Ok(SessionInteractionReplyResult {
            settled: true,
            already_settled: false,
        })
    }

    /// `session/workflow_approve` 兼容入口：映射到同一待决交互原子结算。
    pub(crate) fn resolve_workflow(
        &self,
        session_id: &str,
        request_id: &str,
        decision: WorkflowDecision,
    ) -> Result<(), RpcError> {
        let entry = {
            let mut inner = self.inner.lock();
            let Some(interaction_id) = inner.workflow_index.get(request_id).cloned() else {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    moc_i18n::t!("core.err.workflow_approval_missing", id = request_id)
                        .into_owned(),
                ));
            };
            let Some(entry) = inner.pending.get(&interaction_id) else {
                inner.workflow_index.remove(request_id);
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    moc_i18n::t!("core.err.workflow_approval_missing", id = request_id)
                        .into_owned(),
                ));
            };
            if entry.interaction.session_id != session_id
                && entry.interaction.source_session_id != session_id
            {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    "workflow approval does not belong to this session",
                ));
            }
            inner.workflow_index.remove(request_id);
            inner
                .pending
                .remove(&interaction_id)
                .expect("已确认待决项存在")
        };
        finish_entry(
            entry,
            InteractionResolution::Answered {
                answer: InteractionAnswer::WorkflowApproval { decision },
            },
        );
        Ok(())
    }

    /// 撤销指定待决交互（由取消、超时、`Drop` 守卫或 workflow 停止调用）。
    pub(crate) fn cancel_pending(&self, interaction_id: &str, resolution: InteractionResolution) {
        let entry = {
            let mut inner = self.inner.lock();
            let Some(entry) = inner.pending.remove(interaction_id) else {
                return;
            };
            if let Some(req_id) = &entry.workflow_request_id {
                inner.workflow_index.remove(req_id);
            }
            entry
        };
        finish_entry(entry, resolution);
    }

    /// 撤销挂靠在指定会话上的全部待决交互（供卸载/关闭清理）。
    pub(crate) fn cancel_all_for_session(&self, session_id: &str) {
        let entries: Vec<PendingEntry> = {
            let mut inner = self.inner.lock();
            let ids: Vec<String> = inner
                .pending
                .iter()
                .filter(|(_, entry)| {
                    entry.interaction.session_id == session_id
                        || entry.interaction.source_session_id == session_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            let mut removed = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(entry) = inner.pending.remove(&id) {
                    if let Some(req_id) = &entry.workflow_request_id {
                        inner.workflow_index.remove(req_id);
                    }
                    removed.push(entry);
                }
            }
            removed
        };
        for entry in entries {
            finish_entry(entry, InteractionResolution::Cancelled);
        }
    }
}

fn validate_resolution(
    payload: &InteractionPayload,
    resolution: &InteractionResolution,
) -> Result<(), RpcError> {
    let InteractionResolution::Answered { answer } = resolution else {
        return Ok(());
    };
    match (payload, answer) {
        (InteractionPayload::Ask { .. }, InteractionAnswer::Ask { .. }) => Ok(()),
        (InteractionPayload::Permission { params }, InteractionAnswer::Permission { result }) => {
            if params
                .options
                .iter()
                .any(|option| option.id == result.option_id)
            {
                Ok(())
            } else {
                Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    format!("unknown permission option_id: {}", result.option_id),
                ))
            }
        }
        (
            InteractionPayload::WorkflowApproval { .. },
            InteractionAnswer::WorkflowApproval { .. },
        ) => Ok(()),
        _ => Err(RpcError::new(
            RpcErrorCode::InvalidParams.code(),
            "interaction answer kind does not match pending interaction payload",
        )),
    }
}

fn finish_entry(mut entry: PendingEntry, resolution: InteractionResolution) {
    if let Some(observer) = entry.observer.take() {
        let _ = observer.send((false, Instant::now()));
    }
    let outcome = match &resolution {
        InteractionResolution::Answered { answer } => InteractionOutcome::Answered(answer.clone()),
        InteractionResolution::Dismissed => InteractionOutcome::Dismissed,
        InteractionResolution::Cancelled => InteractionOutcome::Cancelled,
        InteractionResolution::Unavailable { reason } => {
            InteractionOutcome::Unavailable(reason.clone())
        }
    };
    if let Some(sender) = entry.sender.take() {
        let _ = sender.send(outcome);
    }
    // 先发统一交互结算，若是 workflow 审批则同步发 WorkflowEvent::ApprovalResolved 保持面板一致。
    let op_id = entry.interaction.operation_id.clone();
    entry.target_hub.publish(
        Some(op_id.clone()),
        SessionUpdate::InteractionResolved {
            interaction_id: entry.interaction.interaction_id,
            source_session_id: entry.interaction.source_session_id,
            operation_id: op_id.clone(),
            resolution: resolution.clone(),
        },
    );
    if let Some(request_id) = entry.workflow_request_id {
        let (approved, feedback) = match resolution {
            InteractionResolution::Answered {
                answer: InteractionAnswer::WorkflowApproval { decision },
            } => match decision {
                WorkflowDecision::Approve { .. } => (true, None),
                WorkflowDecision::Reject { feedback } => (false, feedback),
            },
            _ => (false, None),
        };
        entry.target_hub.publish(
            Some(op_id),
            SessionUpdate::Workflow {
                run_id: entry.workflow_run_id.unwrap_or_default(),
                event: WorkflowEvent::ApprovalResolved {
                    request_id,
                    approved,
                    feedback,
                },
            },
        );
    }
}
