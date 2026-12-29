//! 根会话的执行权限。调用只能在同一代策略下完成授权和启动，已启动的进程不再持锁。

use super::{SessionRecord, SessionTable};
use crate::error::CoreError;
use moc_i18n::t;
use moc_protocol::{SessionInfo, SessionPermission};
use parking_lot::{RwLock, RwLockReadGuard};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(crate) struct PermissionEpoch {
    pub mode: SessionPermission,
    pub changed: CancellationToken,
    launch: RwLock<()>,
}

impl PermissionEpoch {
    pub(super) fn new(mode: SessionPermission) -> Arc<Self> {
        Arc::new(Self {
            mode,
            changed: CancellationToken::new(),
            launch: RwLock::new(()),
        })
    }

    /// 只有实际创建进程的线程持有读锁，排队、等待审批与等待进程退出均不持锁。
    pub(crate) fn begin_launch(&self) -> Option<RwLockReadGuard<'_, ()>> {
        let guard = self.launch.read();
        (!self.changed.is_cancelled()).then_some(guard)
    }

    fn revoke(&self) {
        let _guard = self.launch.write();
        self.changed.cancel();
    }
}

impl SessionRecord {
    pub(crate) fn permission_snapshot(&self) -> Arc<PermissionEpoch> {
        Arc::clone(&self.permission.read())
    }

    /// 在状态提交点调用，避免 RPC 被取消后只更新了历史而没有撤销旧授权。
    pub(super) fn sync_permission(&self, mode: SessionPermission, clear: bool) {
        let mut current = self.permission.write();
        if clear || current.mode != mode {
            current.revoke();
            *current = PermissionEpoch::new(mode);
        }
    }

    pub(super) fn revoke_permission(&self) {
        self.permission.read().revoke();
    }
}

impl SessionTable {
    /// 只沿不可变的父链解析；分叉会话有独立根，计划审查角色保留自身的只读边界。
    /// 祖先缺失或父链损坏时返回错误，不能改用子会话头中可能更宽的旧值。
    pub(crate) async fn permission_source(
        &self,
        id: &str,
    ) -> Result<Arc<SessionRecord>, CoreError> {
        let mut record = self.get(id).await?;
        if !id.starts_with(crate::ids::REVIEW_PREFIX) {
            let mut parents = Vec::new();
            while let Some(parent) = record.parent_id() {
                if parents.iter().any(|seen| seen == parent) {
                    return Err(CoreError::Session(
                        t!("core.err.session_id_mismatch").into_owned(),
                    ));
                }
                parents.push(parent.to_owned());
                record = self.get(parent).await?;
            }
        }
        Ok(record)
    }

    pub(crate) async fn permission(&self, id: &str) -> Result<Arc<PermissionEpoch>, CoreError> {
        let source = self.permission_source(id).await?;
        Ok(source.permission_snapshot())
    }

    /// 查询不能调用 get：冷会话不得因此创建 sidecar、锁或写入日志。
    pub(crate) async fn permission_info(&self, id: &str) -> Result<SessionInfo, CoreError> {
        let mut next = id.to_owned();
        let mut visited = std::collections::HashSet::new();
        let mut initial: Option<SessionInfo> = None;
        loop {
            if !visited.insert(next.clone()) {
                return Err(CoreError::Session(
                    t!("core.err.session_id_mismatch").into_owned(),
                ));
            }
            let info = if let Some(record) = self.get_loaded(&next) {
                record.state.lock().await.session_info()
            } else {
                let paths = self.store.find(&next).await?.ok_or_else(|| {
                    CoreError::Session(t!("core.err.session_id_mismatch").into_owned())
                })?;
                self.store.permission_info(&paths).await?
            };
            if !id.starts_with(crate::ids::REVIEW_PREFIX)
                && let Some(parent) = info.parent_session_id.clone()
            {
                initial.get_or_insert(info);
                next = parent;
                continue;
            }
            let permission = info.permission;
            let mut result = initial.unwrap_or(info);
            result.permission = permission;
            return Ok(result);
        }
    }
    pub(crate) async fn project_permission(&self, info: &mut SessionInfo) -> Result<(), CoreError> {
        if info.is_subagent() {
            info.permission = self.permission(&info.id).await?.mode;
        }
        Ok(())
    }
}
