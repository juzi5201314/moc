//! 只冻结选中的任务。验收期间其他任务仍可接收消息，收尾和最终写回在同一群锁下裁决。
use super::journal::Tx;
use super::{board::active, invalid, stale};
use crate::CoreError;
use crate::tools::ToolCtx;
use crate::worktree::swarm::{Binding, batch::Batch};
use moc_protocol::methods::SwarmPhase;
use serde_json::{Value, json};

fn validate(tx: &Tx, tasks: &[Binding]) -> Result<(), CoreError> {
    let summary = &tx.state.view.summary;
    if summary.phase != SwarmPhase::Running
        || summary.paused
        || tx.store.live.is_none()
        || !tx.inner.sessions.holds_write_lease(&tx.root)
        || tx.inner.shutdown.is_cancelled()
        || tx.inner.is_hibernating(&tx.root)
        || tasks.iter().any(|b| {
            summary.swarm_id != b.swarm
                || !tx
                    .state
                    .workspaces
                    .get(&b.task)
                    .is_some_and(|t| t.ready() && t.binding == *b)
        })
    {
        return Err(stale());
    }
    Ok(())
}

pub(super) async fn deliver(
    mut tx: Tx,
    ctx: ToolCtx,
    names: Vec<String>,
    commands: Vec<String>,
) -> Result<Value, CoreError> {
    if names.is_empty() || commands.is_empty() || !tx.store.frozen.is_empty() {
        return Err(invalid(
            "Select live workspaces and supply verification commands; only one batch may run.",
        ));
    }
    let mut tasks = Vec::new();
    for name in &names {
        let t = tx.state.workspaces.get(name).ok_or_else(stale)?;
        if t.binding.base.is_some() || tasks.contains(&t.binding) {
            return Err(invalid("Select distinct development workspaces only."));
        }
        tasks.push(t.binding.clone());
    }
    validate(&tx, &tasks)?;
    let root = tx.root.clone();
    let group = tx.state.view.summary.swarm_id.clone();
    let call = tx.call.take();
    tx.store.frozen.extend(names.iter().cloned());
    drop(tx);
    let outcome = async {
        // 已预留的运行必须先结束；不夺取提示锁，也不把排队的成员视为已经完成。
        loop {
            let tx = Tx::open(&ctx.core, &root).await?;
            validate(&tx, &tasks)?;
            let mut busy = false;
            for m in tx.state.view.members.iter().filter(|m| active(m) && m.workspace.as_ref().is_some_and(|w| names.contains(w))) {
                let id = m.session_id.as_ref().ok_or_else(stale)?;
                if tx.store.running.contains(id) || crate::worktree::session_busy(&ctx.core, id).await {
                    busy = true;
                } else if m.suspended || tx.state.mail.contains_key(&m.name) || tx.state.delivering.contains_key(&m.name) {
                    return Err(invalid("Resolve suspended or queued work before delivery."));
                }
            }
            if !busy { break; }
            drop(tx);
            tokio::select! {
                _ = ctx.cancel.cancelled() => return Err(stale()),
                _ = ctx.permission_epoch.changed.cancelled() => return Err(stale()),
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => (),
            }
        }
        let mut batch = Batch::compose(&ctx.live_config(), tasks.clone()).await?;
        batch.verify(&ctx, &commands).await?;
        let mut tx = Tx::open(&ctx.core, &root).await?;
        validate(&tx, &tasks)?;
        if !names.iter().all(|n| tx.store.frozen.contains(n)) || tx.state.view.members.iter().any(|m| {
            active(m) && m.workspace.as_ref().is_some_and(|w| names.contains(w)) && (m.suspended || tx.state.mail.contains_key(&m.name))
        }) { return Err(stale()); }
        batch.commit(&ctx).await?;
        tx.call = call;
        for name in &names { tx.state.retire_task(name); }
        tx.state.view.summary.version += 1;
        tx.commit().await?;
        Ok(json!({"delivery":batch.id,"workspaces":names,"checked":commands,"committed":false,"written_to_source":true}))
    }.await;
    let mut tx = Tx::open(&ctx.core, &root).await?;
    if tx.state.view.summary.swarm_id == group {
        tx.store.frozen.clear();
        drop(tx);
        super::workspace::wake(&ctx.core, &root, &group);
        super::scheduler::kick(&ctx.core, &root, &group);
    }
    outcome
}

/// 用户确认时允许继续读板；重新进入群锁后再次核对代次、占用和批准过的文件内容。
pub(super) async fn commit(
    tx: Tx,
    ctx: &ToolCtx,
    name: &str,
    files: &[String],
    message: String,
) -> Result<Value, CoreError> {
    let task = tx
        .state
        .workspaces
        .get(name)
        .ok_or_else(stale)?
        .binding
        .clone();
    validate(&tx, std::slice::from_ref(&task))?;
    let call = tx.call.clone();
    drop(tx);
    let preview =
        crate::worktree::swarm::branch::Commit::preview(&ctx.live_config(), &task, files, message)
            .await?;
    crate::tools::ask::confirm_choice(ctx, "swarm_commit", &preview.question(&ctx.config.home)?)
        .await
        .map_err(|e| invalid(e.to_string()))?;
    let mut tx = Tx::open(&ctx.core, &task.root).await?;
    validate(&tx, std::slice::from_ref(&task))?;
    for m in tx
        .state
        .view
        .members
        .iter()
        .filter(|m| active(m) && m.workspace.as_deref() == Some(name))
    {
        let id = m.session_id.as_ref().ok_or_else(stale)?;
        if tx.store.running.contains(id) || crate::worktree::session_busy(&ctx.core, id).await {
            return Err(stale());
        }
    }
    let (branch, sha) = preview.apply(ctx).await?;
    tx.call = call;
    tx.commit().await?;
    Ok(json!({"branch":branch, "sha":sha, "pushed":false}))
}
