//! 由内核直接管理的单轮子会话，交付物不进入普通代理信箱。
use super::lifecycle;
use crate::service::{CoreInner, operation::OperationContext, to_rpc};
use crate::session::{
    entries::{DeliveryRoute, Entry, TurnCommit, UserInput},
    state::SessionState,
    stored::StoredEntry,
};
use moc_protocol::{PromptResult, RpcError, SessionInfo};
use std::sync::Arc;

pub(crate) fn managed(preset: Option<&str>) -> bool {
    super::boost::managed(preset)
        || matches!(preset, Some(super::turbo::ROLE | super::planning::ROLE))
}

/// 以根会话的媒体边界投影原始用户输入，保留正文，不重新解析附件或技能。
pub(crate) fn project_input(state: &SessionState, index: usize) -> moc_llm::Message {
    let mut message = state.transcript[index].message.clone();
    if index < state.media_start {
        crate::compact::images::omit_media(&mut message);
    }
    message
}

fn invalid() -> RpcError {
    crate::service::invalid_params("Invalid managed helper delivery")
}

pub(crate) async fn run(
    inner: &Arc<CoreInner>,
    op: &OperationContext,
    info: &SessionInfo,
    lock: tokio::sync::OwnedMutexGuard<()>,
    input: Option<moc_llm::Message>,
) -> Result<PromptResult, RpcError> {
    let (finished, done) = tokio::sync::oneshot::channel();
    lifecycle::launch(
        inner.clone(),
        op.capabilities.clone(),
        info,
        Some(lock),
        lifecycle::Turn::Managed {
            input,
            cancel: op.cancel.child_token(),
            finished,
        },
    )
    .await
    .map_err(to_rpc)?;
    done.await
        .map_err(|_| to_rpc(crate::CoreError::Cancelled))?
}

/// 只接受与本棒唯一输入绑定、已封存且本地交付的候选。
pub(crate) fn receipt(
    state: &SessionState,
) -> Result<Option<(&str, &crate::agents::Yielded)>, RpcError> {
    let mut input = None;
    let mut delivery = None;
    for (index, entry) in state.entries.iter().enumerate() {
        match entry {
            StoredEntry::Message {
                entry, user_input, ..
            } if entry.is_plain_user() => {
                if input.is_some() || !matches!(user_input, Some(UserInput::Generated)) {
                    return Err(invalid());
                }
                input = Some(&entry.id);
            }
            StoredEntry::Other(log) => match log.as_ref() {
                Entry::AgentYield {
                    candidate: Some(key),
                    report,
                    result: Some(result),
                    ..
                } => {
                    let candidate = state.entries[..index]
                        .iter()
                        .rev()
                        .find(|e| e.id() == key)
                        .ok_or_else(invalid)?;
                    let Some(TurnCommit::Candidate {
                        input: source,
                        yielded: Some(value),
                        route: Some(DeliveryRoute::Local),
                        ..
                    }) = candidate.turn()
                    else {
                        return Err(invalid());
                    };
                    if delivery.is_some()
                        || input != Some(source)
                        || &value.report != report
                        || value.result.as_ref() != Some(result)
                        || report.trim().is_empty()
                    {
                        return Err(invalid());
                    }
                    delivery = Some((key.as_str(), value));
                }
                Entry::AgentYield { .. } | Entry::ResetBoundary { .. } => return Err(invalid()),
                _ => {}
            },
            _ => {}
        }
    }
    Ok(delivery)
}
