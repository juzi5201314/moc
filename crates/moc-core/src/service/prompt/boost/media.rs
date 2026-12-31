//! 根与当前工作者各有独立的日志。先记根裁剪意图，再按根边界 ID 幂等地补子记录。
use super::invalid;
use crate::compact::images::pending_media;
use crate::service::{CoreInner, operation::OperationContext, to_rpc};
use crate::session::{
    SessionRecord,
    entries::{BoostCheckpoint, BoostMedia, EntryPayload},
};
use moc_protocol::RpcError;

async fn shake_root(inner: &CoreInner, id: &str, count: usize) -> Result<usize, RpcError> {
    if count > 0 {
        inner
            .sessions
            .append(id, EntryPayload::MediaBoundary)
            .await
            .map_err(to_rpc)?;
    }
    Ok(count)
}
pub(crate) async fn shake(
    inner: &CoreInner,
    op: &OperationContext,
    root: &SessionRecord,
) -> Result<usize, RpcError> {
    let (cp, root_count) = {
        let state = root.state.lock().await;
        (state.boost.clone(), pending_media(&state))
    };
    let Some((cp, id)) = cp
        .as_ref()
        .and_then(|cp| cp.active_child().map(|id| (cp, id)))
    else {
        return shake_root(inner, &op.session_id, root_count).await;
    };
    let child = inner.sessions.get(id).await.map_err(to_rpc)?;
    let _lock = child.try_prompt_lock().map_err(to_rpc)?;
    inner
        .sessions
        .ensure_write_lease(id, &child, &op.capabilities.frontend)
        .await
        .map_err(to_rpc)?;
    sync(inner, root, &child, cp).await?;
    let (child_count, tail) = {
        let state = child.state.lock().await;
        if super::handoff::receipt(&state)?.is_some() {
            drop(state);
            return shake_root(inner, &op.session_id, root_count).await;
        }
        (pending_media(&state), state.last_entry_id.clone())
    };
    let removed = root_count + child_count;
    if removed > 0 {
        inner
            .sessions
            .append(
                &op.session_id,
                EntryPayload::BoostMedia(BoostMedia::Target {
                    worker: id.to_owned(),
                    tail,
                }),
            )
            .await
            .map_err(to_rpc)?;
        sync(inner, root, &child, cp).await?;
    }
    Ok(removed)
}

pub(super) async fn sync(
    inner: &CoreInner,
    root: &SessionRecord,
    child: &SessionRecord,
    cp: &BoostCheckpoint,
) -> Result<(), RpcError> {
    let (parent, marker) = {
        let state = root.state.lock().await;
        (state.session.id.clone(), state.boost_media.clone())
    };
    let id = cp.active_child().ok_or_else(invalid)?;
    let boundary = {
        let state = child.state.lock().await;
        if state.session.id != id
            || state.session.parent_session_id.as_deref() != Some(&parent)
            || state.agent.as_ref().and_then(|meta| meta.boost.as_ref()) != cp.owner().as_ref()
        {
            return Err(invalid());
        }
        let Some((boundary, marker)) = marker else {
            return Ok(());
        };
        let BoostMedia::Target { worker, tail } = *marker else {
            return Err(invalid());
        };
        if worker != id {
            return Ok(());
        }
        if state.boost_media.as_ref().is_some_and(|(_, m)| matches!(m.as_ref(), BoostMedia::Applied { boundary: applied } if applied == &boundary)) {
            return Ok(());
        }
        if state.last_entry_id != tail {
            return Err(invalid());
        }
        boundary
    };
    inner
        .sessions
        .append(
            id,
            EntryPayload::BoostMedia(BoostMedia::Applied { boundary }),
        )
        .await
        .map_err(to_rpc)?;
    Ok(())
}
