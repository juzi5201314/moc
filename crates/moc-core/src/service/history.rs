//! 完整历史页的冻结传输；大 JSON 写入私有临时文件，线上每块大小固定。
use moc_i18n::t;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use moc_protocol::methods::{
    SessionAttachSnapshotPayload, SessionHistoryParams, SessionHistoryResult, SessionSnapshot,
};
use moc_protocol::{AgentService, RequestContext, RpcError, RpcErrorCode};

use super::{Core, CoreInner};

const INLINE: usize = 1024 * 1024;
const CHUNK: usize = 1024 * 1024;
const MIN_CHUNK: usize = 64 * 1024;
const MAX_CHUNK: usize = 4 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(300);

fn resolve_chunk_size(max_bytes: Option<u32>) -> usize {
    max_bytes
        .map(|bytes| (bytes as usize).clamp(MIN_CHUNK, MAX_CHUNK))
        .unwrap_or(CHUNK)
}

const MAX_TRANSFERS: usize = 8;

pub(crate) struct Transfers {
    // 完整 UUID 标识冻结结果，连接号隔离读取权限。
    entries: HashMap<(u64, String), Arc<parking_lot::Mutex<Transfer>>>,
    connections: HashSet<u64>,
    slots: Arc<tokio::sync::Semaphore>,
}
impl Default for Transfers {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            connections: HashSet::new(),
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_TRANSFERS)),
        }
    }
}
struct Transfer {
    owner: Option<(String, std::sync::Weak<crate::session::SessionRecord>)>,
    file: File,
    len: u64,
    touched: Instant,
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Transfers {
    fn get(
        &self,
        connection: u64,
        id: &str,
    ) -> Result<Arc<parking_lot::Mutex<Transfer>>, RpcError> {
        self.entries
            .get(&(connection, id.to_owned()))
            .cloned()
            .ok_or_else(|| invalid(&t!("core.history.closed")))
    }
    fn close(&mut self, connection: u64, id: String) {
        self.entries.remove(&(connection, id));
    }
    pub(crate) fn remove_connection(&mut self, connection: u64) {
        self.entries.retain(|(owner, _), _| *owner != connection);
        self.connections.remove(&connection);
    }
}

/// 小页只使用最多 INLINE 字节的暂存区；溢出后转移到文件，不先创建完整 JSON Vec。
#[derive(Default)]
struct Spool {
    memory: Vec<u8>,
    file: Option<File>,
    len: u64,
}
impl Write for Spool {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.file.is_none() && self.memory.len().saturating_add(bytes.len()) > INLINE {
            let mut file = tempfile::tempfile()?;
            file.write_all(&self.memory)?;
            self.memory = Vec::new();
            self.file = Some(file);
        }
        if let Some(file) = &mut self.file {
            file.write_all(bytes)?;
        } else {
            self.memory.extend_from_slice(bytes);
        }
        self.len += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

enum Frozen {
    Inline(Vec<u8>),
    File(Transfer),
}

fn freeze<T: serde::Serialize>(value: &T) -> Result<Frozen, RpcError> {
    let mut writer = std::io::BufWriter::new(Spool::default());
    serde_json::to_writer(&mut writer, value).map_err(io_error)?;
    let spool = writer.into_inner().map_err(io_error)?;
    Ok(match spool.file {
        None => Frozen::Inline(spool.memory),
        Some(file) => Frozen::File(Transfer {
            owner: None,
            file,
            len: spool.len,
            touched: Instant::now(),
            slot: None,
        }),
    })
}

/// 保留冻结时写出的 JSON；RawValue 校验格式后可直接嵌进响应，不再构造消息对象树。
pub(super) fn inline_json(
    _: SessionSnapshot,
    bytes: Vec<u8>,
) -> Result<Box<serde_json::value::RawValue>, RpcError> {
    serde_json::value::RawValue::from_string(String::from_utf8(bytes).map_err(io_error)?)
        .map_err(io_error)
}

/// 冻结 `session/attach` 快照：小快照直接内联，超 `INLINE` 时复用 `session/history` 分块通道。
pub(super) async fn freeze_snapshot<T: Send + 'static>(
    core: &Core,
    ctx: &RequestContext,
    snapshot: SessionSnapshot,
    inline: fn(SessionSnapshot, Vec<u8>) -> Result<T, RpcError>,
) -> Result<SessionAttachSnapshotPayload<T>, RpcError> {
    let connection = ctx.connection_id();
    let slot = acquire_slot(core)?;
    let sid = snapshot.session.id.clone();
    let owner = core
        .inner
        .sessions
        .get_loaded(&sid)
        .map(|record| (sid, Arc::downgrade(&record)));
    let prepared = moc_shared::task::spawn_blocking(move || {
        let mut transfer = match freeze(&snapshot)? {
            Frozen::Inline(bytes) => {
                let snapshot = inline(snapshot, bytes)?;
                return Ok::<_, RpcError>((
                    SessionAttachSnapshotPayload::Inline { snapshot },
                    None,
                ));
            }
            Frozen::File(transfer) => transfer,
        };
        drop(snapshot);
        transfer.owner = owner;
        transfer.slot = Some(slot);
        let id = uuid::Uuid::now_v7().to_string();
        let SessionHistoryResult::Chunk {
            transfer_id,
            offset,
            data,
            next_offset,
        } = transfer.read(id.clone(), 0, None)?
        else {
            unreachable!("Transfer::read 恒返回 Chunk");
        };
        let pending = next_offset.is_some().then_some((id, transfer));
        Ok((
            SessionAttachSnapshotPayload::Chunk {
                transfer_id,
                offset,
                data,
                next_offset,
            },
            pending,
        ))
    })
    .await
    .map_err(io_error)??;
    let (payload, transfer) = prepared;
    if ctx.cancel().is_cancelled() {
        return Err(invalid(&t!("core.history.cancelled")));
    }
    let Some((id, transfer)) = transfer else {
        return Ok(payload);
    };
    let fresh = {
        let mut transfers = core.inner.history_transfers.lock();
        transfers.entries.insert(
            (connection, id),
            Arc::new(parking_lot::Mutex::new(transfer)),
        );
        debug_assert!(transfers.entries.len() <= MAX_TRANSFERS);
        transfers.connections.insert(connection)
    };
    if fresh {
        watch(&core.inner, ctx);
    }
    Ok(payload)
}
impl Transfer {
    fn read(
        &mut self,
        id: String,
        offset: u64,
        max_bytes: Option<u32>,
    ) -> Result<SessionHistoryResult, RpcError> {
        if self.touched.elapsed() >= TTL {
            return Err(invalid(&t!("core.history.expired")));
        }
        if offset > self.len {
            return Err(invalid(&t!("core.history.offset_oob")));
        }
        let chunk_size = resolve_chunk_size(max_bytes);
        self.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let mut bytes = vec![0; (self.len - offset).min(chunk_size as u64) as usize];
        self.file.read_exact(&mut bytes).map_err(io_error)?;
        match std::str::from_utf8(&bytes) {
            Ok(_) => {}
            Err(error) if error.error_len().is_none() => bytes.truncate(error.valid_up_to()),
            Err(_) => return Err(invalid(&t!("core.history.offset_utf8"))),
        }
        let next = offset + bytes.len() as u64;
        self.touched = Instant::now();
        Ok(SessionHistoryResult::Chunk {
            transfer_id: id,
            offset,
            data: String::from_utf8(bytes).expect("字节边界已经验证"),
            next_offset: (next < self.len).then_some(next),
        })
    }
}

pub(super) async fn handle(
    core: &Core,
    ctx: RequestContext,
    params: SessionHistoryParams,
) -> Result<SessionHistoryResult, RpcError> {
    let connection = ctx.connection_id();
    match params {
        SessionHistoryParams::Open { page } => {
            let slot = acquire_slot(core)?;
            let sid = page.session_id.clone();
            let record = core
                .inner
                .sessions
                .get(&sid)
                .await
                .map_err(super::errors::to_rpc)?;
            let page = core.session_load_page(ctx.clone(), page).await?;
            send(
                core,
                &ctx,
                slot,
                (sid, Arc::downgrade(&record)),
                page,
                |page| SessionHistoryResult::Page {
                    page: Box::new(page),
                },
            )
            .await
        }
        SessionHistoryParams::View { session_id, target } => {
            let slot = acquire_slot(core)?;
            let record = core
                .inner
                .sessions
                .get(&session_id)
                .await
                .map_err(super::errors::to_rpc)?;
            let part = core
                .inner
                .sessions
                .history_view_for(
                    &session_id,
                    target,
                    crate::fusion_view::unified(&ctx.client().frontend),
                )
                .await
                .map_err(super::errors::to_rpc)?;
            send(
                core,
                &ctx,
                slot,
                (session_id, Arc::downgrade(&record)),
                part,
                |payload| SessionHistoryResult::View {
                    payload: Box::new(payload),
                },
            )
            .await
        }
        SessionHistoryParams::Read {
            transfer_id,
            offset,
            max_bytes,
        } => {
            let transfer = core
                .inner
                .history_transfers
                .lock()
                .get(connection, &transfer_id)?;
            let owner = transfer.lock().owner.clone();
            let _access = if let Some((sid, weak)) = owner {
                let record = weak
                    .upgrade()
                    .ok_or_else(|| invalid(&t!("core.history.closed")))?;
                let access = record.files.clone().read_owned().await;
                core.inner
                    .sessions
                    .check_record(&sid, &record)
                    .map_err(super::errors::to_rpc)?;
                Some(access)
            } else {
                None
            };
            let read_id = transfer_id.clone();
            let result = moc_shared::task::spawn_blocking(move || {
                transfer.lock().read(read_id, offset, max_bytes)
            })
            .await
            .map_err(io_error)??;
            if matches!(
                &result,
                SessionHistoryResult::Chunk {
                    next_offset: None,
                    ..
                }
            ) {
                core.inner
                    .history_transfers
                    .lock()
                    .close(connection, transfer_id);
            }
            Ok(result)
        }
        SessionHistoryParams::Close { transfer_id } => {
            core.inner
                .history_transfers
                .lock()
                .close(connection, transfer_id);
            Ok(SessionHistoryResult::Closed)
        }
    }
}

fn acquire_slot(core: &Core) -> Result<tokio::sync::OwnedSemaphorePermit, RpcError> {
    Arc::clone(&core.inner.history_transfers.lock().slots)
        .try_acquire_owned()
        .map_err(|_| RpcError::new(RpcErrorCode::SessionBusy.code(), t!("core.history.busy")))
}

async fn send<T: serde::Serialize + Send + 'static>(
    core: &Core,
    ctx: &RequestContext,
    slot: tokio::sync::OwnedSemaphorePermit,
    owner: (String, std::sync::Weak<crate::session::SessionRecord>),
    payload: T,
    inline: fn(T) -> SessionHistoryResult,
) -> Result<SessionHistoryResult, RpcError> {
    let (reply, transfer) = moc_shared::task::spawn_blocking(move || {
        let Frozen::File(mut transfer) = freeze(&payload)? else {
            return Ok::<_, RpcError>((inline(payload), None));
        };
        drop(payload);
        transfer.owner = Some(owner);
        transfer.slot = Some(slot);
        let id = uuid::Uuid::now_v7().to_string();
        let reply = transfer.read(id.clone(), 0, None)?;
        let pending = matches!(
            &reply,
            SessionHistoryResult::Chunk {
                next_offset: Some(_),
                ..
            }
        )
        .then_some((id, transfer));
        Ok((reply, pending))
    })
    .await
    .map_err(io_error)??;
    if ctx.cancel().is_cancelled() {
        return Err(invalid(&t!("core.history.cancelled")));
    }
    if let Some((id, transfer)) = transfer {
        let connection = ctx.connection_id();
        let fresh = {
            let mut transfers = core.inner.history_transfers.lock();
            transfers.entries.insert(
                (connection, id),
                Arc::new(parking_lot::Mutex::new(transfer)),
            );
            debug_assert!(transfers.entries.len() <= MAX_TRANSFERS);
            transfers.connections.insert(connection)
        };
        if fresh {
            watch(&core.inner, ctx);
        }
    }
    Ok(reply)
}

fn watch(inner: &Arc<CoreInner>, ctx: &RequestContext) {
    let weak = Arc::downgrade(inner);
    let updates = ctx.updates();
    let shutdown = inner.shutdown.clone();
    let connection = ctx.connection_id();
    moc_shared::task::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = updates.closed() => break,
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let Some(inner) = weak.upgrade() else { return; };
                    // 文件读取很短；不等待正在读取的传输锁。
                    inner.history_transfers.lock().entries.retain(|_, transfer| {
                        transfer.try_lock().is_none_or(|value| value.touched.elapsed() < TTL)
                    });
                }
            }
        }
        if let Some(inner) = weak.upgrade() {
            let mut transfers = inner.history_transfers.lock();
            transfers
                .entries
                .retain(|(owner, _), _| *owner != connection);
            transfers.connections.remove(&connection);
        }
    });
}
fn invalid(message: &str) -> RpcError {
    RpcError::new(RpcErrorCode::InvalidParams.code(), message)
}
fn io_error(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        RpcErrorCode::InternalError.code(),
        t!("core.err.history_transfer", error = error).into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionTable, entries::SessionOrigin};
    use moc_protocol::methods::SessionLoadPageResult;
    use moc_protocol::{Message, SessionEngine, SessionPermission};

    #[tokio::test]
    async fn frozen_pages_round_trip_utf8_and_release_with_owner() {
        let root = tempfile::tempdir().unwrap();
        let table = SessionTable::new(root.path().join("sessions"), false);
        let session = table
            .create(
                "/tmp",
                "test/model",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::root(),
                false,
            )
            .await
            .unwrap();
        let small = table.load_page(&session.id, None, 1, None).await.unwrap();
        let Frozen::Inline(bytes) = freeze(&small).unwrap() else {
            panic!("小页无需文件或传输句柄");
        };
        assert_eq!(bytes, serde_json::to_vec(&small).unwrap());
        table
            .append_message(
                &session.id,
                Message::user_text("中文🙂\\\"\n".repeat(100_000)),
                None,
                None,
            )
            .await
            .unwrap();
        let mut page = table
            .load_pages(&session.id, None, 1, None, None, None, true)
            .await
            .unwrap();
        let expected = page.clone();
        let Frozen::File(mut transfer) = freeze(&page).unwrap() else {
            panic!("大页溢出到文件");
        };
        page.entries.clear();
        assert!(transfer.read("t".into(), transfer.len + 1, None).is_err());
        let first = transfer.read("t".into(), 0, None).unwrap();
        assert_eq!(
            transfer.read("t".into(), 0, None).unwrap(),
            first,
            "同偏移重读幂等"
        );
        let mut data = String::new();
        let mut offset = 0;
        let mut count = 0;
        loop {
            let chunk = transfer.read("t".into(), offset, None).unwrap();
            assert!(serde_json::to_vec(&chunk).unwrap().len() <= CHUNK * 2 + 256);
            let SessionHistoryResult::Chunk {
                data: text,
                next_offset,
                offset: actual,
                ..
            } = chunk
            else {
                panic!("应为数据块");
            };
            assert_eq!(actual, offset);
            assert!(text.len() <= CHUNK && !text.is_empty());
            data.push_str(&text);
            count += 1;
            let Some(next) = next_offset else {
                break;
            };
            assert_eq!(next, data.len() as u64);
            offset = next;
        }
        assert!(count > 1);
        assert_eq!(
            serde_json::from_str::<SessionLoadPageResult>(&data).unwrap(),
            expected,
            "冻结结果不受源页面变化影响，正文及字段必须无损"
        );
        let middle = data.find('中').unwrap() as u64 + 1;
        assert!(transfer.read("t".into(), middle, None).is_err());
        transfer.touched = Instant::now() - TTL;
        assert!(
            transfer.read("t".into(), 0, None).is_err(),
            "过期后不得继续读取"
        );
        let mut transfers = Transfers::default();
        transfer.slot = Some(Arc::clone(&transfers.slots).try_acquire_owned().unwrap());
        assert_eq!(transfers.slots.available_permits(), MAX_TRANSFERS - 1);
        let transfer = Arc::new(parking_lot::Mutex::new(transfer));
        let weak = Arc::downgrade(&transfer);
        transfers.entries.insert((1, "t".into()), transfer);
        assert!(transfers.get(2, "t").is_err(), "其它连接不能读此传输");
        transfers.close(2, "t".into());
        assert!(weak.upgrade().is_some(), "其它连接不能释放此传输");
        transfers.close(1, "t".into());
        assert!(weak.upgrade().is_none(), "close释放最后一个文件句柄");
        assert_eq!(transfers.slots.available_permits(), MAX_TRANSFERS);
        transfers.close(1, "t".into());
    }

    #[tokio::test]
    async fn final_chunk_auto_closes_and_explicit_close_frees_aborted_transfer() {
        let root = tempfile::tempdir().unwrap();
        let boot = crate::CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().to_path_buf(),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        let core =
            Core::new_with_sandbox_support(boot, crate::sandbox::SandboxSupport::full_only())
                .unwrap();
        let session = core
            .inner
            .sessions
            .create(
                root.path().to_string_lossy().as_ref(),
                "test/model",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::root(),
                false,
            )
            .await
            .unwrap();
        // 写入约 2.4 MiB 载荷，确保超过 1 MiB 内联阈值且需要后续分块读取。
        core.inner
            .sessions
            .append_message(
                &session.id,
                Message::user_text("a".repeat(2_400_000)),
                None,
                None,
            )
            .await
            .unwrap();

        let server = moc_protocol::Server::new((*core).clone());
        let (server_side, client_side) = moc_protocol::transport::duplex(4 * 1024 * 1024);
        let connection = server.spawn(server_side);
        let (client, _) = moc_protocol::ClientBuilder::new(moc_protocol::ClientInfo {
            name: "history-test".into(),
            version: "1".into(),
            frontend: "web".into(),
        })
        .connect(client_side)
        .await
        .unwrap();

        // 1. 读到末块（next_offset: None）后，服务端立即移除传输并归还信号量槽位。
        let first = client
            .call::<moc_protocol::methods::SessionHistory>(SessionHistoryParams::Open {
                page: moc_protocol::methods::SessionLoadPageParams {
                    session_id: session.id.clone(),
                    before_entry_id: None,
                    max_entries: 16,
                    max_message_bytes: None,
                    full_messages: true,
                    chat_preview: false,
                    redo_page: None,
                    plan_page: None,
                },
            })
            .await
            .unwrap();
        let SessionHistoryResult::Chunk {
            transfer_id,
            mut next_offset,
            data: first_data,
            ..
        } = first
        else {
            panic!("大页应分块返回");
        };
        assert_eq!(first_data.len(), CHUNK);
        assert!(next_offset.is_some());
        assert_eq!(
            core.inner
                .history_transfers
                .lock()
                .slots
                .available_permits(),
            MAX_TRANSFERS - 1
        );

        let mut reads = 0usize;
        while let Some(offset) = next_offset {
            reads += 1;
            let chunk = client
                .call::<moc_protocol::methods::SessionHistory>(SessionHistoryParams::Read {
                    transfer_id: transfer_id.clone(),
                    offset,
                    max_bytes: Some((2 * 1024 * 1024) as u32),
                })
                .await
                .unwrap();
            let SessionHistoryResult::Chunk {
                next_offset: next, ..
            } = chunk
            else {
                panic!("应返回后续分块");
            };
            next_offset = next;
        }
        // 使用 2 MiB max_bytes，剩余约 1.4 MiB 只需 1 次额外读取即可完成。
        assert_eq!(reads, 1);
        assert!(
            core.inner.history_transfers.lock().entries.is_empty(),
            "末块后传输必须自动清理"
        );
        assert_eq!(
            core.inner
                .history_transfers
                .lock()
                .slots
                .available_permits(),
            MAX_TRANSFERS,
            "末块后信号量槽位必须立即归还"
        );
        // 再次读取同一 transfer_id 应报错（已自动关闭）。
        assert!(
            client
                .call::<moc_protocol::methods::SessionHistory>(SessionHistoryParams::Read {
                    transfer_id: transfer_id.clone(),
                    offset: 0,
                    max_bytes: None,
                })
                .await
                .is_err()
        );

        // 2. 中途放弃的传输仍可通过显式 close 释放槽位。
        let aborted = client
            .call::<moc_protocol::methods::SessionHistory>(SessionHistoryParams::Open {
                page: moc_protocol::methods::SessionLoadPageParams {
                    session_id: session.id.clone(),
                    before_entry_id: None,
                    max_entries: 16,
                    max_message_bytes: None,
                    full_messages: true,
                    chat_preview: false,
                    redo_page: None,
                    plan_page: None,
                },
            })
            .await
            .unwrap();
        let SessionHistoryResult::Chunk {
            transfer_id: aborted_id,
            ..
        } = aborted
        else {
            panic!("大页应分块返回");
        };
        assert_eq!(
            core.inner
                .history_transfers
                .lock()
                .slots
                .available_permits(),
            MAX_TRANSFERS - 1
        );
        let closed = client
            .call::<moc_protocol::methods::SessionHistory>(SessionHistoryParams::Close {
                transfer_id: aborted_id,
            })
            .await
            .unwrap();
        assert_eq!(closed, SessionHistoryResult::Closed);
        assert!(core.inner.history_transfers.lock().entries.is_empty());
        assert_eq!(
            core.inner
                .history_transfers
                .lock()
                .slots
                .available_permits(),
            MAX_TRANSFERS
        );

        client.close().await;
        connection.wait().await;
    }
}
