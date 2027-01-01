//! 根会话持久决议与仓库登记的交集才是可恢复任务。休眠、断线和失去进程锁都不是终态。
use super::journal::{State, Store};
use super::workspace::Stage;
use crate::CoreError;
use crate::service::CoreInner;
use crate::worktree::{
    registry::Registration,
    swarm::{self as trees, Phase, owner},
};
use std::collections::BTreeSet;

impl State {
    pub fn filter_retired(&mut self, home: &std::path::Path) -> Result<(), CoreError> {
        let mut closed = Vec::new();
        for (name, task) in &self.workspaces {
            if task.stage == Stage::Closed
                || task.binding.retired(home)?
                || task.binding.load(home).ok().is_some_and(|r| {
                    owner(&r).is_ok_and(|o| {
                        o.delivery.is_some()
                            || matches!(o.phase, Phase::Closing | Phase::Leftover | Phase::Removing)
                    })
                })
            {
                closed.push(name.clone());
            }
        }
        for name in closed {
            self.retire_task(&name);
            let task = self.workspaces.get_mut(&name).unwrap();
            task.stage = Stage::Closed;
            task.retained_branch = task.binding.retained_branch(home)?;
        }
        Ok(())
    }
}

/// 未出现在工作树登记中的排队任务也会被历史改写截断。只读取根日志已提交的代次。
pub(crate) async fn unresolved(inner: &CoreInner, root: &str) -> Result<bool, CoreError> {
    let record = inner.sessions.get(root).await?;
    let Some(marker) = record.state.lock().await.swarm.as_deref().cloned() else {
        return Ok(false);
    };
    let state = moc_shared::task::spawn_blocking(move || Store::committed(&record, marker))
        .await
        .map_err(|e| super::invalid(e.to_string()))??;
    let Some(mut state) = state else {
        return Ok(false);
    };
    state.filter_retired(&inner.config().home)?;
    Ok(state
        .workspaces
        .values()
        .any(|t| !matches!(t.stage, Stage::Closed)))
}

pub(crate) async fn maintain(inner: &CoreInner) {
    let home = &inner.config().home;
    let rows = match Registration::all(home) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "无法读取蜂群工作树登记");
            return;
        }
    };
    let mut roots = BTreeSet::new();
    for row in &rows {
        let Some(o) = &row.swarm else {
            continue;
        };
        if o.transferred || o.transferring {
            if let Err(error) = trees::transfer::reconcile(inner, row).await {
                tracing::warn!(%error, "蜂群工作树交接未完成");
            }
        } else if o.phase != Phase::Leftover {
            roots.insert(o.binding.root.clone());
        }
    }
    for root in roots {
        if let Err(error) = reconcile_root(inner, &root).await {
            tracing::debug!(%error, %root, "暂不能核对蜂群工作树");
        }
    }
}

async fn reconcile_root(inner: &CoreInner, root: &str) -> Result<(), CoreError> {
    if inner.operations.is_session_busy(root) {
        return Ok(());
    }
    let record = inner.sessions.get(root).await?;
    let _prompt = record.try_prompt_lock()?;
    let Ok(mut gate) = record.lease_gate.try_lock() else {
        return Ok(());
    };
    let runtime = inner.runtimes.lock().await.get(root).cloned();
    let swarm = runtime.as_ref().and_then(|r| r.swarm.get());
    let _guard = if let Some(s) = swarm {
        let Ok(g) = s.try_lock() else {
            return Ok(());
        };
        if g.preparing || !g.frozen.is_empty() || !g.running.is_empty() {
            return Ok(());
        }
        Some(g)
    } else {
        None
    };
    let held = record.write_lease().is_some();
    inner
        .sessions
        .acquire_locked(root, &record, "moc-swarm", &mut gate)
        .await?;
    let result = async {
        let marker = record.state.lock().await.swarm.as_deref().cloned();
        let state = if let Some(commit) = marker {
            let record = record.clone();
            moc_shared::task::spawn_blocking(move || Store::committed(&record, commit))
                .await
                .map_err(|e| super::invalid(e.to_string()))??
        } else {
            None
        };
        let home = &inner.config().home;
        let owned = |r: &Registration| {
            r.swarm
                .as_ref()
                .is_some_and(|o| o.binding.root == root && !o.transferring && !o.transferred)
        };
        // 先恢复可能横跨多棵树的写回；恢复失败时不能核销任一参与项。
        for row in Registration::all(home)?.iter().filter(|r| owned(r)) {
            let o = owner(row)?;
            if trees::data(home, &row.manifest.id)
                .join("batch.json")
                .try_exists()?
            {
                let cfg = inner.project_config(&o.repo.root.join(&o.scope))?;
                if let Err(error) = trees::batch::recover(&cfg, row).await {
                    tracing::warn!(%error, %root, "蜂群批次仍需恢复，保留相关工作树");
                }
            }
        }
        for row in Registration::all(home)?.iter().filter(|r| owned(r)) {
            let o = owner(row)?;
            if matches!(o.phase, Phase::Leftover | Phase::Checking)
                || trees::batch::pending(home, row)?
            {
                continue;
            }
            let task = state
                .as_ref()
                .and_then(|s| s.workspaces.get(&o.binding.task))
                .filter(|t| t.binding == o.binding);
            let ended = task.is_some_and(|t| {
                matches!(t.stage, Stage::Closing | Stage::Closed)
                    || t.stage == Stage::Blocked && o.phase == Phase::Ready
            });
            let orphan = task.is_none()
                && matches!(o.phase, Phase::Creating | Phase::Ready | Phase::Active)
                && state
                    .as_ref()
                    .is_some_and(|s| s.view.summary.swarm_id != o.binding.swarm);
            if !o.binding.verification
                && !orphan
                && !ended
                && !matches!(
                    o.phase,
                    Phase::Creating | Phase::Closing | Phase::Claimed | Phase::Removing
                )
            {
                continue;
            }
            let mut busy = false;
            for id in &o.sessions {
                busy |= crate::worktree::session_busy(inner, id).await;
            }
            if !busy && let Err(error) = trees::close(home, &o.binding).await {
                tracing::warn!(%root, %error, "蜂群工作树回收未完成");
            }
        }
        Ok(())
    }
    .await;
    if !held {
        inner.sessions.release_locked(&record, &mut gate);
    }
    result
}
