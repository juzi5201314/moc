//! 收件和写入共用 gate；先保存载荷和清单再回执。消息在根模型明确处理前一直阻止选择。
use super::{
    Result, error, load, persist,
    task::{Live, Receipt, Runtime, Task},
};
use crate::service::management::{PendingSteering, Steering};
use crate::session::{SessionRecord, state::SessionState};
use moc_llm::{ContentPart, Message};
use std::path::PathBuf;

impl Task {
    fn project_inputs(&self, state: &SessionState, validate: bool) -> Result<Vec<Message>> {
        let mut entries = state.transcript.iter().enumerate();
        let followups = self.receipts.iter().filter(|r| {
            r.delivered
                && !r.withdrawn
                && (validate || r.decision.as_ref().is_some_and(|d| !d.is_empty()))
        });
        std::iter::once(&self.summary.task_id)
            .chain(followups.map(|r| &r.entry))
            .map(|id| {
                let (i, _) = entries
                    .find(|(_, e)| e.id == *id)
                    .ok_or_else(|| error("任务输入缺少会话记录"))?;
                Ok(crate::agents::managed::project_input(state, i))
            })
            .collect()
    }

    pub async fn helper_parts(&self, ctx: &crate::tools::ToolCtx) -> Result<Vec<ContentPart>> {
        let state = ctx.state.lock().await;
        let mut parts = Vec::new();
        for message in self.project_inputs(&state, false)? {
            parts.extend(message.content.iter().cloned());
        }
        Ok(parts)
    }
}

impl Live {
    fn payload(&self, entry: &str) -> PathBuf {
        self.store.dir.join(format!("input-{entry}.json"))
    }

    fn input(&self, entry: &str) -> Result<Message> {
        if !entry
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(error("无效的消息编号"));
        }
        load(&self.payload(entry))
    }

    pub async fn validate_inputs(
        &self,
        config: &crate::ResolvedConfig,
        record: &SessionRecord,
    ) -> Result<()> {
        let messages = {
            let state = record.state.lock().await;
            self.task.project_inputs(&state, true)?
        };
        // 未追加的收件仍以检查点为准；已投递的附件只校验当前模型能看到的部分。
        let pending = self
            .task
            .receipts
            .iter()
            .filter(|r| !r.withdrawn && !r.delivered)
            .map(|r| self.input(&r.entry));
        for message in messages.into_iter().map(Ok).chain(pending) {
            let message = message?;
            for name in std::iter::once(&self.task.parent).chain(&self.task.pool) {
                crate::service::prompt::boost::compatible(
                    &message,
                    config.resolve_model(name)?.capabilities,
                )
                .map_err(|e| error(e.message))?;
            }
            for part in message.content.iter() {
                if let moc_llm::ContentPart::Media(media) = part {
                    let current =
                        moc_llm::media::local(std::path::Path::new(&media.path), media.size)
                            .await
                            .map_err(error)?;
                    if current.sha256 != media.sha256 {
                        return Err(error("媒体附件已变化"));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn accept(&mut self, pending: &PendingSteering) -> Result<()> {
        self.validate(&pending.operation_id)?;
        if self
            .task
            .receipts
            .last()
            .is_some_and(|r| r.id >= pending.id)
        {
            return Err(error("补充序号已失效"));
        }
        persist(&self.payload(&pending.entry_id), &pending.message)?;
        self.task.receipts.push(Receipt {
            id: pending.id,
            entry: pending.entry_id.clone(),
            delivered: false,
            decision: None,
            withdrawn: false,
        });
        self.inbox_checkpoint()
    }

    fn inbox_checkpoint(&mut self) -> Result<()> {
        self.flush()?;
        self.op.emit(moc_protocol::SessionUpdate::TurboChanged {
            turbo: self.task.summary.clone(),
        });
        Ok(())
    }
    pub fn restore(&self, steering: &mut Steering) -> Result<()> {
        for receipt in &self.task.receipts {
            steering.next_id = steering.next_id.max(receipt.id);
            if receipt.withdrawn || receipt.delivered || receipt.decision.is_some() {
                continue;
            }
            steering.messages.push_back(PendingSteering {
                original: None,
                entry_id: receipt.entry.clone(),
                id: receipt.id,
                message: self.input(&receipt.entry)?,
                operation_id: self.op.operation_id.clone(),
            });
        }
        Ok(())
    }
}

impl Runtime {
    pub(crate) async fn accept(&self, pending: &PendingSteering) -> Result<bool> {
        let mut gate = self.gate.lock().await;
        if let Some(live) = gate.as_mut() {
            if live.validate(&pending.operation_id).is_err() {
                return Ok(false);
            }
            live.accept(pending)?;
            self.wake.notify_one();
        }
        Ok(true)
    }

    pub(crate) async fn withdraw(&self, pending: &PendingSteering) -> Result<()> {
        if let Some(live) = self.gate.lock().await.as_mut() {
            live.validate(&pending.operation_id)?;
            let r = live
                .task
                .receipts
                .iter_mut()
                .find(|r| r.entry == pending.entry_id && !r.delivered)
                .ok_or_else(|| error("补充已投递"))?;
            r.withdrawn = true;
            live.inbox_checkpoint()?;
            self.wake.notify_one();
        }
        Ok(())
    }

    pub(crate) async fn delivered(&self, entry: &str) -> Result<()> {
        if let Some(live) = self.gate.lock().await.as_mut() {
            let receipt = live
                .task
                .receipts
                .iter_mut()
                .find(|r| r.entry == entry)
                .ok_or_else(|| error("补充记录丢失"))?;
            if receipt.withdrawn || live.fault {
                return Err(error("补充状态不明"));
            }
            receipt.delivered = true;
            live.inbox_checkpoint()?;
        }
        Ok(())
    }
}
/// 队列的 last_steer 可能落后一次追加。只允许清单内、内容一致的根任务输入修正这个窗口。
pub(crate) async fn retry_tail(record: &SessionRecord) -> Result<Option<(String, String)>> {
    if !record.state.lock().await.turbo_active() {
        return Ok(None);
    }
    let Some((task, store)) = super::task::Task::read(record).await? else {
        return Err(error("任务检查点丢失"));
    };
    let state = record.state.lock().await;
    let mut tail = task.summary.task_id.clone();
    for receipt in task.receipts.iter().filter(|r| !r.withdrawn) {
        let Some(entry) = state.transcript.iter().find(|e| e.id == receipt.entry) else {
            if receipt.delivered {
                return Err(error("补充消息缺少会话记录"));
            }
            break;
        };
        let message: Message = load(&store.dir.join(format!("input-{}.json", receipt.entry)))?;
        if message != entry.message {
            return Err(error("补充消息与任务检查点不符"));
        }
        tail = receipt.entry.clone();
    }
    Ok(Some((task.summary.task_id, tail)))
}

pub(crate) async fn already_appended(
    record: &SessionRecord,
    pending: &PendingSteering,
) -> Result<bool> {
    let state = record.state.lock().await;
    if let Some(entry) = state.transcript.iter().find(|e| e.id == pending.entry_id) {
        if entry.message != pending.message {
            return Err(error("补充消息的内容与会话不符"));
        }
        return Ok(true);
    }
    Ok(false)
}
