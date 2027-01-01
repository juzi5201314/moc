//! 预览只签发短期、单次、绑定控制连接的票据。确认时每一项独立复核、独立返回。
use super::*;
use crate::service::{CoreInner, to_rpc};
use moc_protocol::{
    RequestContext, RpcError, RpcErrorCode, SwarmCleanupAction as Action, SwarmCleanupItem as Item,
    WorkspaceSwarmCleanupParams as Params, WorkspaceSwarmCleanupResult as Output,
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(crate) struct Ticket {
    at: Instant,
    root: String,
    token: String,
    ids: Vec<String>,
    stamps: BTreeMap<String, String>,
}

pub(crate) fn projection(row: &Registration) -> Option<moc_protocol::SwarmWorktreeOwner> {
    let o = row.swarm.as_ref()?;
    let state = match o.phase {
        Phase::Creating | Phase::Ready => "preparing",
        Phase::Active => "active",
        Phase::Checking => "checking",
        Phase::Claimed => "claimed",
        Phase::Closing => "closing",
        Phase::Leftover => "leftover",
        Phase::Removing => "removing",
    };
    Some(moc_protocol::SwarmWorktreeOwner {
        session_id: o.binding.root.clone(),
        swarm_id: o.binding.swarm.clone(),
        task: o.binding.task.clone(),
        state: state.into(),
        transferred: o.transferred,
    })
}

pub(crate) async fn run(
    inner: &CoreInner,
    ctx: RequestContext,
    p: Params,
) -> std::result::Result<Output, RpcError> {
    let root = &p.session_id;
    crate::swarm::controller(inner, &ctx, root)?;
    let record = inner.sessions.get(root).await.map_err(to_rpc)?;
    let _prompt = record.try_prompt_lock().map_err(to_rpc)?;
    inner
        .sessions
        .ensure_write_lease(root, &record, &ctx.client().frontend)
        .await
        .map_err(to_rpc)?;
    let state = record.state.lock().await.metadata();
    if state.session.is_subagent() || state.plan_active || p.ids.is_empty() {
        return Err(RpcError::of(RpcErrorCode::InvalidRequest));
    }
    let repo = crate::worktree::git_ops::resolve_main_repo_root(Path::new(&state.session.cwd))
        .await
        .map_err(to_rpc)?;
    let connection = ctx.connection_id();
    let ticket = if p.action == Action::Confirm {
        let previous = inner
            .swarm_cleanup
            .lock()
            .remove(&connection)
            .filter(|t| {
                t.root == *root
                    && Some(&t.token) == p.token.as_ref()
                    && p.ids == t.ids
                    && t.at.elapsed() < Duration::from_secs(300)
            })
            .ok_or_else(|| RpcError::of(RpcErrorCode::InvalidRequest))?;
        Some(previous)
    } else {
        None
    };
    let home = &inner.config().home;
    let authorized = || {
        inner.sessions.holds_write_lease(root)
            && crate::swarm::controller(inner, &ctx, root).is_ok()
    };
    let mut stamps = BTreeMap::new();
    let mut items = Vec::new();
    for id in &p.ids {
        crate::swarm::controller(inner, &ctx, root)?;
        let mut item = Item {
            id: id.clone(),
            task: String::new(),
            path: String::new(),
            branch: String::new(),
            changes: Vec::new(),
            disk_bytes: 0,
            status: "skipped".into(),
            reason: String::new(),
        };
        let result = async {
            let row = Registration::load(home, id)?;
            let o = owner(&row)?;
            if row.repo() != repo
                || (!o.transferred && o.binding.root != *root)
                || o.transferring
                || !inner.sessions.holds_write_lease(root)
            {
                return Err(invalid());
            }
            item.task = o.binding.task.clone();
            item.path = row.path.display().to_string();
            item.branch = row.manifest.branch.clone();
            if !matches!(o.phase, Phase::Leftover | Phase::Removing) {
                return Err(CoreError::Session("工作树仍在使用或可续跑".into()));
            }
            for session in &o.sessions {
                if crate::worktree::session_busy(inner, session).await {
                    return Err(invalid());
                }
            }
            if matches!(p.action, Action::Keep | Action::Unkeep | Action::Recheck) {
                let guard = RepoGuard::acquire(home, &repo).await?;
                let mut now = o.binding.load(home)?;
                if !authorized() {
                    return Err(invalid());
                }
                if owner(&now)?.phase != o.phase
                    || owner(&now)?.transferring
                    || owner(&now)?.transferred != o.transferred
                {
                    return Err(invalid());
                }
                if p.action == Action::Recheck {
                    if now.keep {
                        return Err(invalid());
                    }
                    item.status = "failed".into();
                    release::settle(home, &guard, &mut now, None).await?;
                    if let Ok(row) = o.binding.load(home) {
                        return Err(CoreError::Session(row.error.unwrap_or_default()));
                    }
                } else {
                    if now.removing {
                        return Err(invalid());
                    }
                    now.keep = p.action == Action::Keep;
                    now.save(home, &guard)?;
                }
                item.status = "success".into();
                return Ok(());
            }
            let stamp = preview(&row).await?;
            if let Some(ticket) = &ticket {
                if ticket.stamps.get(id) != Some(&stamp) {
                    return Err(CoreError::Session("预览后内容或状态已变化".into()));
                }
                crate::swarm::controller(inner, &ctx, root).map_err(|_| invalid())?;
                item.status = "failed".into();
                discard(home, &o.binding, &stamp, authorized).await?;
                item.status = "success".into();
                if let Some((name, sha)) = o.binding.retained_branch(home)? {
                    item.reason = format!("{name} @ {sha}");
                }
            } else {
                let dir = data(home, id);
                item.disk_bytes = super::super::inventory::disk_bytes(&row.path)
                    .await
                    .saturating_add(super::super::inventory::disk_bytes(&dir).await);
                let base = release::expected(&dir, o)?;
                let manifest = evidence::Manifest::read(&row).await?;
                item.changes = manifest.changes(&base);
                if o.index != manifest.index {
                    item.changes.push("(index)".into());
                }
                if stamp != preview(&row).await? {
                    return Err(invalid());
                }
                stamps.insert(id.clone(), stamp);
                item.status = "ready".into();
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            item.reason = e.to_string();
        }
        items.push(item);
    }
    let token = if p.action == Action::Preview && !stamps.is_empty() {
        let token = uuid::Uuid::new_v4().to_string();
        let mut map = inner.swarm_cleanup.lock();
        map.retain(|_, t| t.at.elapsed() < Duration::from_secs(300));
        map.insert(
            connection,
            Ticket {
                at: Instant::now(),
                root: root.clone(),
                ids: p.ids,
                stamps,
                token: token.clone(),
            },
        );
        Some(token)
    } else {
        None
    };
    Ok(Output { token, items })
}
