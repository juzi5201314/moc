//! 会话删除不等于授权丢弃。私有数据始终位于登记区，交接以原 transcript 是否仍在为准。
use super::*;
use crate::service::{CoreInner, to_rpc};
use moc_protocol::{RpcError, RpcErrorCode};

fn associated(home: &Path, root: &str) -> Result<Vec<Registration>> {
    Ok(Registration::all(home)?
        .into_iter()
        .filter(|r| {
            r.swarm.as_ref().is_some_and(|o| {
                !o.transferred && (o.binding.root == root || o.sessions.iter().any(|s| s == root))
            })
        })
        .collect())
}

pub(crate) async fn guard_history(
    inner: &CoreInner,
    root: &str,
) -> std::result::Result<(), RpcError> {
    if crate::swarm::reconcile::unresolved(inner, root)
        .await
        .map_err(to_rpc)?
    {
        return Err(RpcError::new(
            RpcErrorCode::SessionBusy.code(),
            "请先结束蜂群的工作树任务",
        ));
    }
    for row in associated(&inner.config().home, root).map_err(to_rpc)? {
        let o = owner(&row).map_err(to_rpc)?;
        if o.phase != Phase::Leftover || o.transferring {
            return Err(RpcError::new(
                RpcErrorCode::SessionBusy.code(),
                "蜂群仍有可续跑或正在收尾的工作树，请先结束相关任务",
            ));
        }
    }
    Ok(())
}

pub(crate) async fn guard_migration(
    inner: &CoreInner,
    root: &str,
) -> std::result::Result<(), RpcError> {
    guard_history(inner, root).await?;
    if !associated(&inner.config().home, root)
        .map_err(to_rpc)?
        .is_empty()
    {
        return Err(RpcError::new(
            RpcErrorCode::SessionBusy.code(),
            "迁移会话前请先处理蜂群遗留工作树",
        ));
    }
    Ok(())
}

pub(crate) async fn begin(
    inner: &CoreInner,
    ctx: &moc_protocol::RequestContext,
    root: &str,
    log: &Path,
    keep: bool,
) -> std::result::Result<(), RpcError> {
    let home = &inner.config().home;
    guard_history(inner, root).await?;
    let rows = associated(home, root).map_err(to_rpc)?;
    if rows.is_empty() {
        return if keep { Err(to_rpc(invalid())) } else { Ok(()) };
    }
    crate::swarm::controller(inner, ctx, root)?;
    if !keep {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest.code(),
            "删除会话前请确认将遗留工作树交给工作树管理器",
        )
        .with_data(serde_json::json!({"kind":"swarm_worktree_transfer", "count":rows.len()})));
    }
    if !log.is_file() {
        return Err(to_rpc(invalid()));
    }
    let guard = RepoGuard::acquire(home, rows[0].repo())
        .await
        .map_err(to_rpc)?;
    let mut prepared = Vec::with_capacity(rows.len());
    for original in rows {
        let mut row = owner(&original)
            .map_err(to_rpc)?
            .binding
            .load(home)
            .map_err(to_rpc)?;
        let dir = data(home, &row.manifest.id);
        if dir.starts_with(log.parent().unwrap_or(log)) || !dir.is_dir() || row.repo() != guard.repo
        {
            return Err(to_rpc(invalid()));
        }
        let o = change(&mut row).map_err(to_rpc)?;
        if o.binding.root != root || o.phase != Phase::Leftover || o.transferred || o.transferring {
            return Err(to_rpc(invalid()));
        }
        o.transferring = true;
        o.transfer_log = Some(log.to_owned());
        prepared.push(row);
    }
    for (i, row) in prepared.iter().enumerate() {
        if let Err(error) = row.save(home, &guard) {
            for pending in &mut prepared[..i] {
                let o = change(pending).map_err(to_rpc)?;
                o.transferring = false;
                o.transfer_log = None;
                pending.save(home, &guard).map_err(to_rpc)?;
            }
            return Err(to_rpc(error));
        }
    }
    Ok(())
}

pub(crate) async fn finish(inner: &CoreInner, root: &str) -> Result<()> {
    let home = &inner.config().home;
    for row in associated(home, root)? {
        reconcile(inner, &row).await?;
    }
    let closed = home
        .join("worktree-registry/swarm/closed")
        .join(fingerprint(&root)?);
    if closed.try_exists()? {
        fs::remove_dir_all(closed)?;
    }
    Ok(())
}

pub(crate) async fn reconcile(inner: &CoreInner, original: &Registration) -> Result<()> {
    let o = owner(original)?;
    let home = &inner.config().home;
    if o.transferred {
        if o.phase == Phase::Removing {
            close(home, &o.binding).await?;
        }
        return Ok(());
    }
    if !o.transferring {
        return Ok(());
    }
    let log = o.transfer_log.as_ref().ok_or_else(invalid)?;
    // 原日志仍在时先取得租约，不能与另一进程的删除事务争用。
    let record = if log.try_exists()? {
        Some(inner.sessions.get(&o.binding.root).await?)
    } else {
        None
    };
    let mut lease = if let Some(record) = &record {
        let mut gate = record.lease_gate.try_lock().map_err(|_| invalid())?;
        let held = record.write_lease().is_some();
        inner
            .sessions
            .acquire_locked(&o.binding.root, record, "moc-swarm", &mut gate)
            .await?;
        Some((gate, held))
    } else {
        None
    };
    let result = async {
        let guard = RepoGuard::acquire(home, original.repo()).await?;
        let mut row = o.binding.load(home)?;
        let now = change(&mut row)?;
        if !now.transferring || now.transfer_log != o.transfer_log {
            return Ok(());
        }
        now.transferred = !log.try_exists()?;
        now.transferring = false;
        now.transfer_log = None;
        row.save(home, &guard)
    }
    .await;
    if let (Some(record), Some((gate, false))) = (&record, &mut lease) {
        inner.sessions.release_locked(record, gate);
    }
    result
}
