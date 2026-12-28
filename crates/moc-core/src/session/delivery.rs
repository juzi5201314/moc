//! 子回合终结、父日志收件、模型提醒分别回放。索引只指向当前分支的原始日志。
use super::entries::{DeliveryRoute, Entry, EntryPayload, PendingInput, TurnCommit};
use crate::CoreError;
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(crate) struct Outstanding {
    pub candidate: String,
    pub index: usize,
    pub route: DeliveryRoute,
    pub sealed: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DeliveryState {
    /// 通常在同一次收尾即清空；父会话被另一实例占用时可积累多轮，按完成顺序补投。
    pub outbox: Vec<Outstanding>,
    pub unanswered: Vec<PendingInput>,
    pub receipts: HashSet<String>,
    pub notices: Vec<(String, String)>,
}

impl DeliveryState {
    pub fn apply(&mut self, entry: &Entry, index: usize) {
        match entry {
            Entry::Message { id, turn, .. } => {
                self.unanswered.retain(|m| m.id != *id);
                match turn.as_deref() {
                    Some(TurnCommit::Candidate { route, pending, .. }) => {
                        self.unanswered.clone_from(pending);
                        if let Some(route) = route {
                            self.outbox.push(Outstanding {
                                candidate: id.clone(),
                                index,
                                route: *route,
                                sealed: false,
                            });
                        }
                    }
                    Some(TurnCommit::Receipt { key, notice }) => {
                        if self.receipts.insert(key.clone())
                            && let Some(text) = notice
                        {
                            self.notices.push((key.clone(), text.clone()));
                        }
                    }
                    Some(TurnCommit::Notifications { keys }) => {
                        let consumed: HashSet<_> = keys.iter().collect();
                        self.notices.retain(|(key, _)| !consumed.contains(key));
                    }
                    _ => {}
                }
            }
            Entry::AgentYield {
                candidate: Some(key),
                ..
            }
            | Entry::AgentDelivery {
                candidate: key,
                acknowledged: false,
                ..
            } => {
                self.outbox.retain_mut(|item| {
                    if item.candidate != *key {
                        return true;
                    }
                    item.sealed = true;
                    item.route == DeliveryRoute::Parent
                });
            }
            Entry::AgentDelivery {
                candidate,
                acknowledged: true,
                ..
            } => {
                self.outbox.retain(|item| item.candidate != *candidate);
            }
            Entry::ResetBoundary { .. } => self.unanswered.clear(),
            _ => {}
        }
    }

    /// 在写租约和 append_lock 内校验；仅第一次追加能产生前端事件。
    pub fn should_write(
        &self,
        payload: &EntryPayload,
        turn: Option<&TurnCommit>,
    ) -> Result<bool, CoreError> {
        Ok(match (payload, turn) {
            (EntryPayload::AgentResult { meta, .. }, Some(TurnCommit::Receipt { key, .. })) => {
                if key
                    .split_once(':')
                    .is_none_or(|(agent, _)| agent != meta.agent_id)
                {
                    return Err(CoreError::Session("子代理交付编号不匹配".into()));
                }
                !self.receipts.contains(key)
            }
            (
                EntryPayload::AgentYield {
                    candidate: Some(key),
                    ..
                },
                _,
            )
            | (
                EntryPayload::AgentDelivery {
                    candidate: key,
                    acknowledged: false,
                },
                _,
            ) => self
                .outbox
                .iter()
                .any(|item| item.candidate == *key && !item.sealed),
            (
                EntryPayload::AgentDelivery {
                    candidate,
                    acknowledged: true,
                },
                _,
            ) => self
                .outbox
                .iter()
                .any(|item| item.candidate == *candidate && item.sealed),
            _ => true,
        })
    }
}
