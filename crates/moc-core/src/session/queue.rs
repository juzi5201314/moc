//! 会话私有待发队列。清单是提交点；载荷不可变，转写和清单之间用预留用户条目 ID 对账。
//! 所有变更都在 SessionRecord::lease_gate 内，由持有实际写租约的任务执行。
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use moc_protocol::{
    BashCommand, InputPart, PromptMode, QueueItem, QueuePause, QueuePrompt, QueueReceipt,
    QueueSnapshot,
};
use serde::{Deserialize, Serialize};

use super::{SessionRecord, entries::Entry};
use crate::CoreError;

const MAX_ITEMS: usize = 50;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_RECEIPTS: usize = 256;
const MANIFEST: &str = "manifest.json";

/// 分支以输入条目的直接父节点锚定。重试只能换操作，不改变提示来源或单次权限。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    pub operation_id: String,
    pub entry_id: String,
    pub parent_id: String,
    #[serde(default)]
    pub last_steer: Option<String>,
    pub mode: Option<PromptMode>,
    pub plan_id: Option<String>,
    pub review_id: Option<String>,
    pub awaiting_execution: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Claim {
    pub operation_id: String,
    pub item_id: String,
    /// 临时 Shell 不追加提示，不能按用户消息恢复。
    pub entry_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Item {
    #[serde(default)]
    pub review_origin: bool,
    pub info: QueueItem,
    pub preview: String,
    pub bytes: usize,
    checksum: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub result: QueueReceipt,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub version: u64,
    pub items: Vec<Item>,
    pub waiting: Option<Task>,
    pub paused: Option<QueuePause>,
    pub claim: Option<Claim>,
    pub receipts: VecDeque<Receipt>,
}

/// RPC 被取消时，已开始的同步写不能取消。后续持锁者必须先等它结束，
/// 否则卸载或删除可能与最后一次原子替换交错。
#[derive(Default)]
pub(crate) struct LeaseGate(tokio::sync::Mutex<QueueState>);

impl LeaseGate {
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, QueueState> {
        let mut state = self.0.lock().await;
        if let Some(pending) = state.pending_write.as_mut() {
            let _ = pending.await;
            state.pending_write = None;
        }
        state
    }

    pub fn try_lock(&self) -> Result<tokio::sync::MutexGuard<'_, QueueState>, ()> {
        let mut state = self.0.try_lock().map_err(|_| ())?;
        if let Some(pending) = state.pending_write.as_mut() {
            if matches!(
                pending.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ) {
                return Err(());
            }
            state.pending_write = None;
        }
        Ok(state)
    }
}

/// 迟到入队需要原操作的完成证明；独立压缩没有可重试的用户条目。
pub(crate) enum Completed {
    Prompt(Task),
    Compact(String),
}

impl Completed {
    pub fn operation_id(&self) -> &str {
        match self {
            Self::Prompt(task) => &task.operation_id,
            Self::Compact(id) => id,
        }
    }
}
/// 只在本次写租约期间有效。完成证明和主动中断授权绝不从磁盘恢复。
#[derive(Default)]
pub(crate) struct QueueState {
    pub disk: Manifest,
    pub current: Option<Task>,
    /// 手动 Bash 没有可用作恢复凭证的用户条目，只在当前租约内允许命令接续。
    pub direct_shell: Option<String>,
    /// 无前置提示的压缩只接续本次操作期间新建的队列。
    pub compact: Option<String>,
    pub completed: Option<Completed>,
    pub interrupt: Option<(String, String)>,
    pub shells: Vec<(String, BashCommand)>,
    pub fault: bool,
    pending_write: Option<tokio::sync::oneshot::Receiver<()>>,
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
}

impl Manifest {
    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            version: self.version,
            items: self.items.iter().map(|item| item.info.clone()).collect(),
            paused: self.paused,
            submitting: self.claim.as_ref().map(|claim| claim.item_id.clone()),
            submitting_entry_id: self.claim.as_ref().and_then(|claim| claim.entry_id.clone()),
        }
    }

    pub fn remember(&mut self, receipt: Receipt) {
        if self.receipts.len() >= MAX_RECEIPTS {
            self.receipts.pop_front();
        }
        self.receipts.push_back(receipt);
    }

    pub fn add(
        &mut self,
        prompt: Option<&QueuePrompt>,
    ) -> Result<(String, Option<Vec<u8>>), CoreError> {
        let payload = prompt
            .map(serde_json::to_vec)
            .transpose()
            .map_err(invalid)?;
        let bytes = payload.as_ref().map_or(0, Vec::len);
        // 为 Get 的返回封套和 50 项轻量投影预留空间。
        if self.items.len() >= MAX_ITEMS
            || bytes > moc_protocol::DEFAULT_MAX_FRAME_BYTES - 16384
            || self.items.iter().map(|i| i.bytes).sum::<usize>() + bytes > MAX_BYTES
        {
            return Err(CoreError::Session(
                moc_i18n::t!("core.err.queue_full").into_owned(),
            ));
        }
        let id = uuid::Uuid::now_v7().simple().to_string();
        let preview = prompt
            .map(|p| {
                p.input
                    .iter()
                    .map(|part| match part {
                        InputPart::Text { text } => text.as_str(),
                        InputPart::Image { .. } => "[Image]",
                        InputPart::File { name, .. } => name.as_str(),
                    })
                    .flat_map(|s| s.chars().chain(std::iter::once(' ')))
                    .take(160)
                    .collect::<String>()
            })
            .unwrap_or_default();
        self.items.push(Item {
            review_origin: false,
            info: QueueItem {
                item_id: id.clone(),
                mode: prompt.and_then(|p| p.mode),
                shell: prompt.is_none(),
            },
            preview: preview.trim().to_owned(),
            bytes,
            checksum: payload.as_deref().map(digest).unwrap_or_default(),
        });
        Ok((id, payload))
    }

    pub fn consume(&mut self, task: Task) {
        let head = self.items.remove(0);
        for receipt in &mut self.receipts {
            if receipt.result.item_id == head.info.item_id {
                receipt.result.entry_id = Some(task.entry_id.clone());
            }
        }
        self.claim = None;
        self.paused = None;
        // 即使它是最后一条，重试仍须遵守该项的单次只读模式。
        self.waiting = (!self.items.is_empty() || task.mode.is_some()).then_some(task);
    }

    pub fn pause(&mut self, why: QueuePause) {
        self.paused = (!self.items.is_empty()).then_some(why);
    }

    pub async fn read(record: &SessionRecord) -> Result<Self, CoreError> {
        let path = record.paths.sidecar.join("queue").join(MANIFEST);
        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let disk: Self = serde_json::from_slice(&bytes).map_err(invalid)?;
        if disk.version == u64::MAX
            || disk.items.len() > MAX_ITEMS
            || disk.receipts.len() > MAX_RECEIPTS
            || disk
                .items
                .iter()
                .try_fold(0usize, |sum, i| sum.checked_add(i.bytes))
                .is_none_or(|sum| sum > MAX_BYTES)
            || disk
                .items
                .iter()
                .any(|i| i.bytes > MAX_BYTES || !valid_id(&i.info.item_id))
            || disk.claim.as_ref().is_some_and(|c| {
                disk.items.first().is_none_or(|i| {
                    i.info.item_id != c.item_id || i.info.shell == c.entry_id.is_some()
                })
            })
        {
            return Err(invalid("待发队列清单损坏"));
        }
        Ok(disk)
    }

    pub async fn prompt(
        &self,
        record: &SessionRecord,
        item_id: &str,
    ) -> Result<QueuePrompt, CoreError> {
        let item = self
            .items
            .iter()
            .find(|i| i.info.item_id == item_id && !i.info.shell)
            .ok_or_else(|| invalid("找不到待发提示"))?;
        let path = record.paths.sidecar.join("queue").join(item_id);
        let bytes = tokio::fs::read(path).await?;
        if bytes.len() != item.bytes || digest(&bytes) != item.checksum {
            return Err(invalid("待发提示载荷损坏"));
        }
        let prompt: QueuePrompt = serde_json::from_slice(&bytes).map_err(invalid)?;
        if prompt.mode != item.info.mode {
            return Err(invalid("待发提示模式不匹配"));
        }
        Ok(prompt)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn invalid(error: impl std::fmt::Display) -> CoreError {
    CoreError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        error.to_string(),
    ))
}

fn replace(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

impl QueueState {
    pub fn snapshot(&self) -> QueueSnapshot {
        let mut snapshot = self.disk.snapshot();
        if self.fault {
            snapshot.paused = Some(QueuePause::Storage);
        }
        snapshot
    }

    /// 只读附着不修复、不获取租约。磁盘上的运行态一律按中断投影。
    pub async fn observe(record: &SessionRecord) -> Result<Manifest, CoreError> {
        let mut disk = Manifest::read(record).await?;
        if disk.items.first().is_some_and(|i| i.info.shell) {
            disk.pause(QueuePause::MissingShell);
        } else if disk.paused.is_none() {
            disk.pause(QueuePause::Interrupted);
        }
        Ok(disk)
    }

    /// 必须在转写残尾修复之后、开放新租约之前执行，即使转写本身没有变动。
    pub(super) async fn reload(
        &mut self,
        record: &SessionRecord,
        lease: Arc<super::lock::SessionLockGuard>,
    ) -> Result<(), CoreError> {
        *self = Self::default();
        self.disk = Manifest::read(record).await?;
        let mut next = self.disk.clone();
        if let Some(claim) = next.claim.take()
            && let Some(id) = claim.entry_id
        {
            let state = record.state.lock().await;
            if let Some(entry) = state.entries.iter().find(|e| e.id() == id) {
                let entry = entry.to_entry();
                if !matches!(&entry, Entry::Message { message, user_input: Some(_), .. } if message.role == moc_llm::Role::User)
                {
                    return Err(invalid("在途条目不是用户提示"));
                }
                next.consume(Task {
                    entry_id: id,
                    operation_id: claim.operation_id,
                    parent_id: entry.parent_id().unwrap_or_default().to_owned(),
                    last_steer: None,
                    mode: next.items[0].info.mode,
                    plan_id: None,
                    review_id: None,
                    awaiting_execution: false,
                });
            }
        }
        if next.items.first().is_some_and(|i| i.info.shell) {
            next.pause(QueuePause::MissingShell);
        } else if next.paused.is_none() {
            next.pause(QueuePause::Interrupted);
        }
        if self.disk.claim.is_some() || self.disk.paused != next.paused {
            self.commit(record, lease, next, None).await?;
        }
        Ok(())
    }

    /// 调用方持有生命周期门闩。同步写入放在阻塞线程；即使调用任务退出，内核锁也活到提交结束。
    pub async fn publish(
        &mut self,
        record: &SessionRecord,
        next: Manifest,
        payload: Option<(String, Vec<u8>)>,
    ) -> Result<(), CoreError> {
        let lease = record
            .write_lease()
            .ok_or_else(|| invalid("会话写租约已释放"))?;
        self.commit(record, lease, next, payload).await
    }

    async fn commit(
        &mut self,
        record: &SessionRecord,
        lease: Arc<super::lock::SessionLockGuard>,
        mut next: Manifest,
        payload: Option<(String, Vec<u8>)>,
    ) -> Result<(), CoreError> {
        if self.fault || !record.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(invalid("会话或队列已失效"));
        }
        next.version = self
            .disk
            .version
            .checked_add(1)
            .ok_or_else(|| invalid("队列版本溢出"))?;
        let dir = record.paths.sidecar.join("queue");
        let retired: Vec<_> = self
            .disk
            .items
            .iter()
            .filter(|old| {
                !old.info.shell
                    && !next
                        .items
                        .iter()
                        .any(|i| i.info.item_id == old.info.item_id)
            })
            .map(|i| i.info.item_id.clone())
            .collect();
        let bytes = serde_json::to_vec(&next).map_err(invalid)?;
        let (writing, pending) = tokio::sync::oneshot::channel();
        self.pending_write = Some(pending);
        // 若原子替换后目录同步失败，不能再以旧版本覆盖磁盘，须等重新取租约后核对。
        self.fault = true;
        let result = moc_shared::task::spawn_blocking(move || -> io::Result<()> {
            let _writing = writing;
            let _lease = lease;
            fs::create_dir_all(&dir)?;
            #[cfg(unix)]
            fs::File::open(dir.parent().expect("队列位于会话目录内"))?.sync_all()?;
            if let Some((id, data)) = payload {
                debug_assert!(valid_id(&id));
                replace(&dir, &id, &data)?;
            }
            replace(&dir, MANIFEST, &bytes)?;
            for id in retired {
                let _ = fs::remove_file(dir.join(id));
            }
            Ok(())
        })
        .await;
        self.pending_write = None;
        result.map_err(invalid)??;
        self.shells
            .retain(|(id, _)| next.items.iter().any(|i| &i.info.item_id == id));
        self.disk = next;
        self.fault = false;
        Ok(())
    }
}
