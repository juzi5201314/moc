use super::SessionRecord;
use super::SessionTable;
use super::lock;
use crate::error::CoreError;
use moc_protocol::methods::SessionLockInfo;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl SessionTable {
    /// 取会话写租约；已持有则直接返回。
    ///
    /// 只读打开过的会话升级为写模式时，先拿到租约再对齐磁盘：租约之前的写入可能来自
    /// 其它进程，内存状态必须重新从 transcript 重建。
    pub async fn ensure_write_lease(
        &self,
        session_id: &str,
        record: &Arc<SessionRecord>,
        frontend: &str,
    ) -> Result<(), CoreError> {
        if record.retired_actor() {
            return Err(CoreError::ArchivedActor);
        }
        self.ensure_storage_lease(session_id, record, frontend)
            .await
    }

    /// 删除会话仍需持有磁盘租约，但不需要启用该会话的执行或编辑权限。
    pub(crate) async fn ensure_storage_lease(
        &self,
        session_id: &str,
        record: &Arc<SessionRecord>,
        frontend: &str,
    ) -> Result<(), CoreError> {
        let mut gate = record.lease_gate.lock().await;
        self.acquire_locked(session_id, record, frontend, &mut gate)
            .await
    }

    pub(crate) fn check_record(
        &self,
        session_id: &str,
        record: &SessionRecord,
    ) -> Result<(), CoreError> {
        if !record.active.load(Ordering::Acquire)
            || self
                .records
                .read()
                .get(session_id)
                .is_none_or(|r| !std::ptr::eq(r.as_ref(), record))
        {
            return Err(CoreError::Session(
                "SESSION_NOT_FOUND: 会话已卸载或删除".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn acquire_locked(
        &self,
        session_id: &str,
        record: &Arc<SessionRecord>,
        frontend: &str,
        gate: &mut super::queue::QueueState,
    ) -> Result<(), CoreError> {
        self.check_record(session_id, record)?;
        if !self.locking {
            record.pinned.store(true, Ordering::Release);
            return Ok(());
        }
        if record.lease.lock().is_some() {
            return Ok(());
        }
        // 锁文件和 transcript 在同一目录；延迟写盘时目录可能还不存在，先创建。
        if let Some(directory) = record.paths.transcript.parent() {
            tokio::fs::create_dir_all(directory).await?;
        }
        let lease = lock::SessionLockGuard::acquire(record.paths.lock_file(session_id), frontend)?;
        let _append = record.append_lock.lock().await;
        let file_slot = record.file.lock().await;
        if let Some(file) = file_slot.as_ref() {
            // 其它进程可能在本记录只读打开后已删除会话。不可通过重开句柄复活它。
            tokio::fs::metadata(&record.paths.transcript).await?;
            if file.changed_on_disk().await? {
                let fresh = self.store.read_state(&record.paths).await?;
                file.reopen().await?;
                let mut state = record.state.lock().await;
                state.replace_from_replay(fresh);
                record.sync_permission(state.permission, false);
            }
            // 崩溃可能留下半条记录：拿到写租约后先截掉残尾，否则下一次追加会把它粘成坏行。
            // 只读打开绝不修改文件，所以修复只发生在这里。
            file.truncate_partial_tail().await?;
        }
        drop(file_slot);
        self.check_record(session_id, record)?;
        let lease = Arc::new(lease);
        if let Err(error) = gate.reload(record, Arc::clone(&lease)).await {
            tracing::error!(%error, %session_id, "无法核对待发队列，暂停派发");
            gate.fault = true;
        }
        self.check_record(session_id, record)?;
        *record.lease.lock() = Some(lease);
        record.pinned.store(true, Ordering::Release);
        Ok(())
    }

    /// 释放本进程持有的写租约；返回是否确实持有。
    ///
    /// 不允许跨进程强夺：内核锁没有安全抢占方式，删掉别人正在用的锁文件只会让两个
    /// 进程同时写。需要写入就请持有者卸载会话或退出进程。
    pub fn release_lease(&self, record: &SessionRecord) -> bool {
        let Ok(mut gate) = record.lease_gate.try_lock() else {
            return false;
        };
        self.release_locked(record, &mut gate)
    }

    pub(crate) fn release_locked(
        &self,
        record: &SessionRecord,
        gate: &mut super::queue::QueueState,
    ) -> bool {
        *gate = Default::default();
        record.lease.lock().take().is_some()
    }

    /// 会话当前写租约的持有者投影：本进程持有则直接给出，否则探测其它进程。
    pub fn lease_info(&self, session_id: &str, record: &SessionRecord) -> Option<SessionLockInfo> {
        let held = record.lease.lock().as_ref().map(|lease| lease.info());
        held.or_else(|| lock::read(record.paths.lock_file(session_id)))
    }

    /// 当前 `SessionTable` 实例是否持有该会话的写租约。
    pub fn holds_write_lease(&self, session_id: &str) -> bool {
        self.records
            .read()
            .get(session_id)
            .is_some_and(|record| record.lease.lock().is_some())
    }

    /// 供 `SessionInfo.lock` 使用的外部锁投影：本实例持有写租约时返回 `None`，
    /// 避免把自身持锁误报为「被其他进程锁定 / 只读」。
    pub(crate) fn external_lock(
        &self,
        session_id: &str,
        record: &SessionRecord,
    ) -> Option<SessionLockInfo> {
        if record.lease.lock().is_some() {
            None
        } else {
            lock::read(record.paths.lock_file(session_id))
        }
    }

    pub fn locking_enabled(&self) -> bool {
        self.locking
    }
}
