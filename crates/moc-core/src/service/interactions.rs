//! Core 统一用户交互协调器：托管 ask、权限确认、浏览器人工暂停与 MCP 输入。
//!
//! 关键不变量：
//! - 所有交互通过 `InteractionRequested` 进入根会话事件流与 `PendingInteraction` 投影；
//!   子代理发起的交互自动上浮到其 `root_session_id`，确保只附着主会话的前端能看到并结算。
//! - 所有结算通过 `session/interaction_reply`
//!   走原子 first-writer-wins，多窗口并发点击只结算一次。
//! - 等待 future 持有 `Drop` 守卫：在 `tokio::select!` 竞争胜出（如浏览器暂停由用户手动归还控制权）、
//!   超时或任务取消时自动清理待决槽并广播 `InteractionResolved(Cancelled)`，绝不残留僵尸卡片。
//! - 进入与离开交互等待时自动通知 PTC `ExecutionClock` 观察器，避免用户思考耗时触发脚本超时。

use std::collections::HashMap;
use std::sync::Arc;

use moc_protocol::methods::{
    InteractionAnswer, InteractionPayload, InteractionResolution, PendingInteraction,
    SessionInteractionReplyParams, SessionInteractionReplyResult, SessionUpdate,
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

/// 内部结算约束，不信任调用者传回的前端名称、展示字段或合并能力。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reviewer {
    Standard,
    Personal,
}

impl super::CoreInner {
    /// 只用于选择受信任前端的交互形态，不是身份认证。
    pub(crate) fn personal_control(&self, root: &SessionEventHub, required: Option<u64>) -> bool {
        let online = root.active_control_connections();
        let capabilities = self.capabilities.read();
        let clients = self.clients.read();
        online.into_iter().any(|id| {
            required.is_none_or(|wanted| id == wanted)
                && capabilities
                    .get(&id)
                    .is_some_and(|caps| caps.permission_requests)
                && clients.get(&id).is_some_and(|client| {
                    matches!(
                        (client.name.as_str(), client.frontend.as_str()),
                        ("moc-tui", "tui") | ("moc-web", "webui")
                    )
                })
        })
    }
}
struct PendingEntry {
    reviewer: Reviewer,
    interaction: PendingInteraction,
    target_hub: Arc<SessionEventHub>,
    sender: Option<oneshot::Sender<InteractionOutcome>>,
    observer: Option<UnboundedSender<(bool, Instant)>>,
}

#[derive(Default)]
struct RegistryInner {
    pending: HashMap<String, PendingEntry>,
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
        reviewer: Reviewer,
        cancel: &CancellationToken,
        observer: Option<&UnboundedSender<(bool, Instant)>>,
    ) -> InteractionOutcome {
        let (interaction_id, mut rx, mut guard) = self.register(
            target_hub,
            source_session_id,
            operation_id,
            payload,
            reviewer,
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
        reviewer: Reviewer,
        observer: Option<UnboundedSender<(bool, Instant)>>,
    ) -> (
        String,
        oneshot::Receiver<InteractionOutcome>,
        InteractionDropGuard,
    ) {
        let interaction_id = format!("int_{}", crate::ids::entry_id());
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
            inner.pending.insert(
                interaction_id.clone(),
                PendingEntry {
                    interaction: interaction.clone(),
                    reviewer,
                    target_hub: Arc::clone(&target_hub),
                    sender: Some(tx),
                    observer,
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

    /// 原子结算 `session/interaction_reply`；多窗口并发回复时保证 first-writer-wins。
    pub(crate) fn reply(
        &self,
        core: &super::CoreInner,
        connection_id: u64,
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
            // 必须在取走槽位之前核对实际根会话，包括拒绝、取消和不可用答复。
            if entry.reviewer == Reviewer::Personal
                && !core.personal_control(&entry.target_hub, Some(connection_id))
            {
                return Err(RpcError::new(
                    RpcErrorCode::SessionLocked.code(),
                    "This permission requires a live TUI or WebUI controller",
                ));
            }
            validate_resolution(&entry.interaction.payload, &params.resolution)?;
            inner
                .pending
                .remove(&params.interaction_id)
                .expect("已确认待决项存在")
        };

        finish_entry(settled, params.resolution);
        Ok(SessionInteractionReplyResult {
            settled: true,
            already_settled: false,
        })
    }

    /// 撤销指定待决交互（由取消、超时、`Drop` 守卫调用）。
    pub(crate) fn cancel_pending(&self, interaction_id: &str, resolution: InteractionResolution) {
        let entry = {
            let mut inner = self.inner.lock();
            let Some(entry) = inner.pending.remove(interaction_id) else {
                return;
            };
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
                .any(|option| option.matches_id(&result.option_id))
            {
                Ok(())
            } else {
                Err(RpcError::new(
                    RpcErrorCode::InvalidParams.code(),
                    format!("unknown permission option_id: {}", result.option_id),
                ))
            }
        }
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
    let op_id = entry.interaction.operation_id.clone();
    entry.target_hub.publish(
        Some(op_id.clone()),
        SessionUpdate::InteractionResolved {
            interaction_id: entry.interaction.interaction_id,
            source_session_id: entry.interaction.source_session_id,
            operation_id: op_id,
            resolution,
        },
    );
}
